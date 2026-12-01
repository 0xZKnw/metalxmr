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
const vault = synced.vault ?? created.vault;
ok(await run("new_subaddress"), "sous-adresse");
ok(await run("history"), "historique");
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
