//! Vérifie la bascule de profil à chaud (mêmes threads, même dataset) et mesure chaque étape :
//! `cargo run --release -p metalxmr-native --example hot_switch [secondes]`
use metalxmr_native::{
  miner::{self, Profile::*},
  randomx,
};

fn main() {
  let secs: f64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(8.0);
  let (p, e) = miner::cores();
  let dataset = randomx::Dataset::build(b"metalxmr hot switch", p + e).expect("dataset");
  let steps = [(Eco, secs), (Max, secs), (Eco, secs), (Balanced, secs), (Eco, secs)];
  let rates = miner::benchmark_profiles(dataset, &steps);
  for ((profile, _), rate) in steps.iter().zip(rates) {
    println!("{profile:<9?} {rate:>6.0} H/s");
  }
}
