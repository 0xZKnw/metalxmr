//! Wallet MetalXMR pour le navigateur. Une commande JSON en entrée, une réponse JSON en sortie.
//!
//! Les clés ne vivent que dans la mémoire de la page de l'extension, le temps qu'elle est
//! ouverte. Le stockage ne reçoit que le coffre chiffré (Argon2id + XChaCha20-Poly1305).

use metalxmr_core::i18n::{self, t};
use std::cell::RefCell;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use send_wrapper::SendWrapper;
use serde_json::{json, Value};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

use monero_wallet::interface::prelude::*;
use metalxmr_core::{format_xmr, parse_xmr, HttpTransport, MoneroDaemon, Net, PreparedSend, Wallet};

#[wasm_bindgen]
extern "C" {
  // `fetch` global : présent dans une page comme dans un service worker.
  #[wasm_bindgen(js_name = fetch)]
  fn js_fetch(input: &web_sys::Request) -> js_sys::Promise;
}

/// Plafond dur d'une réponse du nœud, même quand l'appelant n'en fixe pas (comme l'app native).
const MAX_RESPONSE: usize = 256 << 20;

/// Transport HTTP vers le nœud, via `fetch`.
#[derive(Clone)]
struct FetchTransport {
  base: String,
}

fn js_err(e: JsValue) -> InterfaceError {
  InterfaceError::InterfaceError(
    e.as_string()
      .or_else(|| js_sys::Reflect::get(&e, &"message".into()).ok().and_then(|m| m.as_string()))
      .unwrap_or_else(|| t("erreur réseau", "network error").to_owned()),
  )
}

impl FetchTransport {
  async fn post_inner(&self, route: &str, body: Vec<u8>, limit: Option<usize>) -> Result<Vec<u8>, InterfaceError> {
    let init = web_sys::RequestInit::new();
    init.set_method("POST");
    init.set_body(&js_sys::Uint8Array::from(body.as_slice()).into());
    // Rien qui identifie l'utilisateur : ni cookies, ni référent, ni cache, ni redirection suivie.
    init.set_credentials(web_sys::RequestCredentials::Omit);
    init.set_cache(web_sys::RequestCache::NoStore);
    init.set_referrer_policy(web_sys::ReferrerPolicy::NoReferrer);
    init.set_redirect(web_sys::RequestRedirect::Error);
    init.set_signal(Some(&web_sys::AbortSignal::timeout_with_u32(120_000)));
    let headers = web_sys::Headers::new().map_err(js_err)?;
    headers.set("content-type", "application/json").map_err(js_err)?;
    init.set_headers(&headers);

    let url = format!("{}/{}", self.base, route.trim_start_matches('/'));
    let request = web_sys::Request::new_with_str_and_init(&url, &init).map_err(js_err)?;
    let response: web_sys::Response = JsFuture::from(js_fetch(&request)).await.map_err(js_err)?.unchecked_into();
    if !response.ok() {
      return Err(InterfaceError::InterfaceError(format!("{} {}", t("le nœud a répondu", "the node replied"), response.status())));
    }
    // Lu morceau par morceau : la limite s'applique pendant le téléchargement, pas après. Sans
    // cela, un nœud hostile ferait charger des gigaoctets à la page avant tout contrôle.
    let limit = limit.unwrap_or(MAX_RESPONSE).min(MAX_RESPONSE);
    let Some(body) = response.body() else { return Ok(vec![]) };
    let reader: web_sys::ReadableStreamDefaultReader = body.get_reader().unchecked_into();
    let mut bytes = Vec::new();
    loop {
      let chunk = JsFuture::from(reader.read()).await.map_err(js_err)?;
      if js_sys::Reflect::get(&chunk, &"done".into()).map_err(js_err)?.is_truthy() {
        return Ok(bytes);
      }
      let data = js_sys::Uint8Array::new(&js_sys::Reflect::get(&chunk, &"value".into()).map_err(js_err)?);
      if bytes.len().saturating_add(data.length() as usize) > limit {
        let _ = reader.cancel();
        return Err(InterfaceError::InvalidInterface(t("réponse du nœud trop grande", "node response too large").to_owned()));
      }
      let at = bytes.len();
      bytes.resize(at + data.length() as usize, 0);
      data.copy_to(&mut bytes[at ..]);
    }
  }
}

