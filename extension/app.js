// Interface de l'extension MetalXMR. Le moteur (extension/pkg, Rust compilé en WebAssembly) tient
// les clés dans la mémoire de cette page : fermer la fenêtre verrouille le portefeuille. Le
// stockage ne reçoit que le coffre chiffré. Aucune dépendance, aucun `innerHTML` : tout texte
// venu du réseau ou de l'utilisateur passe par `textContent`.
import init, { call as engineCall } from "./pkg/metalxmr_ext.js";

const DEFAULT_NODES = {
  stagenet: ["https://stagenet.xmr.kernal.eu:38089"],
  mainnet: ["https://node2.monerodevs.org:18089", "https://monero.stackwallet.com:18081", "https://mainnet.xmr.kernal.eu:18089"],
};
const AUTOLOCK_CHOICES = [1, 5, 15, 30];

// Stockage : `chrome.storage.local` dans l'extension. Hors extension (aperçu de développement
// servi en local), `localStorage` ; dans les deux cas seul le coffre chiffré y est écrit.
const ext = globalThis.chrome?.storage?.local ? globalThis.chrome : null;
const store = {
  async get(key) {
    if (ext) return (await ext.storage.local.get(key))[key];
    const raw = localStorage.getItem(key);
    return raw === null ? undefined : JSON.parse(raw);
  },
  async set(key, value) {
    if (ext) return ext.storage.local.set({ [key]: value });
    localStorage.setItem(key, JSON.stringify(value));
  },
  async remove(key) {
    if (ext) return ext.storage.local.remove(key);
    localStorage.removeItem(key);
  },
};

const state = {
  settings: { lang: navigator.language?.toLowerCase().startsWith("fr") ? "fr" : "en", net: "stagenet", nodes: {}, autolock: 5 },
  hasVault: false,
  unlocked: false,
  wallet: null,
  node: { status: "idle", url: "", height: 0, error: "" },
  sync: { scanned: 0, tip: 0, done: false, error: "" },
  syncRunning: false,
  route: { name: "boot" },
};
let syncTimer = null;
let lockTimer = null;

const t = (fr, en) => (state.settings.lang === "fr" ? fr : en);
const vaultKey = () => `vault.${state.settings.net}`;
const saveSettings = () => store.set("settings", state.settings);

// --- Moteur ---------------------------------------------------------------------------------
// Les appels sont mis en file : pendant un lot de synchronisation le moteur sort le portefeuille
// de son état, et un second appel simultané le croirait verrouillé.
let chain = Promise.resolve();
function call(cmd, params = {}) {
  const run = async () => {
    const key = vaultKey();
    const res = JSON.parse(await engineCall(JSON.stringify({ cmd, ...params })));
    if (!res.ok) throw new Error(res.error || t("Erreur inconnue", "Unknown error"));
    const data = res.data ?? {};
    if (data.vault) {
      await store.set(key, data.vault);
      state.hasVault = true;
      delete data.vault;
    }
    if (data.wallet) state.wallet = data.wallet;
    return data;
  };
  const result = chain.then(run, run);
  chain = result.catch(() => {});
  return result;
}

// --- DOM ------------------------------------------------------------------------------------
function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [key, value] of Object.entries(props ?? {})) {
    if (value === undefined || value === null || value === false) continue;
    if (key === "class") el.className = value;
    else if (key.startsWith("on")) el.addEventListener(key.slice(2), value);
    else if (key in el && key !== "list") el[key] = value;
    else el.setAttribute(key, value === true ? "" : value);
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid === undefined || kid === null || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
  return el;
}

/// `append` qui accepte tableaux et valeurs absentes, comme `h`.
const put = (el, ...kids) => el.append(...kids.flat(Infinity).filter((kid) => kid !== undefined && kid !== null && kid !== false));
const field = (label, input) => h("label", { class: "field" }, label, input);
const btn = (label, onclick, cls = "") => h("button", { class: `btn ${cls}`, type: "button", onclick }, label);
const kv = (key, value, cls = "") => h("div", { class: "kv" }, h("span", {}, key), h("span", { class: cls }, value));
const password = (placeholder, auto = "current-password") =>
  h("input", { type: "password", placeholder, autocomplete: auto, spellcheck: false });

let toastTimer = null;
function toast(text) {
  const el = document.getElementById("toast");
  el.textContent = text;
  el.classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove("show"), 1600);
}

async function copy(text, what) {
  try {
    await navigator.clipboard.writeText(text);
    toast(what ?? t("Copié", "Copied"));
  } catch {
    toast(t("Copie impossible", "Could not copy"));
  }
}

/// Lance une action d'un bouton : le désactive le temps de l'appel, affiche l'erreur dans `box`.
function guard(box, action) {
  return async (event) => {
    const button = event.currentTarget;
    button.disabled = true;
    box.textContent = "";
    box.hidden = true;
    try {
      await action();
    } catch (e) {
      box.textContent = e.message;
      box.hidden = false;
    } finally {
      button.disabled = false;
    }
  };
}
const errorBox = () => h("div", { class: "notice err", hidden: true, role: "alert" });

const short = (text, n = 8) => (text.length > 2 * n + 1 ? `${text.slice(0, n)}…${text.slice(-n)}` : text);
const when = (unix) => (unix ? new Date(unix * 1000).toLocaleString(state.settings.lang, { dateStyle: "medium", timeStyle: "short" }) : "");

// --- Nœud et synchronisation ----------------------------------------------------------------
const nodeUrl = () => state.settings.nodes[state.settings.net] || DEFAULT_NODES[state.settings.net][0];

function originPattern(url) {
  const u = new URL(url);
  return `${u.protocol}//${u.hostname}/*`;
}

async function hasPermission(url) {
  if (!ext?.permissions) return true;
  try {
    return await ext.permissions.contains({ origins: [originPattern(url)] });
  } catch {
    return false;
  }
}

