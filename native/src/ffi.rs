//! Interface C appelée par Swift.

use std::ffi::{c_char, CStr, CString};

use zeroize::Zeroize;

/// Exécute une commande JSON et renvoie la réponse JSON. La chaîne renvoyée doit être libérée
/// avec `metalxmr_free`. Bloquant.
///
/// # Safety
/// `request` doit être une chaîne C valide, terminée par un octet nul.
#[no_mangle]
pub unsafe extern "C" fn metalxmr_call(request: *const c_char) -> *mut c_char {
  if request.is_null() {
    return std::ptr::null_mut();
  }
  // Une panique ne doit jamais traverser la frontière C.
  let result = std::panic::catch_unwind(|| {
    let request = CStr::from_ptr(request).to_string_lossy();
    crate::app::call(&request)
  })
  .unwrap_or_else(|_| r#"{"ok":false,"error":"internal error"}"#.to_owned());
  CString::new(result).map(CString::into_raw).unwrap_or(std::ptr::null_mut())
}

/// Efface puis libère une réponse (elle peut contenir la phrase secrète).
///
/// # Safety
/// `response` doit provenir de `metalxmr_call` et ne pas avoir déjà été libérée.
#[no_mangle]
pub unsafe extern "C" fn metalxmr_free(response: *mut c_char) {
  if response.is_null() {
    return;
  }
  let mut bytes = CString::from_raw(response).into_bytes();
  bytes.zeroize();
}
