// Les futures du wallet (signature, synchronisation) sont profondément imbriquées.
#![recursion_limit = "512"]

pub mod agent;
pub mod app;
pub mod blocks;
pub mod ffi;
pub mod fetch;
pub mod miner;
pub mod net;
pub mod p2pool;
pub mod pow;
pub mod randomx;
pub mod socks;

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::{c_int, c_void};

extern "C" {
  /// `memset_s` (C11) : le compilateur n'a pas le droit de le supprimer, contrairement à un
  /// `memset` juste avant `free`.
  fn memset_s(dest: *mut c_void, dest_max: usize, value: c_int, count: usize) -> c_int;
}

/// Allocateur qui efface chaque bloc avant de le rendre au système.
///
/// Le mot de passe, la phrase secrète et l'état déchiffré du coffre passent par des tampons
/// intermédiaires (JSON, conversions de chaînes, agrandissements de `Vec`) qu'on ne peut pas tous
/// envelopper dans `Zeroizing`. Ici, aucune copie ne survit à sa libération, où qu'elle soit.
/// `realloc` garde l'implémentation par défaut (nouveau bloc, copie, libération de l'ancien) :
/// l'ancien bloc est donc effacé lui aussi.
struct WipingAllocator;

unsafe impl GlobalAlloc for WipingAllocator {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    System.alloc(layout)
  }

  unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
    System.alloc_zeroed(layout)
  }

  unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
    memset_s(ptr.cast(), layout.size(), 0, layout.size());
    System.dealloc(ptr, layout)
  }
}

#[global_allocator]
static ALLOCATOR: WipingAllocator = WipingAllocator;