async function connectNode() {
  const custom = state.settings.nodes[state.settings.net];
  const candidates = custom ? [custom] : DEFAULT_NODES[state.settings.net];
  state.node = { status: "connecting", url: candidates[0], height: 0, error: "" };
  refreshLive();
  let lastError = "";
  for (const url of candidates) {
    if (!(await hasPermission(url))) {
      state.node = { status: "permission", url, height: 0, error: "" };
      refreshLive();
      return false;
    }
    try {
      const res = await call("node_connect", { url });
      state.node = { status: "ok", url: res.url, height: res.height, error: "" };
      refreshLive();
      startSync();
      return true;
    } catch (e) {
      lastError = e.message;
    }
  }
  state.node = { status: "error", url: candidates[0], height: 0, error: lastError };
  refreshLive();
  return false;
}

function startSync() {
  clearTimeout(syncTimer);
  if (!state.unlocked || state.node.status !== "ok" || state.syncRunning) return;
  syncLoop();
}

async function syncLoop() {
  state.syncRunning = true;
  let batch = 100;
  let found = false;
  const pendingBefore = state.wallet?.pending_in;
  try {
    while (state.unlocked && state.node.status === "ok") {
      const started = performance.now();
      const res = await call("sync", { max_blocks: batch });
      state.sync = { scanned: res.scanned, tip: res.tip, done: res.done, error: "" };
      if (res.new_outputs) found = true;
      refreshLive();
      if (res.done) break;
      // Lots d'environ deux secondes : l'interface reste réactive entre deux lots.
      const elapsed = performance.now() - started;
      if (elapsed < 1500) batch = Math.min(1000, batch * 2);
      else if (elapsed > 4000) batch = Math.max(25, batch >> 1);
      await new Promise((resolve) => setTimeout(resolve, 0));
    }
  } catch (e) {
    if (state.unlocked) state.sync.error = e.message;
  } finally {
    state.syncRunning = false;
    // Un paiement est apparu dans le mempool, ou vient d'en sortir (miné ou abandonné).
    if (state.wallet?.pending_in !== pendingBefore) found = true;
    refreshLive();
    // Un écran sans saisie en cours peut être redessiné pour montrer le paiement reçu.
    if (found && state.unlocked && state.route.name === "main" && ["home", "activity"].includes(state.route.tab)) render();
    if (state.unlocked) syncTimer = setTimeout(startSync, 20_000);
  }
}

function syncText() {
  const { node, sync } = state;
  if (node.status === "connecting") return ["busy", t("Connexion au nœud…", "Connecting to the node…")];
  if (node.status === "permission") return ["err", t("Nœud non autorisé (Réglages)", "Node not authorized (Settings)")];
  if (node.status === "error") return ["err", t("Nœud injoignable", "Node unreachable")];
  if (node.status !== "ok") return ["", t("Hors ligne", "Offline")];
  if (!state.unlocked) return ["ok", `${t("Nœud connecté · bloc", "Node connected · block")} ${node.height.toLocaleString(state.settings.lang)}`];
  if (sync.error) return ["err", sync.error];
  if (sync.done) return ["ok", `${t("À jour · bloc", "Up to date · block")} ${sync.scanned.toLocaleString(state.settings.lang)}`];
  if (!sync.tip) return ["busy", t("Synchronisation…", "Syncing…")];
  const left = Math.max(0, sync.tip - sync.scanned);
  return ["busy", `${t("Synchronisation", "Syncing")} ${syncPercent()} % · ${left.toLocaleString(state.settings.lang)} ${t("blocs restants", "blocks left")}`];
}

function syncPercent() {
  const start = state.wallet?.restore_height ?? 0;
  const { scanned, tip, done } = state.sync;
  if (done || tip <= start) return done ? 100 : 0;
  return Math.max(0, Math.min(100, Math.floor(((scanned - start) / (tip - start)) * 100)));
}

/// Met à jour ce qui change pendant la synchronisation sans redessiner l'écran (les champs en
/// cours de saisie ne sont pas touchés).
function refreshLive() {
  const [led, text] = syncText();
  for (const el of document.querySelectorAll("[data-live=led]")) el.className = `led ${led}`;
  for (const el of document.querySelectorAll("[data-live=sync]")) el.textContent = text;
  for (const el of document.querySelectorAll("[data-live=bar]")) {
    el.parentElement.hidden = state.node.status !== "ok" || state.sync.done;
    el.style.width = `${syncPercent()}%`;
  }
  if (!state.wallet) return;
  for (const el of document.querySelectorAll("[data-live=balance]")) el.textContent = state.wallet.balance;
  for (const el of document.querySelectorAll("[data-live=unlocked]")) {
    el.hidden = state.wallet.unlocked === state.wallet.balance;
    el.textContent = `${state.wallet.unlocked} XMR ${t("disponibles", "available")}`;
  }
}

// --- Verrouillage ---------------------------------------------------------------------------
function armAutolock() {
  clearTimeout(lockTimer);
  if (state.unlocked) lockTimer = setTimeout(lock, state.settings.autolock * 60_000);
}

async function lock() {
  clearTimeout(syncTimer);
  clearTimeout(lockTimer);
  state.unlocked = false;
  state.wallet = null;
  state.sync = { scanned: 0, tip: 0, done: false, error: "" };
  go(state.hasVault ? "unlock" : "welcome");
  await call("wallet_close").catch(() => {});
}

function opened() {
  state.unlocked = true;
  state.sync = { scanned: state.wallet.scanned_height, tip: 0, done: false, error: "" };
  armAutolock();
  if (state.node.status === "ok") startSync();
  else if (state.node.status !== "connecting") connectNode();
}

// --- Navigation -----------------------------------------------------------------------------
function go(name, extra = {}) {
  state.route = { name, ...extra };
  render();
}
const goTab = (tab, extra = {}) => go("main", { tab, ...extra });

function render() {
  const app = document.getElementById("app");
  const view = SCREENS[state.route.name]();
  app.replaceChildren(...[view].flat());
  refreshLive();
  app.querySelector("[autofocus]")?.focus();
}

function topBar(title, back) {
  return h(
    "header",
    { class: "bar" },
    back
      ? h("button", { class: "icon-btn", type: "button", onclick: back, "aria-label": t("Retour", "Back") }, "←")
      : h("img", { src: "logo.svg", alt: "" }),
    h("div", { class: "title" }, title),
    h("span", { class: `chip ${state.settings.net}` }, state.settings.net),
  );
}

