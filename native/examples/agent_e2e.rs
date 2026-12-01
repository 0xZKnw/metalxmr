//! Essai de bout en bout des agents et du minage en solo, sur stagenet, à travers Tor :
//!
//!   cargo build --release -p mxmr
//!   cargo run --release -p metalxmr-native --example agent_e2e <dossier> [mine <minutes> | funded]
//!
//! Sans argument : tout le parcours d'un agent par la vraie commande `mxmr` (jeton, limites,
//! demande en attente, refus, approbation, idempotence, coupe-circuit), sans fonds.
//! `mine` : minage en solo vers le wallet d'essai, jusqu'à un bloc trouvé ou la fin du délai.
//! `funded` : une fois la récompense débloquée (60 blocs), alimente le wallet d'agent puis fait
//! payer l'agent pour de vrai.
//!
//! Le dossier garde le wallet d'essai d'une exécution à l'autre.
use std::process::Command;

use serde_json::{json, Value};

const PASSWORD: &str = "mot de passe d'essai";
const NODE: &str = "https://stagenet.xmr.kernal.eu:38089";

fn call(req: Value) -> Value {
  let started = std::time::Instant::now();
  let res: Value = serde_json::from_str(&metalxmr_native::app::call(&req.to_string())).unwrap();
  let mut shown = res.clone();
  for secret in ["mnemonic", "token"] {
    if shown["data"][secret].is_string() {
      shown["data"][secret] = json!("<masqué>");
    }
  }
  let text = shown.to_string();
  println!("{} ({:.1} s) → {}", req["cmd"].as_str().unwrap(), started.elapsed().as_secs_f64(), &text[.. text.len().min(400)]);
  res
}

fn ok(res: &Value) -> bool {
  res["ok"].as_bool().unwrap_or(false)
}

/// Lance la vraie commande `mxmr` contre le socket de l'essai. Rend (code de sortie, JSON).
fn mxmr(dir: &str, token: &str, args: &[&str]) -> (i32, Value) {
  let binary = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("mxmr");
  let out = Command::new(&binary)
    .args(args)
    .arg("--json")
    .env("MXMR_SOCKET", format!("{dir}/agent.sock"))
    .env("MXMR_TOKEN", token)
    .output()
    .unwrap_or_else(|e| panic!("{} introuvable ({e}) : cargo build --release -p mxmr", binary.display()));
  let text = String::from_utf8_lossy(&out.stdout);
  let value = serde_json::from_str(text.trim()).unwrap_or(Value::Null);
  let code = out.status.code().unwrap_or(-1);
  println!("  mxmr {} → sortie {code} {}", args.join(" "), &text.trim()[.. text.trim().len().min(300)]);
  (code, value)
}

fn open_wallet(dir: &str) -> Value {
  if std::path::Path::new(dir).join("wallet-stagenet.vault").exists() {
    let opened = call(json!({ "cmd": "wallet_open", "net": "stagenet", "password": PASSWORD }));
    assert!(ok(&opened), "ouverture du wallet d'essai");
    opened["data"].clone()
  } else {
    let created = call(json!({ "cmd": "wallet_create", "net": "stagenet", "password": PASSWORD }));
    assert!(ok(&created), "création du wallet d'essai");
    created["data"].clone()
  }
}

fn sync() -> Value {
  loop {
    let res = call(json!({ "cmd": "sync", "max_blocks": 1000 }));
    assert!(ok(&res), "synchronisation");
    if res["data"]["done"].as_bool().unwrap() {
      return res["data"]["wallet"].clone();
    }
  }
}

