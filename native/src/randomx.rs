//! Liaison directe avec la bibliothèque RandomX (C++), compilée et liée par `randomx-rs`.
//!
//! On passe par l'API C brute pour deux raisons de performance :
//! - le hachage en pipeline (`hash_first` / `hash_next`) précharge l'élément de dataset du hash
//!   suivant pendant que le courant se termine ;
//! - aucun `Vec` alloué par hash.

use metalxmr_core::i18n::t;
use std::{
  ffi::{c_uint, c_ulong, c_void},
  ptr::NonNull,
  sync::Arc,
};

#[repr(C)]
struct RxCache {
  _p: [u8; 0],
}
#[repr(C)]
struct RxDataset {
  _p: [u8; 0],
}
#[repr(C)]
struct RxVm {
  _p: [u8; 0],
}

extern "C" {
  fn randomx_get_flags() -> c_uint;
  fn randomx_alloc_cache(flags: c_uint) -> *mut RxCache;
  fn randomx_init_cache(cache: *mut RxCache, key: *const c_void, key_size: usize);
  fn randomx_release_cache(cache: *mut RxCache);
  fn randomx_alloc_dataset(flags: c_uint) -> *mut RxDataset;
  fn randomx_dataset_item_count() -> c_ulong;
  fn randomx_init_dataset(d: *mut RxDataset, c: *mut RxCache, start: c_ulong, count: c_ulong);
  fn randomx_release_dataset(d: *mut RxDataset);
  fn randomx_create_vm(flags: c_uint, c: *mut RxCache, d: *mut RxDataset) -> *mut RxVm;
  fn randomx_destroy_vm(vm: *mut RxVm);
  fn randomx_calculate_hash(vm: *mut RxVm, input: *const c_void, len: usize, out: *mut c_void);
  fn randomx_calculate_hash_first(vm: *mut RxVm, input: *const c_void, len: usize);
  fn randomx_calculate_hash_next(vm: *mut RxVm, next: *const c_void, len: usize, out: *mut c_void);
  fn randomx_calculate_hash_last(vm: *mut RxVm, out: *mut c_void);
}

const FLAG_FULL_MEM: c_uint = 0b0100;
const FLAG_JIT: c_uint = 0b1000;
const FLAG_HARD_AES: c_uint = 0b0010;

/// Drapeaux optimaux détectés pour ce processeur (JIT ARM64 + AES matériel sur Apple Silicon).
pub fn cpu_flags() -> u32 {
  // Référence un symbole de randomx-rs pour garantir que sa bibliothèque statique est liée.
  let _ = randomx_rs::RandomXFlag::FLAG_DEFAULT;
  unsafe { randomx_get_flags() }
}

pub fn describe_flags() -> String {
  let f = cpu_flags();
  let yes_no = |on: bool| if on { t("oui", "yes") } else { t("non", "no") };
  format!(
    "JIT {} · {} {}",
    yes_no(f & FLAG_JIT != 0),
    t("AES matériel", "hardware AES"),
    yes_no(f & FLAG_HARD_AES != 0)
  )
}

/// Dataset complet (~2 Gio), en lecture seule une fois initialisé : partagé entre les threads.
pub struct Dataset {
  ptr: NonNull<RxDataset>,
  pub seed: Vec<u8>,
}

// Sûr : après `build`, la mémoire n'est plus jamais modifiée et RandomX ne fait que la lire.
unsafe impl Send for Dataset {}
unsafe impl Sync for Dataset {}

impl Drop for Dataset {
  fn drop(&mut self) {
    unsafe { randomx_release_dataset(self.ptr.as_ptr()) }
  }
}

struct SendPtr<T>(*mut T);
unsafe impl<T> Send for SendPtr<T> {}
impl<T> Clone for SendPtr<T> {
  fn clone(&self) -> Self {
    SendPtr(self.0)
  }
}

impl Dataset {
  /// Construit le dataset pour `seed` en répartissant le calcul sur `threads` threads.
  pub fn build(seed: &[u8], threads: usize) -> Result<Arc<Dataset>, String> {
    let flags = cpu_flags();
    unsafe {
      let cache = randomx_alloc_cache(flags);
      if cache.is_null() {
        return Err(t("allocation du cache RandomX impossible", "could not allocate the RandomX cache").into());
      }
      randomx_init_cache(cache, seed.as_ptr().cast(), seed.len());

      let Some(ptr) = NonNull::new(randomx_alloc_dataset(flags | FLAG_FULL_MEM)) else {
        randomx_release_cache(cache);
        return Err(t("mémoire insuffisante pour le dataset RandomX (2 Gio requis)", "not enough memory for the RandomX dataset (2 GiB required)").into());
      };
      let dataset = Dataset { ptr, seed: seed.to_vec() };

      let total = randomx_dataset_item_count() as u64;
      let threads = threads.max(1) as u64;
      let (c, d) = (SendPtr(cache), SendPtr(ptr.as_ptr()));
      std::thread::scope(|s| {
        for t in 0 .. threads {
          let (c, d) = (c.clone(), d.clone());
          let start = total * t / threads;
          let count = total * (t + 1) / threads - start;
          // Des plages disjointes : chaque thread écrit sa propre portion.
          s.spawn(move || {
            let (c, d) = (c, d);
            randomx_init_dataset(d.0, c.0, start as c_ulong, count as c_ulong)
          });
        }
      });
      randomx_release_cache(cache);
      Ok(Arc::new(dataset))
    }
  }
}

