// Essai du moteur WebAssembly de l'extension hors navigateur, sur stagenet :
//   node scripts/test-ext.mjs
import { readFile } from "node:fs/promises";
import init, { call } from "../extension/pkg/metalxmr_ext.js";

await init({ module_or_path: await readFile(new URL("../extension/pkg/metalxmr_ext_bg.wasm", import.meta.url)) });

async function run(cmd, params = {}, show = true) {
  const t = Date.now();
  const res = JSON.parse(await call(JSON.stringify({ cmd, ...params })));
  const view = JSON.parse(JSON.stringify(res));
  if (view.data?.mnemonic) view.data.mnemonic = "<masquée>";
  if (view.data?.vault) view.data.vault = `<${view.data.vault.length} caractères>`;
  if (show) console.log(`${cmd} (${Date.now() - t} ms) →`, JSON.stringify(view).slice(0, 300));
  return res;
}
const ok = (res, what) => { if (!res.ok) { console.error("ÉCHEC :", what, res.error); process.exit(1); } return res.data; };
const ko = (res, what) => { if (res.ok) { console.error("ÉCHEC (aurait dû être refusé) :", what); process.exit(1); } };

ko(await run("node_connect", { url: "http://stagenet.xmr.kernal.eu:38081" }), "nœud en clair");
ko(await run("node_connect", { url: "https://user@evil.example/path" }), "URL piégée");
ok(await run("node_connect", { url: "https://stagenet.xmr.kernal.eu:38089" }), "connexion au nœud");

const password = "mot de passe d'essai";
const created = ok(await run("wallet_create", { net: "stagenet", password }), "création");
const words = created.mnemonic.split(" ");
if (words.length !== 25) { console.error("ÉCHEC : phrase de", words.length, "mots"); process.exit(1); }

const synced = ok(await run("sync", { max_blocks: 50 }), "synchronisation");
let vault = synced.vault ?? created.vault;
vault = ok(await run("new_subaddress"), "sous-adresse").vault;
ok(await run("history"), "historique");

// Libellés, notes, carnet d'adresses, QR code : tout ce qui modifie le portefeuille rend le coffre.
if (!ok(await run("set_label", { index: 1, label: "Loyer" }), "libellé").vault) { console.error("ÉCHEC : libellé sans coffre"); process.exit(1); }
const addresses = ok(await run("addresses"), "adresses");
if (addresses[1]?.label !== "Loyer") { console.error("ÉCHEC : libellé perdu"); process.exit(1); }
const book = ok(await run("contact_save", { name: "Moi", address: addresses[1].address }), "contact");
if (book.contacts.length !== 1) { console.error("ÉCHEC : contact absent"); process.exit(1); }
ko(await run("contact_save", { name: "Faux", address: "pas une adresse" }), "contact avec une adresse invalide");
if (ok(await run("contact_delete", { address: addresses[1].address }), "retrait du contact").contacts.length !== 0) { console.error("ÉCHEC : contact resté"); process.exit(1); }
ko(await run("set_note", { tx: "zz", note: "x" }), "note sur un identifiant invalide");
ko(await run("tx_proof", { tx: "00".repeat(32) }), "preuve d'une transaction inconnue");
const qr = ok(await run("qr", { text: `monero:${addresses[0].address}?tx_amount=1.5` }, false), "QR code");
if (qr.rows.length < 21 || qr.rows.some((r) => r.length !== qr.rows.length)) { console.error("ÉCHEC : QR code mal formé"); process.exit(1); }
ko(await run("check_password", { password: "mauvais" }), "contrôle d'un mauvais mot de passe");
ok(await run("check_password", { password }), "contrôle du mot de passe");
ko(await run("change_password", { password: "mauvais", new_password: "un autre mot de passe" }), "changement avec un mauvais mot de passe");
ko(await run("change_password", { password, new_password: "court" }), "nouveau mot de passe trop faible");
ko(await run("send_prepare", { dests: [{ dest: addresses[1].address, amount: "1" }] }), "envoi sans fonds");
ko(await run("mnemonic", { vault, password: "mauvais" }), "phrase secrète avec un mauvais mot de passe");
ok(await run("wallet_close"), "fermeture");
ko(await run("wallet_info"), "accès après verrouillage");
ko(await run("wallet_open", { vault, password: "mauvais" }), "mauvais mot de passe");
const reopened = ok(await run("wallet_open", { vault, password }), "réouverture");
if (reopened.wallet.address !== created.wallet.address) { console.error("ÉCHEC : adresse différente après réouverture"); process.exit(1); }

// Restaurer la phrase doit redonner exactement la même adresse.
ok(await run("wallet_close"), "fermeture");
const restored = ok(await run("wallet_restore", { net: "stagenet", password, mnemonic: created.mnemonic, restore_height: synced.scanned }, false), "restauration");
if (restored.wallet.address !== created.wallet.address) { console.error("ÉCHEC : la restauration donne une autre adresse"); process.exit(1); }
console.log("OK : tous les contrôles passent");
