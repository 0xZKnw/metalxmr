//! Essai de bout en bout sur stagenet, à travers Tor :
//! `cargo run --release -p metalxmr-native --example e2e <dossier> [url du nœud]`
use serde_json::{json, Value};

fn call(req: Value) -> Value {
  let t = std::time::Instant::now();
  let res: Value = serde_json::from_str(&metalxmr_native::app::call(&req.to_string())).unwrap();
  let mut shown = res.clone();
  if shown["data"]["mnemonic"].is_string() {
    shown["data"]["mnemonic"] = json!("<masquée>");
  }
  println!("{} ({:.1} s) → {shown}", req["cmd"].as_str().unwrap(), t.elapsed().as_secs_f64());
  res
}

fn main() {
  let dir = std::env::args().nth(1).expect("dossier de données");
  let node = std::env::args().nth(2).unwrap_or("https://stagenet.xmr.kernal.eu:38089".into());
  let password = "mot de passe d'essai";

  call(json!({ "cmd": "init", "data_dir": dir }));
  assert!(call(json!({ "cmd": "tor_start" }))["ok"].as_bool().unwrap(), "Tor n'a pas démarré");
  // Une connexion en clair hors .onion doit être refusée.
  assert!(!call(json!({ "cmd": "node_connect", "url": "http://stagenet.xmr.kernal.eu:38081" }))["ok"].as_bool().unwrap());
  assert!(call(json!({ "cmd": "node_connect", "url": node }))["ok"].as_bool().unwrap(), "nœud injoignable");

  if call(json!({ "cmd": "wallet_exists", "net": "stagenet" }))["data"]["exists"].as_bool().unwrap() {
    assert!(!call(json!({ "cmd": "wallet_open", "net": "stagenet", "password": "mauvais mot de passe" }))["ok"].as_bool().unwrap());
    assert!(call(json!({ "cmd": "wallet_open", "net": "stagenet", "password": password }))["ok"].as_bool().unwrap());
  } else {
    assert!(call(json!({ "cmd": "wallet_create", "net": "stagenet", "password": password }))["ok"].as_bool().unwrap());
  }

  for _ in 0 .. 200 {
    let res = call(json!({ "cmd": "sync", "max_blocks": 200 }));
    assert!(res["ok"].as_bool().unwrap(), "sync en échec");
    if res["data"]["done"].as_bool().unwrap() {
      break;
    }
  }
  // La phrase secrète exige le bon mot de passe, vérifié contre le coffre ouvert.
  assert!(!call(json!({ "cmd": "mnemonic", "password": "mauvais mot de passe" }))["ok"].as_bool().unwrap());
  assert!(call(json!({ "cmd": "mnemonic", "password": password }))["ok"].as_bool().unwrap());
  call(json!({ "cmd": "new_subaddress" }));
  call(json!({ "cmd": "history" }));
  // Signer exige le mot de passe, même wallet ouvert.
  assert_eq!(call(json!({ "cmd": "send_commit", "password": "mauvais mot de passe" }))["code"], "bad_password");
  call(json!({ "cmd": "wallet_close" }));
  assert_eq!(call(json!({ "cmd": "wallet_info" }))["code"], "locked");

  // Verrouiller pendant une synchronisation doit être immédiat : la fermeture interrompt l'appel
  // au nœud au lieu d'en attendre la fin (plusieurs secondes à minutes à travers Tor).
  let tip = call(json!({ "cmd": "node_status" }))["data"]["height"].as_u64().unwrap();
  let scratch = std::path::Path::new(&dir).join("lock-test");
  let _ = std::fs::remove_dir_all(&scratch);
  call(json!({ "cmd": "init", "data_dir": scratch }));
  let mnemonic = metalxmr_core::Keys::generate().mnemonic().unwrap();
  let restored = call(json!({
    "cmd": "wallet_restore", "net": "stagenet", "mnemonic": mnemonic.as_str(), "password": password,
    "restore_height": tip.saturating_sub(20_000),
  }));
  assert!(restored["ok"].as_bool().unwrap(), "restauration du wallet d'essai");
  let syncing = std::thread::spawn(|| call(json!({ "cmd": "sync", "max_blocks": 1000 })));
  std::thread::sleep(std::time::Duration::from_millis(1500));
  let t = std::time::Instant::now();
  call(json!({ "cmd": "wallet_close" }));
  let latency = t.elapsed();
  let interrupted = syncing.join().unwrap();
  println!("verrouillage pendant la synchronisation : {:.0} ms", latency.as_secs_f64() * 1000.0);
  assert!(latency < std::time::Duration::from_secs(1), "le verrouillage a attendu la synchronisation");
  // Soit la synchronisation a été interrompue, soit elle venait de finir.
  assert!(interrupted["code"] == "locked" || interrupted["ok"] == true);
  let _ = std::fs::remove_dir_all(&scratch);
}