impl HttpTransport for FetchTransport {
  fn post(
    &self,
    route: &str,
    body: Vec<u8>,
    response_size_limit: Option<usize>,
  ) -> impl Send + core::future::Future<Output = Result<Vec<u8>, InterfaceError>> {
    // WebAssembly est mono-thread : les futures JS ne quittent jamais ce thread.
    SendWrapper::new(self.post_inner(route, body, response_size_limit))
  }
}

type Daemon = MoneroDaemon<FetchTransport>;

#[derive(Default)]
struct State {
  daemon: Option<Daemon>,
  wallet: Option<Wallet>,
  prepared: Option<PreparedSend>,
}

thread_local! {
  static STATE: RefCell<State> = RefCell::new(State::default());
}

type R = Result<Value, String>;

fn s<'a>(req: &'a Value, key: &str) -> Result<&'a str, String> {
  req.get(key).and_then(Value::as_str).ok_or_else(|| format!("{} {key}", t("paramètre manquant :", "missing parameter:")))
}

fn parse_net(req: &Value) -> Result<Net, String> {
  match s(req, "net")? {
    "mainnet" => Ok(Net::Mainnet),
    "stagenet" => Ok(Net::Stagenet),
    _ => Err(t("réseau inconnu", "unknown network").into()),
  }
}

/// Valide l'URL du nœud : HTTPS obligatoire, sauf .onion (chiffré par Tor) et machine locale.
fn check_node_url(url: &str) -> Result<String, String> {
  let url = url.trim().trim_end_matches('/');
  let (scheme, rest) = url.split_once("://").ok_or(t("URL de nœud invalide", "invalid node URL"))?;
  let host = rest.split(['/', ':']).next().unwrap_or("");
  let valid = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
  if !valid || rest.contains(['/', '?', '#', '@']) {
    return Err(t("URL de nœud invalide", "invalid node URL").into());
  }
  let local = host == "127.0.0.1" || host == "localhost";
  match scheme {
    "https" => Ok(url.to_owned()),
    "http" if local || host.ends_with(".onion") => Ok(url.to_owned()),
    "http" => Err(t("connexion en clair refusée : utilisez https ou une adresse .onion", "cleartext connection refused: use https or a .onion address").into()),
    _ => Err(t("URL de nœud invalide", "invalid node URL").into()),
  }
}

fn info(w: &Wallet) -> Value {
  let b = w.balance();
  json!({
    "net": if w.net() == Net::Mainnet { "mainnet" } else { "stagenet" },
    "address": w.primary_address(),
    "balance": format_xmr(b.total),
    "unlocked": format_xmr(b.unlocked),
    "pending_out": format_xmr(b.pending_out),
    "scanned_height": w.scanned_height(),
  })
}

fn vault(w: &Wallet) -> Result<String, String> {
  w.seal().map(|blob| B64.encode(blob)).map_err(|e| e.to_string())
}

fn daemon() -> Result<Daemon, String> {
  STATE.with(|st| st.borrow().daemon.clone()).ok_or_else(|| t("aucun nœud connecté", "no node connected").to_string())
}

/// Sort le wallet de l'état le temps d'une opération asynchrone (jamais d'emprunt tenu à travers
/// un `await`). L'appelant le remet avec `put_wallet`.
fn take_wallet() -> Result<Wallet, String> {
  STATE.with(|st| st.borrow_mut().wallet.take()).ok_or_else(|| t("portefeuille verrouillé", "wallet locked").to_string())
}

fn put_wallet(w: Wallet) {
  STATE.with(|st| st.borrow_mut().wallet = Some(w));
}

