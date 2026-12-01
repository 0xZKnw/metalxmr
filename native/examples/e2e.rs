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
  call(json!({ "cmd": "wallet_close" }));
  assert!(!call(json!({ "cmd": "wallet_info" }))["ok"].as_bool().unwrap());
}