// --- Écrans hors portefeuille ---------------------------------------------------------------
function netAndLang() {
  const net = h(
    "select",
    {
      "aria-label": t("Réseau", "Network"),
      onchange: async (e) => {
        state.settings.net = e.target.value;
        await saveSettings();
        state.hasVault = Boolean(await store.get(vaultKey()));
        go(state.hasVault ? "unlock" : "welcome");
        connectNode();
      },
    },
    h("option", { value: "stagenet", selected: state.settings.net === "stagenet" }, t("Stagenet (essai)", "Stagenet (test)")),
    h("option", { value: "mainnet", selected: state.settings.net === "mainnet" }, "Mainnet"),
  );
  const lang = h(
    "select",
    { "aria-label": t("Langue", "Language"), onchange: (e) => setLang(e.target.value) },
    h("option", { value: "en", selected: state.settings.lang === "en" }, "English"),
    h("option", { value: "fr", selected: state.settings.lang === "fr" }, "Français"),
  );
  return h("div", { class: "row" }, net, lang);
}

async function setLang(lang) {
  state.settings.lang = lang;
  document.documentElement.lang = lang;
  await saveSettings();
  await call("set_lang", { lang }).catch(() => {});
  render();
}

function nodeNotice() {
  return h("div", { class: "status" }, h("span", { "data-live": "led", class: "led" }), h("span", { "data-live": "sync" }));
}

function welcome() {
  return [
    topBar("MetalXMR"),
    h(
      "div",
      { class: "scroll" },
      h("div", { class: "card hero" },
        h("img", { src: "logo.svg", alt: "", width: 56, height: 56 }),
        h("h1", {}, t("Portefeuille Monero", "Monero wallet")),
        h("p", { class: "muted" }, t(
          "Vos clés restent dans l'extension, chiffrées sur le disque.",
          "Your keys stay in the extension, encrypted on disk.")),
      ),
      h("div", { class: "notice" }, t(
        "Logiciel alpha, non audité. Essayez-le sur stagenet. L'extension ne passe pas par Tor : le nœud voit votre adresse IP (jamais vos clés ni vos montants).",
        "Alpha software, not audited. Try it on stagenet. The extension does not use Tor: the node sees your IP address (never your keys or amounts).")),
      state.settings.net === "mainnet" &&
        h("div", { class: "notice err" }, t("Mainnet : de vrais fonds. N'y mettez pas de montant important.", "Mainnet: real funds. Do not put meaningful amounts on it.")),
      h("div", { class: "grow" }),
      nodeNotice(),
      btn(t("Créer un portefeuille", "Create a wallet"), () => go("create")),
      btn(t("Restaurer depuis une phrase secrète", "Restore from a secret phrase"), () => go("restore"), "secondary"),
      netAndLang(),
    ),
  ];
}

function newPasswordFields() {
  const first = password(t("Mot de passe", "Password"), "new-password");
  const second = password(t("Répéter le mot de passe", "Repeat the password"), "new-password");
  const read = () => {
    if (first.value !== second.value) throw new Error(t("Les deux mots de passe diffèrent", "The two passwords differ"));
    const value = first.value;
    return value;
  };
  const clear = () => {
    first.value = "";
    second.value = "";
  };
  const nodes = [
    field(t("Mot de passe du coffre (10 caractères au moins)", "Vault password (at least 10 characters)"), first),
    field(t("Confirmation", "Confirmation"), second),
  ];
  return { nodes, read, clear };
}

function create() {
  const pw = newPasswordFields();
  const box = errorBox();
  return [
    topBar(t("Nouveau portefeuille", "New wallet"), () => go("welcome")),
    h(
      "div",
      { class: "scroll" },
      h("p", { class: "muted" }, t(
        "Ce mot de passe chiffre le coffre. Il n'existe aucun moyen de le retrouver : seule la phrase secrète permet de restaurer le portefeuille.",
        "This password encrypts the vault. There is no way to recover it: only the secret phrase can restore the wallet.")),
      pw.nodes,
      box,
      h("div", { class: "grow" }),
      nodeNotice(),
      btn(t("Créer", "Create"), guard(box, async () => {
        if (state.node.status !== "ok" && !(await connectNode())) {
          throw new Error(t("Un nœud joignable est nécessaire pour créer le portefeuille.", "A reachable node is needed to create the wallet."));
        }
        const res = await call("wallet_create", { net: state.settings.net, password: pw.read() });
        pw.clear();
        opened();
        go("seed", { words: res.mnemonic.split(" "), fresh: true });
      })),
    ),
  ];
}

function restore() {
  const pw = newPasswordFields();
  const box = errorBox();
  const phrase = h("textarea", { rows: 4, placeholder: t("25 mots séparés par des espaces", "25 words separated by spaces"), spellcheck: false, autocomplete: "off", autofocus: true });
  const height = h("input", { type: "text", inputMode: "numeric", placeholder: t("0 si vous ne savez pas (plus lent)", "0 if you do not know (slower)") });
  return [
    topBar(t("Restaurer", "Restore"), () => go("welcome")),
    h(
      "div",
      { class: "scroll" },
      field(t("Phrase secrète", "Secret phrase"), phrase),
      field(t("Hauteur de restauration (bloc de création du portefeuille)", "Restore height (block the wallet was created at)"), height),
      pw.nodes,
      box,
      btn(t("Restaurer", "Restore"), guard(box, async () => {
        const from = height.value.trim() === "" ? 0 : Number(height.value.trim());
        if (!Number.isSafeInteger(from) || from < 0) throw new Error(t("Hauteur invalide", "Invalid height"));
        const mnemonic = phrase.value.trim().toLowerCase().split(/\s+/).join(" ");
        await call("wallet_restore", { net: state.settings.net, password: pw.read(), mnemonic, restore_height: from });
        phrase.value = "";
        pw.clear();
        opened();
        goTab("home");
      })),
    ),
  ];
}

