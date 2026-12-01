//! Réseau : tout le trafic sortant passe par Tor (client Arti embarqué, aucun démon externe).
//! Exceptions : un service sur la machine elle-même (127.0.0.1), et, si l'utilisateur l'active,
//! le téléchargement des blocs (HTTPS direct, voir `connect_direct`).

use metalxmr_core::i18n::t;
use std::{
  path::Path,
  pin::Pin,
  sync::{Arc, OnceLock},
  time::Duration,
};

use arti_client::{config::TorClientConfigBuilder, TorClient};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{body::Bytes, client::conn::http1::SendRequest, Request};
use hyper_util::rt::TokioIo;
use tokio::{
  io::{AsyncRead, AsyncWrite},
  net::TcpStream,
  sync::Mutex,
};
use tokio_rustls::{
  rustls::{pki_types::ServerName, ClientConfig, RootCertStore},
  TlsConnector,
};
use tor_rtcompat::PreferredRuntime;

use metalxmr_core::{HttpTransport, InterfaceError};

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub type Stream = Pin<Box<dyn Io>>;

pub type Tor = Arc<TorClient<PreferredRuntime>>;

/// Démarre Tor et attend la fin de l'amorçage (consensus + circuits).
pub async fn start_tor(data_dir: &Path) -> Result<Tor, String> {
  let config = TorClientConfigBuilder::from_directories(data_dir.join("tor/state"), data_dir.join("tor/cache"))
    .build()
    .map_err(|e| format!("{} {e}", t("configuration de Tor :", "Tor configuration:")))?;
  TorClient::create_bootstrapped(config).await.map_err(|e| format!("{} {e}", t("démarrage de Tor :", "starting Tor:")))
}

/// Texte venu du réseau (pool, nœud), rendu inoffensif avant affichage : une seule ligne, longueur
/// bornée. L'app l'affiche dans sa propre interface : sans cela, un serveur hostile y ferait
/// apparaître un long message d'hameçonnage (« envoyez votre phrase secrète à… »).
pub fn untrusted_text(text: &str, max: usize) -> String {
  text.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// Destination réseau analysée et validée.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
  pub host: String,
  pub port: u16,
  pub tls: bool,
}

impl Endpoint {
  /// Analyse `http(s)://hôte:port` (nœud) ou `hôte:port` / `tls://hôte:port` (pool).
  pub fn parse(url: &str, default_port: u16) -> Result<Self, String> {
    let url = url.trim();
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://").or(url.strip_prefix("tls://")) {
      (true, r)
    } else if let Some(r) =
      url.strip_prefix("http://").or(url.strip_prefix("tcp://")).or(url.strip_prefix("stratum+tcp://"))
    {
      (false, r)
    } else if url.contains("://") {
      return Err(t("schéma d'URL non pris en charge", "unsupported URL scheme").into());
    } else {
      (false, url)
    };
    let rest = rest.split('/').next().unwrap_or("");
    let (host, port) = match rest.rsplit_once(':') {
      Some((h, p)) => (h, p.parse::<u16>().map_err(|_| t("port invalide", "invalid port").to_string())?),
      None => (rest, default_port),
    };
    let valid = !host.is_empty() &&
      host.len() <= 253 &&
      host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    if !valid {
      return Err(t("nom d'hôte invalide", "invalid host name").into());
    }
    Ok(Endpoint { host: host.to_ascii_lowercase(), port, tls })
  }

  pub fn is_local(&self) -> bool {
    self.host == "127.0.0.1" || self.host == "localhost"
  }

  pub fn is_onion(&self) -> bool {
    self.host.ends_with(".onion")
  }

  /// Un relais de sortie Tor peut lire et modifier du trafic en clair : hors .onion (chiffré de
  /// bout en bout par Tor) et hors machine locale, TLS est exigé.
  pub fn check_confidential(&self) -> Result<(), String> {
    if self.tls || self.is_onion() || self.is_local() {
      Ok(())
    } else {
      Err(t("connexion en clair refusée : utilisez une adresse .onion ou https/tls", "cleartext connection refused: use a .onion address or https/tls").into())
    }
  }
}

