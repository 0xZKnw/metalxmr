//! Mesure le hashrate de différentes répartitions de threads :
//! `cargo run --release -p metalxmr-native --example bench [secondes]`
use metalxmr_native::{
  miner::{self, Qos::*},
  randomx,
};

fn main() {
  let (p, e) = miner::cores();
  println!("Cœurs : {p} performants, {e} efficaces — {}", randomx::describe_flags());
  let t = std::time::Instant::now();
  let dataset = randomx::Dataset::build(b"metalxmr bench", p + e).expect("dataset");
  println!("Dataset construit en {:.1} s", t.elapsed().as_secs_f64());
  let secs = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(10.0);
  let cases: Vec<(&str, Vec<(usize, miner::Qos)>)> = vec![
    ("E en fond", vec![(e, Background)]),
    ("E en utility", vec![(e, Utility)]),
    ("P haute", vec![(p, High)]),
    ("P haute + E fond", vec![(p, High), (e, Background)]),
    ("P haute + E utility", vec![(p, High), (e, Utility)]),
    ("tous en haute", vec![(p + e, High)]),
    ("P+2 en haute", vec![(p + 2, High)]),
    ("P+4 en haute", vec![(p + 4, High)]),
  ];
  for (label, groups) in cases {
    let n: usize = groups.iter().map(|g| g.0).sum();
    if n == 0 {
      continue;
    }
    let rate = miner::benchmark(dataset.clone(), &groups, secs);
    println!("{label:<22} {n:>2} threads : {rate:>7.0} H/s");
    std::thread::sleep(std::time::Duration::from_secs(2));
  }
}