function seed() {
  const { words, fresh } = state.route;
  const done = () => {
    state.route.words = null;
    fresh ? goTab("home") : goTab("settings");
  };
  const check = h("input", { type: "checkbox", onchange: (e) => (next.disabled = !e.target.checked) });
  const next = btn(t("Continuer", "Continue"), done);
  next.disabled = fresh;
  return [
    topBar(t("Phrase secrète", "Secret phrase"), fresh ? null : done),
    h(
      "div",
      { class: "scroll" },
      h("div", { class: "notice" }, t(
        "Écrivez ces 25 mots sur papier, dans l'ordre. Quiconque les lit peut dépenser vos fonds ; sans eux, un portefeuille perdu l'est pour de bon.",
        "Write these 25 words on paper, in order. Anyone who reads them can spend your funds; without them, a lost wallet is lost for good.")),
      h("div", { class: "seed" }, words.map((word, i) => h("div", {}, h("b", {}, i + 1), word))),
      h("div", { class: "grow" }),
      fresh && h("label", { class: "row small muted" }, check, t("Je les ai écrits sur papier", "I wrote them down on paper")),
      next,
    ),
  ];
}

function unlock() {
  const pw = password(t("Mot de passe", "Password"));
  pw.autofocus = true;
  const box = errorBox();
  const open = guard(box, async () => {
    const vault = await store.get(vaultKey());
    if (!vault) throw new Error(t("Aucun coffre enregistré", "No stored vault"));
    await call("wallet_open", { vault, password: pw.value });
    pw.value = "";
    opened();
    goTab("home");
  });
  const button = btn(t("Déverrouiller", "Unlock"), open);
  pw.addEventListener("keydown", (e) => e.key === "Enter" && button.click());
  return [
    topBar("MetalXMR"),
    h(
      "div",
      { class: "scroll" },
      h("div", { class: "grow" }),
      h("div", { class: "col center mid" },
        h("img", { src: "logo.svg", alt: "", width: 64, height: 64 }),
        h("h1", {}, t("Portefeuille verrouillé", "Wallet locked"))),
      field(t("Mot de passe du coffre", "Vault password"), pw),
      box,
      button,
      h("div", { class: "grow" }),
      netAndLang(),
    ),
  ];
}

function busy() {
  return [
    topBar("MetalXMR"),
    h("div", { class: "scroll" }, h("div", { class: "grow" }),
      h("p", { class: "center muted" }, state.route.text ?? t("Chargement…", "Loading…")),
      state.route.retry && btn(t("Réessayer", "Try again"), () => location.reload(), "secondary"),
      h("div", { class: "grow" })),
  ];
}

// --- Portefeuille ---------------------------------------------------------------------------
function main() {
  const tabs = [
    ["home", "◎", t("Accueil", "Home")],
    ["receive", "↓", t("Recevoir", "Receive")],
    ["send", "↑", t("Envoyer", "Send")],
    ["activity", "≡", t("Activité", "Activity")],
    ["settings", "⚙", t("Réglages", "Settings")],
  ];
  const tab = state.route.tab;
  const body = h("div", { class: "scroll" });
  const titled = tabs.find(([id]) => id === tab);
  TABS[tab](body);
  return [
    topBar(tab === "home" ? "MetalXMR" : titled[2], state.route.back),
    body,
    h("nav", { class: "tabs" }, tabs.map(([id, glyph, label]) =>
      h("button", { type: "button", class: id === tab ? "on" : "", "aria-current": id === tab ? "page" : null, onclick: () => goTab(id) },
        h("span", { class: "glyph", "aria-hidden": "true" }, glyph), label))),
  ];
}

function txItem(entry) {
  const title = entry.coinbase
    ? t("Récompense de minage", "Mining reward")
    : entry.incoming
      ? entry.label || t("Reçu", "Received")
      : entry.note || (entry.dest ? short(entry.dest, 6) : t("Envoyé", "Sent"));
  const sub = entry.height ? when(entry.time) || `${t("bloc", "block")} ${entry.height}` : t("En attente", "Pending");
  return h("button", { class: "item", type: "button", onclick: () => goTab("activity", { tx: entry.tx, back: () => goTab(state.route.tab === "home" ? "home" : "activity") }) },
    h("span", { class: `dot ${entry.incoming ? "in" : "out"}`, "aria-hidden": "true" }, entry.incoming ? "↓" : "↑"),
    h("span", { class: "main" }, h("div", {}, title), h("div", { class: "small faint" }, sub)),
    h("span", { class: `amount ${entry.incoming ? "in" : ""}` }, `${entry.incoming ? "+" : "−"}${entry.amount}`));
}

async function fill(body, loader) {
  try {
    put(body, ...[await loader()].flat().filter(Boolean));
    refreshLive();
  } catch (e) {
    if (state.unlocked) put(body, h("div", { class: "notice err" }, e.message));
  }
}