fn tls_connector() -> TlsConnector {
  static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
  let config = CONFIG.get_or_init(|| {
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    Arc::new(
      ClientConfig::builder_with_provider(Arc::new(tokio_rustls::rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("versions TLS par défaut")
        .with_root_certificates(roots)
        .with_no_client_auth(),
    )
  });
  TlsConnector::from(config.clone())
}

/// Ouvre un flux vers `ep` : en direct si local, sinon via Tor (jamais de repli en clair).
pub async fn connect(tor: Option<&Tor>, ep: &Endpoint) -> Result<Stream, String> {
  ep.check_confidential()?;
  let raw: Stream = if ep.is_local() {
    Box::pin(
      TcpStream::connect((ep.host.as_str(), ep.port)).await.map_err(|e| format!("{} {e}", t("connexion locale :", "local connection:")))?,
    )
  } else {
    let tor = tor.ok_or(t("Tor n'est pas démarré", "Tor is not running"))?;
    Box::pin(
      tor.connect((ep.host.as_str(), ep.port)).await.map_err(|e| format!("{} {e}", t("connexion via Tor :", "connection through Tor:")))?,
    )
  };
  if !ep.tls {
    return Ok(raw);
  }
  let name = ServerName::try_from(ep.host.clone()).map_err(|_| t("nom TLS invalide", "invalid TLS name").to_string())?;
  let stream = tls_connector().connect(name, raw).await.map_err(|e| format!("TLS : {e}"))?;
  Ok(Box::pin(stream))
}

/// Connexion directe (sans Tor) à un nœud en HTTPS, réservée au téléchargement des blocs quand
/// l'utilisateur l'a choisi. TLS est exigé : ni le réseau local ni le FAI ne lisent les blocs
/// demandés. Une adresse .onion, elle, n'est joignable que par Tor.
pub async fn connect_direct(ep: &Endpoint) -> Result<Stream, String> {
  if !ep.tls || ep.is_onion() {
    return Err(t("connexion directe impossible : le nœud doit être en https", "direct connection impossible: the node must use https").into());
  }
  let raw = TcpStream::connect((ep.host.as_str(), ep.port))
    .await
    .map_err(|e| format!("{} {e}", t("connexion directe :", "direct connection:")))?;
  let name = ServerName::try_from(ep.host.clone()).map_err(|_| t("nom TLS invalide", "invalid TLS name").to_string())?;
  let stream = tls_connector().connect(name, raw).await.map_err(|e| format!("TLS : {e}"))?;
  Ok(Box::pin(stream))
}

/// Transport HTTP vers un nœud Monero, avec connexion persistante.
#[derive(Clone)]
pub struct NodeTransport {
  tor: Option<Tor>,
  /// Sans Tor : voir `connect_direct`.
  direct: bool,
  ep: Arc<Endpoint>,
  conn: Arc<Mutex<Option<SendRequest<Full<Bytes>>>>>,
}

impl NodeTransport {
  pub fn new(tor: Option<Tor>, ep: Endpoint) -> Self {
    NodeTransport { tor, direct: false, ep: Arc::new(ep), conn: Arc::new(Mutex::new(None)) }
  }

  /// Transport direct en HTTPS (blocs uniquement).
  pub fn direct(ep: Endpoint) -> Self {
    NodeTransport { tor: None, direct: true, ep: Arc::new(ep), conn: Arc::new(Mutex::new(None)) }
  }

  async fn open(&self) -> Result<SendRequest<Full<Bytes>>, String> {
    let stream = if self.direct { connect_direct(&self.ep).await? } else { connect(self.tor.as_ref(), &self.ep).await? };
    let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
      .await
      .map_err(|e| format!("HTTP : {e}"))?;
    tokio::spawn(async move {
      let _ = conn.await;
    });
    Ok(sender)
  }

  async fn once(
    &self,
    slot: &mut Option<SendRequest<Full<Bytes>>>,
    route: &str,
    body: &[u8],
    limit: usize,
  ) -> Result<Vec<u8>, String> {
    if slot.as_ref().map_or(true, |s| s.is_closed()) {
      *slot = Some(self.open().await?);
    }
    let sender = slot.as_mut().expect("connexion ouverte ci-dessus");
    sender.ready().await.map_err(|e| format!("HTTP : {e}"))?;
    let req = Request::post(format!("/{}", route.trim_start_matches('/')))
      .header("host", format!("{}:{}", self.ep.host, self.ep.port))
      .header("content-type", "application/json")
      // Aucun en-tête identifiant : ni User-Agent, ni langue.
      .body(Full::new(Bytes::copy_from_slice(body)))
      .map_err(|e| format!("{} {e}", t("requête :", "request:")))?;
    let res = sender.send_request(req).await.map_err(|e| format!("HTTP : {e}"))?;
    if !res.status().is_success() {
      return Err(format!("{} {}", t("le nœud a répondu", "the node replied"), res.status()));
    }
    let body = Limited::new(res.into_body(), limit)
      .collect()
      .await
      .map_err(|e| format!("{} {e}", t("réponse trop grande ou interrompue :", "response too large or interrupted:")))?;
    Ok(body.to_bytes().to_vec())
  }
}

impl HttpTransport for NodeTransport {
  async fn post(
    &self,
    route: &str,
    body: Vec<u8>,
    response_size_limit: Option<usize>,
  ) -> Result<Vec<u8>, InterfaceError> {
    // Plafond dur même quand l'appelant n'en fixe pas : un nœud hostile ne peut pas saturer la RAM.
    let limit = response_size_limit.unwrap_or(256 << 20).min(256 << 20);
    let mut slot = self.conn.lock().await;
    let mut last = String::new();
    // Un circuit Tor peut tomber : on retente une fois sur une connexion neuve.
    for _ in 0 .. 2 {
      match tokio::time::timeout(Duration::from_secs(120), self.once(&mut slot, route, &body, limit)).await {
        Ok(Ok(bytes)) => return Ok(bytes),
        Ok(Err(e)) => last = e,
        Err(_) => last = t("délai dépassé", "timed out").into(),
      }
      *slot = None;
    }
    Err(InterfaceError::InterfaceError(last))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn endpoint_parsing() {
    let e = Endpoint::parse("http://abcdefonion.onion:18081/json_rpc", 18081).unwrap();
    assert_eq!((e.host.as_str(), e.port, e.tls), ("abcdefonion.onion", 18081, false));
    assert!(e.check_confidential().is_ok());

    let e = Endpoint::parse("https://node.example.org", 443).unwrap();
    assert_eq!((e.port, e.tls), (443, true));

    assert_eq!(Endpoint::parse("127.0.0.1:3333", 3333).unwrap().is_local(), true);
    assert!(Endpoint::parse("ftp://x:1", 1).is_err());
    assert!(Endpoint::parse("http://bad host:1", 1).is_err());
    assert!(Endpoint::parse("http://h:99999", 1).is_err());
  }

  #[test]
  fn cleartext_over_exit_is_refused() {
    let e = Endpoint::parse("http://node.example.org:18081", 18081).unwrap();
    assert!(e.check_confidential().is_err());
    // Un hôte qui ressemble à du local sans l'être ne contourne pas la règle.
    let e = Endpoint::parse("http://127.0.0.1.evil.org:18081", 18081).unwrap();
    assert!(!e.is_local() && e.check_confidential().is_err());
  }
}