fn main() {
  let mut args = std::env::args().skip(1);
  let dir = args.next().expect("dossier de données");
  let mode = args.next().unwrap_or_default();

  call(json!({ "cmd": "init", "data_dir": dir, "lang": "en" }));
  assert!(ok(&call(json!({ "cmd": "tor_start" }))), "Tor n'a pas démarré");
  assert!(ok(&call(json!({ "cmd": "node_connect", "url": NODE }))), "nœud stagenet injoignable");
  let wallet = open_wallet(&dir);
  let address = wallet["address"].as_str().unwrap().to_owned();
  println!("wallet d'essai : {address}");

  match mode.as_str() {
    "mine" => mine(&address, args.next().and_then(|m| m.parse().ok()).unwrap_or(30)),
    "funded" => funded(&dir, &address),
    _ => agent_flow(&dir),
  }
  call(json!({ "cmd": "wallet_close", "stop_agent": true }));
}

fn mine(address: &str, minutes: u64) {
  // Refusé sur mainnet et avec une adresse d'un autre réseau.
  assert!(!ok(&call(json!({ "cmd": "miner_start", "solo": true, "net": "mainnet", "user": address, "profile": "max" }))));
  assert!(!ok(&call(json!({ "cmd": "miner_start", "solo": true, "net": "stagenet", "user": "pas une adresse", "profile": "max" }))));
  let network = call(json!({ "cmd": "network_info" }));
  let difficulty = network["data"]["difficulty"].as_u64().unwrap_or(0);
  assert!(ok(&call(json!({ "cmd": "miner_start", "solo": true, "net": "stagenet", "user": address, "profile": "max" }))));
  let started = std::time::Instant::now();
  let mut found = 0;
  while started.elapsed().as_secs() < minutes * 60 {
    std::thread::sleep(std::time::Duration::from_secs(20));
    let stats = serde_json::from_str::<Value>(&metalxmr_native::app::call(r#"{"cmd":"miner_stats"}"#)).unwrap()["data"].clone();
    let rate = stats["hashrate_60s"].as_f64().unwrap_or(0.0);
    println!(
      "[{:>4} s] {} · {:.0} H/s · difficulté {} · blocs {} · refusés {} · attendu ~{:.0} min/bloc {}",
      started.elapsed().as_secs(), stats["status"].as_str().unwrap_or(""), rate, stats["difficulty"], stats["accepted"], stats["rejected"],
      if rate > 0.0 { difficulty as f64 / rate / 60.0 } else { 0.0 }, stats["message"].as_str().unwrap_or(""),
    );
    assert_eq!(stats["solo"], true);
    found = stats["accepted"].as_u64().unwrap_or(0);
    if found > 0 {
      println!("BLOC TROUVÉ après {} s", started.elapsed().as_secs());
      break;
    }
  }
  assert!(ok(&call(json!({ "cmd": "miner_stop" }))));
  if found > 0 {
    let synced = sync();
    println!("solde après le bloc : {} (disponible {})", synced["balance"], synced["unlocked"]);
    assert_ne!(synced["balance"], "0", "la récompense du bloc n'apparaît pas dans le wallet");
  }
}

/// Configure l'agent s'il ne l'est pas, ouvre une session et rend un jeton neuf.
fn start_agent(name: &str) -> String {
  let info = call(json!({ "cmd": "agent_info" }));
  if info["data"]["configured"] != true {
    assert_eq!(call(json!({ "cmd": "agent_setup", "password": "mauvais mot de passe" }))["code"], "bad_password");
    assert!(ok(&call(json!({ "cmd": "agent_setup", "password": PASSWORD }))), "création du wallet d'agent");
    assert!(!ok(&call(json!({ "cmd": "agent_setup", "password": PASSWORD }))), "le wallet d'agent existe déjà");
  }
  call(json!({ "cmd": "agent_token_revoke", "name": name }));
  let created = call(json!({ "cmd": "agent_token_create", "password": PASSWORD, "name": name }));
  assert!(ok(&created), "création du jeton");
  assert_eq!(call(json!({ "cmd": "agent_start", "password": "mauvais mot de passe" }))["code"], "bad_password");
  assert!(ok(&call(json!({ "cmd": "agent_start", "password": PASSWORD, "hours": 1 }))), "ouverture de la session");
  created["data"]["token"].as_str().unwrap().to_owned()
}

fn agent_flow(dir: &str) {
  let token = start_agent("essai");
  let stranger = metalxmr_core::Keys::generate().address(metalxmr_core::Net::Stagenet, 0).to_string();
  assert!(ok(&call(json!({ "cmd": "agent_policy", "password": PASSWORD, "max_per_payment": "0.05", "max_per_day": "0.2", "approve_new_recipients": true }))));

  // Le socket est privé, et le jeton ne traîne dans aucun fichier du dossier.
  use std::os::unix::fs::PermissionsExt;
  let mode = std::fs::metadata(format!("{dir}/agent.sock")).unwrap().permissions().mode();
  assert_eq!(mode & 0o777, 0o600, "permissions du socket");
  for entry in std::fs::read_dir(dir).unwrap().flatten().filter(|e| e.path().is_file()) {
    let bytes = std::fs::read(entry.path()).unwrap_or_default();
    assert!(!bytes.windows(token.len()).any(|w| w == token.as_bytes()), "jeton en clair dans {:?}", entry.path());
  }

  // Lecture.
  assert_eq!(mxmr(dir, &token, &["status"]).0, 0);
  let (code, limits) = mxmr(dir, &token, &["limits"]);
  assert_eq!((code, limits["max_per_payment"].as_str()), (0, Some("0.05")));
  assert_eq!(mxmr(dir, &token, &["balance"]).0, 0);
  let (code, received) = mxmr(dir, &token, &["receive", "--label", "facture 42"]);
  assert!(code == 0 && received["address"].as_str().is_some_and(|a| a.len() > 90));

  // Sans jeton valide : rien.
  assert_eq!(mxmr(dir, "mxmr_faux", &["balance"]).0, 7);
  assert_eq!(mxmr(dir, "mxmr_faux", &["pay", &stranger, "0.01", "--reason", "essai"]).0, 7);

  // Requêtes mal formées.
  assert_eq!(mxmr(dir, &token, &["pay", "pas une adresse", "0.01", "--reason", "essai"]).0, 2);
  assert_eq!(mxmr(dir, &token, &["pay", &stranger, "0", "--reason", "essai"]).0, 2);
  assert_eq!(mxmr(dir, &token, &["pay", &stranger, "all", "--reason", "essai"]).0, 2);
  assert_eq!(mxmr(dir, &token, &["pay", &stranger, "0.01"]).0, 2, "motif obligatoire");
  assert_eq!(mxmr(dir, &token, &["pay", &stranger, "0.01", "--reason", "essai", "--token", "x"]).0, 2, "jeton en argument refusé");

  // Destinataire inconnu : en attente d'approbation, et relancer ne crée pas de seconde demande.
  let (code, pending) = mxmr(dir, &token, &["pay", &stranger, "0.01", "--reason", "essai : destinataire inconnu"]);
  assert_eq!((code, pending["status"].as_str(), pending["why"].as_str()), (3, Some("pending"), Some("new_recipient")));
  let id = pending["id"].as_str().unwrap().to_owned();
  let (code, again) = mxmr(dir, &token, &["pay", &stranger, "0.01", "--reason", "essai : destinataire inconnu"]);
  assert_eq!((code, again["id"].as_str(), again["duplicate"].as_bool()), (3, Some(id.as_str()), Some(true)));
  assert_eq!(mxmr(dir, &token, &["request", &id]).0, 3);
  assert_eq!(mxmr(dir, &token, &["request", "inconnue"]).0, 10);
  let info = call(json!({ "cmd": "agent_info" }));
  assert_eq!(info["data"]["pending"].as_array().unwrap().len(), 1);

  // Refus : définitif pour l'agent.
  assert!(ok(&call(json!({ "cmd": "agent_deny", "id": id }))));
  assert_eq!(mxmr(dir, &token, &["request", &id]).0, 4);

  // Une clé d'idempotence ne sert qu'à un paiement.
  let (code, keyed) = mxmr(dir, &token, &["pay", &stranger, "0.02", "--reason", "essai avec clé", "--key", "job-1"]);
  assert_eq!(code, 3);
  assert_eq!(mxmr(dir, &token, &["pay", &stranger, "0.03", "--reason", "essai avec clé", "--key", "job-1"]).0, 2);
  let keyed_id = keyed["id"].as_str().unwrap().to_owned();

  // Approbation : mot de passe exigé ; sans fonds, l'envoi échoue proprement et rien n'est compté.
  assert_eq!(call(json!({ "cmd": "agent_approve", "id": keyed_id, "password": "mauvais mot de passe" }))["code"], "bad_password");
  let approved = call(json!({ "cmd": "agent_approve", "id": keyed_id, "password": PASSWORD, "trust": true }));
  assert!(!ok(&approved), "sans fonds, l'approbation ne peut pas payer");
  let (code, failed) = mxmr(dir, &token, &["request", &keyed_id]);
  assert_eq!((code, failed["status"].as_str()), (1, Some("failed")));
  assert_eq!(mxmr(dir, &token, &["limits"]).1["spent_today"], "0");

  // Destinataire de confiance et dans les limites : l'agent paie seul (ici, il bute sur le solde).
  assert!(ok(&call(json!({ "cmd": "agent_trust", "password": PASSWORD, "address": stranger }))));
  assert_eq!(mxmr(dir, &token, &["pay", &stranger, "0.01", "--reason", "essai : destinataire de confiance", "--key", "job-2"]).0, 5);
  // Au-delà du plafond par paiement, même vers lui : approbation.
  let (code, over) = mxmr(dir, &token, &["pay", &stranger, "0.06", "--reason", "essai : au-dessus du plafond"]);
  assert_eq!((code, over["why"].as_str()), (3, Some("over_payment_limit")));

  // L'agent ne peut ni changer la politique ni atteindre les commandes de l'app par le socket.
  for cmd in ["agent_policy", "agent_approve", "mnemonic", "wallet_info", "send_commit"] {
    let reply = raw(dir, json!({ "cmd": cmd, "token": token, "password": PASSWORD, "id": over["id"], "max_per_payment": "100", "max_per_day": "100" }));
    assert_eq!((&reply["ok"], &reply["code"]), (&json!(false), &json!("invalid")), "{cmd} joignable par le socket");
  }
  assert_eq!(mxmr(dir, &token, &["limits"]).1["max_per_payment"], "0.05");

  // Coupe-circuit, puis reprise.
  assert!(ok(&call(json!({ "cmd": "agent_pause", "paused": true }))));
  assert_eq!(mxmr(dir, &token, &["balance"]).0, 6);
  assert!(ok(&call(json!({ "cmd": "agent_pause", "paused": false }))));
  assert_eq!(mxmr(dir, &token, &["balance"]).0, 0);

  // Jeton révoqué : plus rien.
  assert!(ok(&call(json!({ "cmd": "agent_token_revoke", "name": "essai" }))));
  assert_eq!(mxmr(dir, &token, &["balance"]).0, 7);

  // Verrouiller le wallet ferme la session : le socket disparaît.
  assert!(ok(&call(json!({ "cmd": "wallet_close" }))));
  assert_eq!(mxmr(dir, &token, &["status"]).0, 6);
  assert!(!std::path::Path::new(&format!("{dir}/agent.sock")).exists());
  assert_eq!(call(json!({ "cmd": "agent_info" }))["data"]["active"], false);
  assert!(ok(&call(json!({ "cmd": "wallet_open", "net": "stagenet", "password": PASSWORD }))));
  println!("OK : parcours de l'agent");
}

/// Requête brute sur le socket, comme le ferait un programme qui contourne `mxmr`.
fn raw(dir: &str, request: Value) -> Value {
  use std::io::{Read, Write};
  let mut stream = std::os::unix::net::UnixStream::connect(format!("{dir}/agent.sock")).unwrap();
  stream.write_all(format!("{request}\n").as_bytes()).unwrap();
  let mut text = String::new();
  stream.read_to_string(&mut text).unwrap();
  serde_json::from_str(text.trim()).unwrap()
}

fn funded(dir: &str, address: &str) {
  let wallet = sync();
  println!("wallet principal : {} (disponible {})", wallet["balance"], wallet["unlocked"]);
  let token = start_agent("essai");
  let agent_address = call(json!({ "cmd": "agent_info" }))["data"]["address"].as_str().unwrap().to_owned();
  assert!(ok(&call(json!({ "cmd": "agent_policy", "password": PASSWORD, "max_per_payment": "0.05", "max_per_day": "0.2", "approve_new_recipients": true }))));

  let agent_balance = || mxmr(dir, &token, &["balance"]).1;
  if agent_balance()["unlocked"] == "0" {
    if agent_balance()["balance"] == "0" {
      // Alimentation en quatre sorties : l'agent peut enchaîner les paiements sans attendre sa monnaie.
      let part = json!({ "dest": agent_address, "amount": "0.1" });
      let prepared = call(json!({ "cmd": "send_prepare", "dests": [part, part, part, part] }));
      assert!(ok(&prepared), "le wallet principal n'a pas encore de fonds disponibles (récompense verrouillée 60 blocs)");
      assert!(ok(&call(json!({ "cmd": "send_commit", "password": PASSWORD }))), "alimentation du wallet d'agent");
    }
    println!("alimentation envoyée : relancer `funded` dans une vingtaine de minutes (10 confirmations)");
    return;
  }

  // Payer le wallet principal : d'abord inconnu, donc approbation, puis de confiance, donc seul.
  let (code, first) = mxmr(dir, &token, &["pay", address, "0.01", "--reason", "essai réel : première fois", "--key", "reel-1"]);
  if code == 3 {
    let approved = call(json!({ "cmd": "agent_approve", "id": first["id"], "password": PASSWORD, "trust": true }));
    assert!(ok(&approved), "paiement approuvé");
  }
  let (code, sent) = mxmr(dir, &token, &["request", first["id"].as_str().unwrap()]);
  assert_eq!((code, sent["status"].as_str()), (0, Some("sent")));
  assert!(sent["tx"].as_str().is_some_and(|tx| tx.len() == 64) && sent["tx_key"].as_str().is_some_and(|k| !k.is_empty()));

  let (code, auto) = mxmr(dir, &token, &["pay", address, "0.02", "--reason", "essai réel : seul, dans les limites", "--key", "reel-2"]);
  assert_eq!((code, auto["status"].as_str(), auto["by"].as_str()), (0, Some("sent"), Some("auto")));
  // Relancer la même commande ne paie pas une seconde fois.
  let (code, again) = mxmr(dir, &token, &["pay", address, "0.02", "--reason", "essai réel : seul, dans les limites", "--key", "reel-2"]);
  assert_eq!((code, again["tx"].as_str(), again["duplicate"].as_bool()), (0, auto["tx"].as_str(), Some(true)));
  assert_eq!(mxmr(dir, &token, &["proof", auto["tx"].as_str().unwrap()]).0, 0);
  let limits = mxmr(dir, &token, &["limits"]).1;
  assert_ne!(limits["spent_today"], "0");
  println!("dépensé aujourd'hui : {} ; reste : {}", limits["spent_today"], limits["remaining_today"]);

  // Le reste revient au wallet principal.
  let swept = call(json!({ "cmd": "agent_sweep", "password": PASSWORD }));
  println!("retour des fonds : {}", if ok(&swept) { "envoyé" } else { "rien de disponible pour l'instant" });
  println!("OK : paiements réels de l'agent");
}