const TABS = {
  home(body) {
    put(body, 
      h("div", { class: "card hero" },
        h("h2", {}, t("Solde", "Balance")),
        h("div", { class: "balance" }, h("b", { "data-live": "balance" }, state.wallet.balance), h("span", {}, "XMR")),
        h("div", { class: "small muted", "data-live": "unlocked", hidden: true }),
        state.wallet.pending_in && state.wallet.pending_in !== "0" && h("div", { class: "small faint" }, `+${state.wallet.pending_in} XMR ${t("en route, en attente de confirmation", "incoming, waiting for confirmation")}`),
        state.wallet.pending_out !== "0" && h("div", { class: "small faint" }, `${state.wallet.pending_out} XMR ${t("de monnaie en attente", "of change pending")}`),
        h("div", { class: "progress", hidden: true }, h("div", { "data-live": "bar" })),
        nodeNotice()),
      h("div", { class: "row" },
        btn(t("Recevoir", "Receive"), () => goTab("receive"), "secondary"),
        btn(t("Envoyer", "Send"), () => goTab("send"))),
    );
    fill(body, async () => {
      const history = await call("history");
      if (!history.length) return h("p", { class: "center faint small" }, t("Aucune transaction pour l'instant.", "No transactions yet."));
      return h("div", { class: "card" }, h("h2", {}, t("Activité récente", "Recent activity")), h("div", { class: "list" }, history.slice(0, 5).map(txItem)));
    });
  },

  receive(body) {
    fill(body, async () => {
      const list = await call("addresses");
      const index = Math.min(state.route.index ?? 0, list.length - 1);
      const current = list[index];
      const amount = h("input", { type: "text", inputMode: "decimal", placeholder: t("Montant demandé (facultatif)", "Requested amount (optional)") });
      const qrBox = h("div", { class: "qr" });
      const link = () => (/^\d+(\.\d{1,12})?$/.test(amount.value.trim()) ? `monero:${current.address}?tx_amount=${amount.value.trim()}` : current.address);
      const draw = async () => {
        try {
          qrBox.replaceChildren(qrSvg((await call("qr", { text: link() })).rows));
        } catch {
          qrBox.replaceChildren();
        }
      };
      amount.addEventListener("input", draw);
      draw();
      const label = h("input", { type: "text", value: current.label ?? "", maxLength: 60, placeholder: t("Libellé (facultatif)", "Label (optional)") });
      label.addEventListener("change", async () => {
        await call("set_label", { index: current.index, label: label.value }).catch((e) => toast(e.message));
      });
      return [
        h("div", { class: "card" },
          h("h2", {}, index === 0 ? t("Adresse principale", "Main address") : `${t("Sous-adresse", "Subaddress")} ${index}`),
          qrBox,
          h("div", { class: "mono" }, current.address),
          h("div", { class: "row" },
            btn(t("Copier l'adresse", "Copy address"), () => copy(current.address), "small"),
            btn(t("Copier le lien", "Copy link"), () => copy(link()), "small secondary")),
          amount,
          label),
        h("div", { class: "card" },
          h("div", { class: "row between" }, h("h2", {}, t("Vos adresses", "Your addresses")),
            btn(t("Nouvelle", "New"), async () => {
              const created = await call("new_subaddress");
              goTab("receive", { index: created.index });
            }, "small secondary")),
          h("p", { class: "small faint" }, t("Une sous-adresse par payeur évite qu'ils puissent relier vos paiements.", "One subaddress per payer keeps them from linking your payments.")),
          h("div", { class: "list" }, list.map((a) =>
            h("button", { class: "item", type: "button", onclick: () => goTab("receive", { index: a.index }) },
              h("span", { class: "dot" }, a.index),
              h("span", { class: "main" }, h("div", {}, a.label || (a.index === 0 ? t("Principale", "Main") : `${t("Sous-adresse", "Subaddress")} ${a.index}`)),
                h("div", { class: "small faint" }, short(a.address, 10))))))),
      ];
    });
  },

  send(body) {
    if (state.route.review) return reviewSend(body);
    if (state.route.sent) return sentDone(body);
    const draft = state.route.draft ?? { dests: [{ dest: "", amount: "" }], priority: "normal" };
    const box = errorBox();
    const rows = h("div", { class: "col" });
    const contactList = h("datalist", { id: "contacts" });
    call("contacts").then((res) => contactList.replaceChildren(...res.contacts.map((c) => h("option", { value: c.address }, c.name)))).catch(() => {});

    const drawRows = () => {
      rows.replaceChildren(...draft.dests.map((d, i) => {
        const dest = h("input", { type: "text", value: d.dest, list: "contacts", placeholder: t("Adresse ou lien monero:", "Address or monero: link"), spellcheck: false, autocomplete: "off" });
        const amount = h("input", { type: "text", value: d.amount, inputMode: "decimal", placeholder: t("Montant en XMR", "Amount in XMR") });
        dest.addEventListener("input", () => {
          const parsed = parseLink(dest.value);
          if (parsed) {
            dest.value = parsed.address;
            if (parsed.amount) amount.value = d.amount = parsed.amount;
          }
          d.dest = dest.value.trim();
        });
        amount.addEventListener("input", () => (d.amount = amount.value.trim()));
        return h("div", { class: "card" },
          draft.dests.length > 1 && h("div", { class: "row between" }, h("h2", {}, `${t("Destinataire", "Recipient")} ${i + 1}`),
            h("button", { class: "link", type: "button", onclick: () => { draft.dests.splice(i, 1); drawRows(); } }, t("Retirer", "Remove"))),
          dest,
          h("div", { class: "row" }, amount,
            draft.dests.length === 1 && btn(t("Tout", "All"), () => { amount.value = d.amount = "all"; }, "small secondary")));
      }));
    };
    drawRows();

    const priority = h("select", { onchange: (e) => (draft.priority = e.target.value) },
      [["low", t("Frais bas (lent)", "Low fee (slow)")], ["normal", t("Frais normaux", "Normal fee")], ["high", t("Frais élevés", "High fee")], ["urgent", t("Urgent", "Urgent")]]
        .map(([value, label]) => h("option", { value, selected: draft.priority === value }, label)));

    put(body, 
      contactList,
      rows,
      h("button", { class: "link", type: "button", onclick: () => { draft.dests.push({ dest: "", amount: "" }); drawRows(); } }, t("+ Ajouter un destinataire", "+ Add a recipient")),
      field(t("Priorité", "Priority"), priority),
      h("p", { class: "small faint" }, `${state.wallet.unlocked} XMR ${t("disponibles", "available")}`),
      box,
      btn(t("Continuer", "Continue"), guard(box, async () => {
        if (draft.dests.some((d) => !d.dest || !d.amount)) throw new Error(t("Adresse et montant requis", "Address and amount required"));
        const review = await call("send_prepare", { dests: draft.dests.map((d) => ({ dest: d.dest, amount: d.amount.replace(",", ".") })), priority: draft.priority });
        goTab("send", { review, draft });
      })),
    );
  },

  activity(body) {
    if (state.route.tx) return txDetail(body);
    fill(body, async () => {
      const history = await call("history");
      if (!history.length) return h("p", { class: "center faint" }, t("Aucune transaction pour l'instant.", "No transactions yet."));
      return h("div", { class: "card" }, h("div", { class: "list" }, history.map(txItem)));
    });
  },

  settings(body) {
    const section = SETTINGS[state.route.section ?? "index"];
    section(body);
  },
};