fn with_wallet<T>(f: impl FnOnce(&mut Wallet) -> Result<T, String>) -> Result<T, String> {
  STATE.with(|st| f(st.borrow_mut().wallet.as_mut().ok_or(t("portefeuille verrouillé", "wallet locked"))?))
}

async fn handle(cmd: &str, req: &Value) -> R {
  match cmd {
    "set_lang" => {
      i18n::set_lang(s(req, "lang")?);
      Ok(json!({}))
    }

    "node_connect" => {
      let url = check_node_url(s(req, "url")?)?;
      let d = MoneroDaemon::new(FetchTransport { base: url.clone() }).await.map_err(|e| e.to_string())?;
      let height = d.latest_block_number().await.map_err(|e| e.to_string())? + 1;
      STATE.with(|st| st.borrow_mut().daemon = Some(d));
      Ok(json!({ "url": url, "height": height }))
    }

    "wallet_create" | "wallet_restore" => {
      let net = parse_net(req)?;
      let password = s(req, "password")?;
      // Avant tout appel réseau (le cœur revérifie de toute façon).
      metalxmr_core::vault::check_new_password(password).map_err(|e| e.to_string())?;
      let wallet = if cmd == "wallet_create" {
        let height = daemon()?.latest_block_number().await.map_err(|e| e.to_string())? as u64;
        // L'heure sert à refuser une hauteur dans le futur (nœud menteur), voir `Wallet::create`.
        Wallet::create(net, password, height, (js_sys::Date::now() / 1000.0) as u64)
      } else {
        let height = req.get("restore_height").and_then(Value::as_u64).unwrap_or(0);
        Wallet::restore(net, s(req, "mnemonic")?, password, height)
      }
      .map_err(|e| e.to_string())?;
      let mut out = json!({ "wallet": info(&wallet), "vault": vault(&wallet)? });
      if cmd == "wallet_create" {
        out["mnemonic"] = json!(wallet.mnemonic().map_err(|e| e.to_string())?.as_str());
      }
      put_wallet(wallet);
      Ok(out)
    }

    "wallet_open" => {
      let blob = B64.decode(s(req, "vault")?).map_err(|_| t("coffre illisible", "unreadable vault").to_string())?;
      let wallet = Wallet::open(s(req, "password")?, &blob).map_err(|e| e.to_string())?;
      let out = json!({ "wallet": info(&wallet) });
      put_wallet(wallet);
      Ok(out)
    }

    "wallet_close" => {
      STATE.with(|st| {
        let mut st = st.borrow_mut();
        st.prepared = None;
        st.wallet = None;
      });
      Ok(json!({}))
    }

    "wallet_info" => with_wallet(|w| Ok(json!({ "wallet": info(w) }))),

    "sync" => {
      let d = daemon()?;
      let max = req.get("max_blocks").and_then(Value::as_u64).unwrap_or(100).clamp(1, 1000);
      let mut w = take_wallet()?;
      let before = w.scanned_height();
      let res = w.sync(&d, max).await.map_err(|e| e.to_string());
      let out = res.and_then(|p| {
        let mut out = json!(p);
        out["wallet"] = info(&w);
        if w.scanned_height() != before {
          out["vault"] = json!(vault(&w)?);
        }
        Ok(out)
      });
      put_wallet(w);
      out
    }

    "history" => with_wallet(|w| {
      Ok(json!(w
        .history()
        .into_iter()
        .map(|e| json!({
          "tx": e.tx, "amount": format_xmr(e.amount), "incoming": e.incoming,
          "fee": e.fee.map(format_xmr), "dest": e.dest, "height": e.height, "time": e.time,
          "confirmations": e.confirmations,
        }))
        .collect::<Vec<_>>()))
    }),

    "addresses" => with_wallet(|w| {
      Ok(json!((0 ..= w.subaddress_count())
        .map(|i| json!({ "index": i, "address": w.address(i) }))
        .collect::<Vec<_>>()))
    }),

    "new_subaddress" => with_wallet(|w| {
      let (index, address) = w.new_subaddress();
      Ok(json!({ "index": index, "address": address, "vault": vault(w)? }))
    }),

    "mnemonic" => {
      // Afficher la phrase secrète exige de retaper le mot de passe.
      // Vérifié contre la clé du coffre ouvert, en mémoire : un coffre fourni par l'appelant ne
      // permet pas de contourner le contrôle.
      let password = s(req, "password")?;
      with_wallet(|w| match w.check_password(password) {
        Ok(true) => Ok(json!({ "mnemonic": w.mnemonic().map_err(|e| e.to_string())?.as_str() })),
        Ok(false) => Err(metalxmr_core::Error::BadPassword.to_string()),
        Err(e) => Err(e.to_string()),
      })
    }

    "rescan" => {
      // Repart de la hauteur de restauration (ou de `from`) : mot de passe exigé.
      let password = s(req, "password")?;
      let from = req.get("from").and_then(Value::as_u64);
      STATE.with(|st| st.borrow_mut().prepared = None);
      with_wallet(|w| match w.check_password(password) {
        Ok(true) => {
          w.rescan(from);
          Ok(json!({ "wallet": info(w), "vault": vault(w)? }))
        }
        Ok(false) => Err(metalxmr_core::Error::BadPassword.to_string()),
        Err(e) => Err(e.to_string()),
      })
    }

    "send_prepare" => {
      let d = daemon()?;
      let amount = match s(req, "amount")? {
        "all" => None,
        a => Some(parse_xmr(a).map_err(|e| e.to_string())?),
      };
      let priority = match req.get("priority").and_then(Value::as_str).unwrap_or("normal") {
        "low" => FeePriority::Unimportant,
        "normal" => FeePriority::Normal,
        "high" => FeePriority::Elevated,
        "urgent" => FeePriority::Priority,
        _ => return Err(t("priorité inconnue", "unknown priority").into()),
      };
      let w = take_wallet()?;
      let res = w.prepare_send(&d, &[(s(req, "dest")?.to_owned(), amount)], priority).await.map_err(|e| e.to_string());
      put_wallet(w);
      let p = res?;
      let out = json!({
        "dest": p.dest(), "amount": format_xmr(p.amount), "fee": format_xmr(p.fee),
        "total": format_xmr(p.amount.saturating_add(p.fee)),
      });
      STATE.with(|st| st.borrow_mut().prepared = Some(p));
      Ok(out)
    }

    "send_commit" => {
      let d = daemon()?;
      // Signer exige de retaper le mot de passe, vérifié avant de consommer la préparation.
      let password = s(req, "password")?;
      with_wallet(|w| match w.check_password(password) {
        Ok(true) => Ok(()),
        Ok(false) => Err(metalxmr_core::Error::BadPassword.to_string()),
        Err(e) => Err(e.to_string()),
      })?;
      let p = STATE.with(|st| st.borrow_mut().prepared.take()).ok_or(t("aucune transaction préparée", "no prepared transaction"))?;
      let mut w = take_wallet()?;
      let res = w.commit_send(&d, p).await.map_err(|e| e.to_string());
      let out = res.and_then(|tx| Ok(json!({ "tx": tx, "wallet": info(&w), "vault": vault(&w)? })));
      put_wallet(w);
      out
    }

    "send_cancel" => {
      STATE.with(|st| st.borrow_mut().prepared = None);
      Ok(json!({}))
    }

    _ => Err(format!("{} {cmd}", t("commande inconnue :", "unknown command:"))),
  }
}

/// Point d'entrée unique de l'extension.
#[wasm_bindgen]
pub async fn call(request: String) -> String {
  let response = match serde_json::from_str::<Value>(&request) {
    Err(_) => Err(t("requête illisible", "unreadable request").to_string()),
    Ok(req) => match req.get("cmd").and_then(Value::as_str) {
      None => Err(t("commande manquante", "missing command").to_string()),
      Some(cmd) => handle(cmd, &req).await,
    },
  };
  match response {
    Ok(data) => json!({ "ok": true, "data": data }),
    Err(error) => json!({ "ok": false, "error": error }),
  }
  .to_string()
}
