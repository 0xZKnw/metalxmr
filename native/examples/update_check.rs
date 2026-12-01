//! Vérifie que l'API GitHub est joignable via Tor :
//! `cargo run --release -p metalxmr-native --example update_check <dossier>`
use serde_json::{json, Value};

fn call(req: Value) -> Value {
  let t = std::time::Instant::now();
  let res: Value = serde_json::from_str(&metalxmr_native::app::call(&req.to_string())).unwrap();
  let text = res.to_string();
  println!("{} ({:.1} s) → {}", req["cmd"], t.elapsed().as_secs_f64(), &text[.. text.len().min(240)]);
  res
}

fn main() {
  let dir = std::env::args().nth(1).expect("dossier");
  call(json!({ "cmd": "init", "data_dir": dir, "lang": "fr" }));
  assert!(call(json!({ "cmd": "tor_start" }))["ok"].as_bool().unwrap());
  let res = call(json!({ "cmd": "http_get", "url": "https://api.github.com/repos/0xZKnw/metalxmr/releases?per_page=100" }));
  assert!(res["ok"].as_bool().unwrap(), "API GitHub injoignable via Tor");
  assert!(!call(json!({ "cmd": "http_get", "url": "https://evil.example/x" }))["ok"].as_bool().unwrap());
}