function qrSvg(rows) {
  const ns = "http://www.w3.org/2000/svg";
  const size = rows.length + 8; // marge de quatre modules
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", `0 0 ${size} ${size}`);
  svg.setAttribute("shape-rendering", "crispEdges");
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", "QR code");
  let d = "";
  rows.forEach((row, y) => {
    for (let x = 0; x < row.length; x++) if (row[x] === "1") d += `M${x + 4} ${y + 4}h1v1h-1z`;
  });
  const path = document.createElementNS(ns, "path");
  path.setAttribute("d", d);
  path.setAttribute("fill", "#000");
  svg.append(path);
  return svg;
}

/// Lien `monero:adresse?tx_amount=…` : rend l'adresse et le montant, ou rien si ce n'en est pas un.
function parseLink(text) {
  const match = /^monero:([1-9A-HJ-NP-Za-km-z]{95,106})(?:\?(.*))?$/.exec(text.trim());
  if (!match) return null;
  const amount = new URLSearchParams(match[2] ?? "").get("tx_amount");
  return { address: match[1], amount: amount && /^\d+(\.\d{1,12})?$/.test(amount) ? amount : "" };
}

function reviewSend(body) {
  const { review, draft } = state.route;
  const pw = password(t("Mot de passe pour signer", "Password to sign"));
  pw.autofocus = true;
  const box = errorBox();
  const cancel = async () => {
    await call("send_cancel").catch(() => {});
    goTab("send", { draft });
  };
  put(body, 
    h("div", { class: "card" },
      h("h2", {}, t("Vérifiez avant de signer", "Check before signing")),
      review.dests.map((d) => h("div", { class: "col tight" }, h("div", { class: "mono" }, d.dest), h("div", { class: "amount" }, `${d.amount} XMR`))),
      kv(t("Frais", "Fee"), `${review.fee} XMR`),
      kv(t("Total débité", "Total debited"), `${review.total} XMR`, "amount")),
    h("div", { class: "notice" }, t("Un paiement Monero ne peut pas être annulé.", "A Monero payment cannot be undone.")),
    field(t("Mot de passe du coffre", "Vault password"), pw),
    box,
    btn(t("Signer et envoyer", "Sign and send"), guard(box, async () => {
      const res = await call("send_commit", { password: pw.value });
      pw.value = "";
      goTab("send", { sent: res.tx });
    })),
    btn(t("Annuler", "Cancel"), cancel, "secondary"),
  );
}

function sentDone(body) {
  const tx = state.route.sent;
  put(body, 
    h("div", { class: "grow" }),
    h("div", { class: "card hero" },
      h("h1", {}, t("Envoyé", "Sent")),
      h("p", { class: "muted small" }, t("La transaction a été diffusée. Elle sera confirmée dans quelques minutes.", "The transaction was broadcast. It will confirm in a few minutes.")),
      h("div", { class: "mono" }, tx),
      btn(t("Copier l'identifiant", "Copy the transaction id"), () => copy(tx), "small secondary")),
    h("div", { class: "grow" }),
    btn(t("Terminé", "Done"), () => goTab("home")),
  );
}

function txDetail(body) {
  fill(body, async () => {
    const entry = (await call("history")).find((e) => e.tx === state.route.tx);
    if (!entry) return h("p", { class: "center faint" }, t("Transaction introuvable.", "Transaction not found."));
    const note = h("input", { type: "text", value: entry.note ?? "", maxLength: 200, placeholder: t("Note personnelle", "Personal note") });
    note.addEventListener("change", () => call("set_note", { tx: entry.tx, note: note.value }).then(() => toast(t("Note enregistrée", "Note saved")), (e) => toast(e.message)));
    const dests = entry.dests?.length ? entry.dests : entry.dest ? [{ dest: entry.dest, amount: entry.amount }] : [];
    return [
      h("div", { class: "card hero" },
        h("h2", {}, entry.coinbase ? t("Récompense de minage", "Mining reward") : entry.incoming ? t("Reçu", "Received") : t("Envoyé", "Sent")),
        h("div", { class: "balance" }, `${entry.incoming ? "+" : "−"}${entry.amount}`, h("span", {}, "XMR"))),
      h("div", { class: "card" },
        kv(t("État", "Status"), entry.height ? `${entry.confirmations} ${t("confirmations", "confirmations")}` : t("En attente", "Pending")),
        entry.height && kv(t("Bloc", "Block"), entry.height),
        entry.time && kv(t("Date", "Date"), when(entry.time)),
        entry.fee && kv(t("Frais", "Fee"), `${entry.fee} XMR`),
        entry.incoming && entry.subaddress != null && kv(t("Reçu sur", "Received on"), entry.label || (entry.subaddress === 0 ? t("Adresse principale", "Main address") : `${t("Sous-adresse", "Subaddress")} ${entry.subaddress}`)),
        dests.map((d) => kv(t("Destinataire", "Recipient"), `${short(d.dest, 8)} · ${d.amount}`)),
        kv(t("Identifiant", "Transaction id"), short(entry.tx, 10), "mono"),
        h("div", { class: "row" },
          btn(t("Copier l'identifiant", "Copy id"), () => copy(entry.tx), "small secondary"),
          entry.has_proof && btn(t("Copier la preuve", "Copy proof"), async () => {
            const proof = await call("tx_proof", { tx: entry.tx });
            copy(`txid: ${proof.tx}\ntx_key: ${proof.tx_key}\n${proof.dests.map((d) => `address: ${d.dest} (${d.amount} XMR)`).join("\n")}`,
              t("Preuve de paiement copiée", "Payment proof copied"));
          }, "small secondary"))),
      h("div", { class: "card" }, h("h2", {}, t("Note", "Note")), note),
    ];
  });
}

// --- Réglages -------------------------------------------------------------------------------
const settingsBack = () => goTab("settings");
const openSection = (section) => goTab("settings", { section, back: settingsBack });
const rowLink = (label, onclick, detail) =>
  h("button", { class: "item", type: "button", onclick }, h("span", { class: "main" }, h("div", {}, label), detail && h("div", { class: "small faint" }, detail)), h("span", { class: "faint", "aria-hidden": "true" }, "›"));