/// Machine virtuelle RandomX d'un thread. Garde le dataset en vie tant qu'elle existe.
pub struct Vm {
  ptr: NonNull<RxVm>,
  _dataset: Option<Arc<Dataset>>,
  cache: *mut RxCache,
}

// Sûr : une machine n'est utilisée que par un thread à la fois (elle n'est pas `Sync`), et rien
// en elle n'est lié au thread qui l'a créée.
unsafe impl Send for Vm {}

impl Drop for Vm {
  fn drop(&mut self) {
    unsafe {
      randomx_destroy_vm(self.ptr.as_ptr());
      if !self.cache.is_null() {
        randomx_release_cache(self.cache);
      }
    }
  }
}

impl Vm {
  /// Mode rapide (minage) : s'appuie sur le dataset partagé.
  pub fn fast(dataset: Arc<Dataset>) -> Result<Vm, String> {
    let flags = cpu_flags() | FLAG_FULL_MEM;
    let ptr = unsafe { randomx_create_vm(flags, std::ptr::null_mut(), dataset.ptr.as_ptr()) };
    NonNull::new(ptr)
      .map(|ptr| Vm { ptr, _dataset: Some(dataset), cache: std::ptr::null_mut() })
      .ok_or_else(|| t("création de la machine RandomX impossible", "could not create the RandomX machine").to_string())
  }

  /// Mode léger (256 Mio, lent) : sert à vérifier un hash sans construire le dataset.
  pub fn light(seed: &[u8]) -> Result<Vm, String> {
    let flags = cpu_flags();
    unsafe {
      let cache = randomx_alloc_cache(flags);
      if cache.is_null() {
        return Err(t("allocation du cache RandomX impossible", "could not allocate the RandomX cache").into());
      }
      randomx_init_cache(cache, seed.as_ptr().cast(), seed.len());
      match NonNull::new(randomx_create_vm(flags, cache, std::ptr::null_mut())) {
        Some(ptr) => Ok(Vm { ptr, _dataset: None, cache }),
        None => {
          randomx_release_cache(cache);
          Err(t("création de la machine RandomX impossible", "could not create the RandomX machine").into())
        }
      }
    }
  }

  pub fn hash(&mut self, input: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    unsafe {
      randomx_calculate_hash(self.ptr.as_ptr(), input.as_ptr().cast(), input.len(), out.as_mut_ptr().cast())
    };
    out
  }

  /// Démarre un pipeline : `input` sera le premier hash produit par `next` ou `last`.
  pub fn first(&mut self, input: &[u8]) {
    unsafe { randomx_calculate_hash_first(self.ptr.as_ptr(), input.as_ptr().cast(), input.len()) }
  }

  /// Renvoie le hash de l'entrée précédente et lance celui de `next`.
  pub fn next(&mut self, next: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    unsafe {
      randomx_calculate_hash_next(self.ptr.as_ptr(), next.as_ptr().cast(), next.len(), out.as_mut_ptr().cast())
    };
    out
  }

  /// Termine le pipeline et renvoie le hash de la dernière entrée.
  pub fn last(&mut self) -> [u8; 32] {
    let mut out = [0u8; 32];
    unsafe { randomx_calculate_hash_last(self.ptr.as_ptr(), out.as_mut_ptr().cast()) };
    out
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  // Vecteur de référence de la spécification RandomX (tests/tests.cpp du dépôt officiel).
  const KEY: &[u8] = b"test key 000";
  const INPUT: &[u8] = b"This is a test";
  const EXPECTED: &str = "639183aae1bf4c9a35884cb46b09cad9175f04efd7684e7262a0ac1c2f0b4e3f";

  #[test]
  fn reference_vector_light() {
    let mut vm = Vm::light(KEY).unwrap();
    assert_eq!(hex::encode(vm.hash(INPUT)), EXPECTED);
  }

  /// Le mode rapide en pipeline (celui du mineur) doit donner exactement les mêmes hashes que le
  /// mode léger de référence. Construit le dataset complet : ~2 Gio et quelques secondes.
  #[test]
  fn fast_pipeline_matches_reference() {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let dataset = Dataset::build(KEY, threads).unwrap();
    let mut fast = Vm::fast(dataset).unwrap();
    let mut light = Vm::light(KEY).unwrap();

    assert_eq!(hex::encode(fast.hash(INPUT)), EXPECTED);

    let inputs: Vec<Vec<u8>> = (0u32 .. 5).map(|i| [INPUT, &i.to_le_bytes()].concat()).collect();
    fast.first(&inputs[0]);
    let mut got = vec![];
    for input in &inputs[1 ..] {
      got.push(fast.next(input));
    }
    got.push(fast.last());
    for (input, hash) in inputs.iter().zip(got) {
      assert_eq!(hash, light.hash(input));
    }
  }
}