/// Demande le mot de passe puis lance `action(motDePasse)`.
function passwordForm(body, intro, label, action, extra = []) {
  const pw = password(t("Mot de passe", "Password"));
  const box = errorBox();
  put(body, 
    intro && h("p", { class: "muted" }, intro),
    extra,
    field(t("Mot de passe du coffre", "Vault password"), pw),
    box,
    btn(label, guard(box, async () => {
      const value = pw.value;
      pw.value = "";
      await action(value);
    })),
  );
}

const SETTINGS = {
  index(body) {
    const autolock = h("select", {
      onchange: async (e) => {
        state.settings.autolock = Number(e.target.value);
        await saveSettings();
        armAutolock();
      },
    }, AUTOLOCK_CHOICES.map((m) => h("option", { value: m, selected: state.settings.autolock === m }, `${m} min`)));
    const lang = h("select", { onchange: (e) => setLang(e.target.value) },
      h("option", { value: "en", selected: state.settings.lang === "en" }, "English"),
      h("option", { value: "fr", selected: state.settings.lang === "fr" }, "Français"));
    put(body, 
      h("div", { class: "card" },
        h("div", { class: "list" },
          rowLink(t("Nœud Monero", "Monero node"), () => openSection("node"), new URL(state.node.url || nodeUrl()).host),
          rowLink(t("Carnet d'adresses", "Address book"), () => openSection("contacts")),
          rowLink(t("Phrase secrète", "Secret phrase"), () => openSection("phrase")),
          rowLink(t("Changer le mot de passe", "Change password"), () => openSection("password")),
          rowLink(t("Rescanner la chaîne", "Rescan the chain"), () => openSection("rescan")),
          rowLink(t("Changer de réseau", "Switch network"), () => openSection("network"), state.settings.net))),
      h("div", { class: "card" },
        field(t("Verrouillage automatique après", "Auto-lock after"), autolock),
        field(t("Langue", "Language"), lang)),
      !new URLSearchParams(location.search).has("tab") && ext?.tabs &&
        btn(t("Ouvrir dans un onglet", "Open in a tab"), async () => {
          await lock();
          ext.tabs.create({ url: `${location.pathname}?tab` });
          window.close();
        }, "secondary"),
      btn(t("Verrouiller", "Lock"), lock, "secondary"),
      btn(t("Supprimer ce portefeuille de l'extension", "Remove this wallet from the extension"), () => openSection("remove"), "danger"),
      h("p", { class: "center faint small" }, `MetalXMR ${ext?.runtime?.getManifest?.().version ?? ""}`),
    );
  },

  node(body) {
    const url = h("input", { type: "text", value: state.settings.nodes[state.settings.net] ?? "", placeholder: nodeUrl(), spellcheck: false, autocomplete: "off" });
    const box = errorBox();
    put(body, 
      h("p", { class: "muted" }, t(
        "Le nœud ne voit jamais vos clés ni vos montants, mais il voit votre adresse IP : l'extension ne passe pas par Tor. HTTPS obligatoire, sauf sur cette machine (127.0.0.1). Laissez vide pour les nœuds publics par défaut.",
        "The node never sees your keys or amounts, but it sees your IP address: the extension does not use Tor. HTTPS required, except on this machine (127.0.0.1). Leave empty for the default public nodes.")),
      h("div", { class: "card" }, nodeNotice(), state.node.height > 0 && kv(t("Hauteur", "Height"), state.node.height.toLocaleString(state.settings.lang)), kv(t("Nœud", "Node"), state.node.url || nodeUrl())),
      field(t("Votre nœud", "Your node"), url),
      box,
      btn(t("Enregistrer et connecter", "Save and connect"), guard(box, async () => {
        const value = url.value.trim().replace(/\/+$/, "");
        if (value) {
          let parsed;
          try {
            parsed = new URL(value);
          } catch {
            throw new Error(t("URL de nœud invalide", "Invalid node URL"));
          }
          const local = ["127.0.0.1", "localhost"].includes(parsed.hostname);
          if (parsed.protocol !== "https:" && !(parsed.protocol === "http:" && local)) {
            throw new Error(t("Connexion en clair refusée : utilisez https", "Cleartext connection refused: use https"));
          }
          // La demande d'autorisation doit suivre directement le clic.
          if (ext?.permissions && !(await ext.permissions.request({ origins: [originPattern(value)] }))) {
            throw new Error(t("Autorisation refusée pour ce nœud", "Permission denied for this node"));
          }
          state.settings.nodes[state.settings.net] = value;
        } else {
          delete state.settings.nodes[state.settings.net];
        }
        await saveSettings();
        clearTimeout(syncTimer);
        const ok = await connectNode();
        if (!ok) throw new Error(state.node.error || t("Nœud injoignable", "Node unreachable"));
        openSection("node");
      })),
    );
  },

  contacts(body) {
    const name = h("input", { type: "text", maxLength: 60, placeholder: t("Nom", "Name") });
    const address = h("input", { type: "text", placeholder: t("Adresse Monero", "Monero address"), spellcheck: false, autocomplete: "off" });
    const box = errorBox();
    const listBox = h("div", { class: "list" });
    const draw = (contacts) => listBox.replaceChildren(...(contacts.length
      ? contacts.map((c) => h("div", { class: "item" },
          h("span", { class: "main" }, h("div", {}, c.name), h("div", { class: "small faint" }, short(c.address, 10))),
          h("button", { class: "link", type: "button", onclick: () => copy(c.address) }, t("Copier", "Copy")),
          h("button", { class: "link bad", type: "button", onclick: async () => draw((await call("contact_delete", { address: c.address })).contacts) }, t("Retirer", "Remove"))))
      : [h("p", { class: "faint small" }, t("Aucun contact.", "No contacts."))]));
    call("contacts").then((res) => draw(res.contacts)).catch(() => {});
    put(body, 
      h("div", { class: "card" }, listBox),
      h("div", { class: "card" }, h("h2", {}, t("Ajouter", "Add")), name, address, box,
        btn(t("Enregistrer", "Save"), guard(box, async () => {
          draw((await call("contact_save", { name: name.value, address: address.value })).contacts);
          name.value = address.value = "";
        }), "small")),
    );
  },

  phrase(body) {
    passwordForm(body,
      t("La phrase secrète donne le contrôle total des fonds. Assurez-vous que personne ne regarde l'écran.", "The secret phrase gives full control of the funds. Make sure nobody is watching the screen."),
      t("Afficher la phrase", "Show the phrase"),
      async (pw) => {
        const res = await call("mnemonic", { password: pw });
        go("seed", { words: res.mnemonic.split(" "), fresh: false });
      });
  },

  password(body) {
    const fresh = newPasswordFields();
    passwordForm(body, null, t("Changer le mot de passe", "Change password"), async (pw) => {
      await call("change_password", { password: pw, new_password: fresh.read() });
      fresh.clear();
      toast(t("Mot de passe changé", "Password changed"));
      settingsBack();
    }, fresh.nodes);
  },

  rescan(body) {
    const from = h("input", { type: "text", inputMode: "numeric", placeholder: String(state.wallet.restore_height) });
    passwordForm(body,
      t("Efface l'historique lu sur la chaîne et le relit depuis la hauteur de restauration. Libellés, notes et contacts sont gardés.", "Clears the history read from the chain and reads it again from the restore height. Labels, notes and contacts are kept."),
      t("Rescanner", "Rescan"),
      async (pw) => {
        const params = { password: pw };
        if (from.value.trim() !== "") {
          params.from = Number(from.value.trim());
          if (!Number.isSafeInteger(params.from) || params.from < 0) throw new Error(t("Hauteur invalide", "Invalid height"));
        }
        await call("rescan", params);
        state.sync = { scanned: state.wallet.scanned_height, tip: 0, done: false, error: "" };
        startSync();
        goTab("home");
      },
      field(t("Depuis le bloc (facultatif)", "From block (optional)"), from));
  },

  network(body) {
    const other = state.settings.net === "mainnet" ? "stagenet" : "mainnet";
    put(body, 
      h("p", { class: "muted" }, t(
        "Chaque réseau a son propre portefeuille. Changer de réseau verrouille celui-ci ; il reste enregistré.",
        "Each network has its own wallet. Switching network locks this one; it stays stored.")),
      other === "mainnet" && h("div", { class: "notice err" }, t("Mainnet : de vrais fonds, sur un logiciel alpha non audité.", "Mainnet: real funds, on unaudited alpha software.")),
      btn(`${t("Passer sur", "Switch to")} ${other}`, async () => {
        // Fermé avant de changer de réseau : rien de l'ancien portefeuille ne survit au changement.
        clearTimeout(syncTimer);
        clearTimeout(lockTimer);
        state.unlocked = false;
        state.wallet = null;
        await call("wallet_close").catch(() => {});
        state.settings.net = other;
        await saveSettings();
        state.hasVault = Boolean(await store.get(vaultKey()));
        state.sync = { scanned: 0, tip: 0, done: false, error: "" };
        go(state.hasVault ? "unlock" : "welcome");
        connectNode();
      }),
    );
  },

  remove(body) {
    const sure = h("input", { type: "checkbox" });
    passwordForm(body,
      t("Le coffre chiffré est effacé de ce navigateur. Sans la phrase secrète, les fonds sont perdus pour de bon.", "The encrypted vault is erased from this browser. Without the secret phrase, the funds are lost for good."),
      t("Supprimer définitivement", "Remove permanently"),
      async (pw) => {
        if (!sure.checked) throw new Error(t("Confirmez que la phrase secrète est sauvegardée", "Confirm that the secret phrase is backed up"));
        await call("check_password", { password: pw });
        const key = vaultKey();
        clearTimeout(syncTimer);
        clearTimeout(lockTimer);
        state.unlocked = false;
        state.wallet = null;
        await call("wallet_close").catch(() => {});
        await store.remove(key);
        state.hasVault = false;
        go("welcome");
      },
      h("label", { class: "row small muted" }, sure, t("J'ai la phrase secrète sur papier", "I have the secret phrase on paper")));
  },
};

const SCREENS = { boot: busy, busy, welcome, create, restore, seed, unlock, main };

// --- Démarrage ------------------------------------------------------------------------------
async function boot() {
  if (new URLSearchParams(location.search).has("tab")) document.documentElement.classList.add("tab");
  Object.assign(state.settings, (await store.get("settings")) ?? {});
  if (!DEFAULT_NODES[state.settings.net]) state.settings.net = "stagenet";
  if (!AUTOLOCK_CHOICES.includes(state.settings.autolock)) state.settings.autolock = 5;
  document.documentElement.lang = state.settings.lang;
  render();

  // Une seule fenêtre à la fois : deux moteurs écriraient chacun leur version du coffre.
  const alone = await new Promise((resolve) => {
    if (!navigator.locks) return resolve(true);
    navigator.locks.request("metalxmr-wallet", { ifAvailable: true }, (held) => {
      resolve(Boolean(held));
      return held ? new Promise(() => {}) : undefined;
    });
  });
  if (!alone) {
    return go("busy", { text: t("MetalXMR est déjà ouvert dans une autre fenêtre. Fermez-la, puis réessayez.", "MetalXMR is already open in another window. Close it, then try again."), retry: true });
  }

  try {
    await init({ module_or_path: new URL("./pkg/metalxmr_ext_bg.wasm", import.meta.url) });
  } catch (e) {
    return go("busy", { text: `${t("Le moteur n'a pas pu démarrer :", "The engine could not start:")} ${e.message}`, retry: true });
  }
  await call("set_lang", { lang: state.settings.lang });
  state.hasVault = Boolean(await store.get(vaultKey()));
  go(state.hasVault ? "unlock" : "welcome");
  connectNode();

  for (const event of ["pointerdown", "keydown"]) document.addEventListener(event, armAutolock, { passive: true });
}

boot();
