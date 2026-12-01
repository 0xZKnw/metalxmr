//! Requêtes HTTPS vers GitHub pour les mises à jour (et vers la source du cours, si l'utilisateur
//! l'active), toujours via Tor.
//!
//! Seuls les hôtes de la liste donnée sont autorisés, redirections comprises : une réponse piégée
//! ne peut pas envoyer l'app télécharger ailleurs.

use std::{
  path::Path,
  sync::atomic::{AtomicU64, Ordering},
  time::Duration,
};

use http_body_util::{BodyExt, Full};
use hyper::{body::Bytes, Request};
use hyper_util::rt::TokioIo;
use tokio::io::AsyncWriteExt;

use metalxmr_core::i18n::t;

use crate::net::{self, Endpoint, Tor};

/// Hôtes des mises à jour.
pub const GITHUB_HOSTS: [&str; 4] =
  ["api.github.com", "github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];
/// Hôte du cours XMR (API publique de Kraken, sans clé ni compte).
pub const PRICE_HOSTS: [&str; 1] = ["api.kraken.com"];
const MAX_REDIRECTS: usize = 5;

#[derive(Debug, PartialEq, Eq)]
struct Target {
  host: String,
  path: String,
}

fn parse(url: &str, hosts: &[&str]) -> Result<Target, String> {
  let bad = || t("adresse refusée", "URL refused").to_string();
  let rest = url.strip_prefix("https://").ok_or_else(bad)?;
  let (host, path) = match rest.find('/') {
    Some(i) => (&rest[.. i], &rest[i ..]),
    None => (rest, "/"),
  };
  let host = host.to_ascii_lowercase();
  if !hosts.contains(&host.as_str()) || path.chars().any(|c| c.is_whitespace() || c.is_control()) {
    return Err(bad());
  }
  Ok(Target { host, path: path.to_owned() })
}

/// Destination du corps de la réponse.
pub enum Sink<'a> {
  Memory(&'a mut Vec<u8>),
  File(&'a Path),
}

enum Failure {
  /// Limite de l'API GitHub atteinte pour l'adresse de sortie Tor : un autre circuit peut passer.
  RateLimited,
  Other(String),
}

async fn get_once(tor: &Tor, url: &str, hosts: &[&str], accept: &str, limit: u64, sink: &mut Sink<'_>, progress: &AtomicU64) -> Result<(), Failure> {
  let mut current = url.to_owned();
  for _ in 0 ..= MAX_REDIRECTS {
    let target = parse(&current, hosts).map_err(Failure::Other)?;
    let ep = Endpoint { host: target.host.clone(), port: 443, tls: true };
    let stream = tokio::time::timeout(Duration::from_secs(60), net::connect(Some(tor), &ep))
      .await
      .map_err(|_| Failure::Other(t("délai de connexion dépassé", "connection timed out").into()))?
      .map_err(Failure::Other)?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
      .await
      .map_err(|e| Failure::Other(format!("HTTP : {e}")))?;
    tokio::spawn(async move {
      let _ = conn.await;
    });
    let mut request = Request::get(&target.path)
      .header("host", &target.host)
      .header("accept", accept)
      // Identifiant générique : ni version, ni système, ni langue.
      .header("user-agent", "MetalXMR");
    if target.host == "api.github.com" {
      request = request.header("x-github-api-version", "2022-11-28");
    }
    let request = request.body(Full::new(Bytes::new())).map_err(|e| Failure::Other(e.to_string()))?;
    let response = sender.send_request(request).await.map_err(|e| Failure::Other(format!("HTTP : {e}")))?;
    let status = response.status();

    if status.is_redirection() {
      let location = response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| Failure::Other(t("redirection invalide", "invalid redirect").into()))?;
      current = if location.starts_with('/') { format!("https://{}{location}", target.host) } else { location.to_owned() };
      continue;
    }
    if status.as_u16() == 403 || status.as_u16() == 429 {
      return Err(Failure::RateLimited);
    }
    if !status.is_success() {
      return Err(Failure::Other(format!("{} {status}", t("le serveur a répondu", "the server replied"))));
    }

    let mut body = response.into_body();
    let mut received = 0u64;
    let mut file = match sink {
      Sink::File(path) => Some(
        tokio::fs::OpenOptions::new()
          .write(true)
          // Fichier toujours neuf (O_EXCL) : jamais d'écriture à travers un lien symbolique.
          .create_new(true)
          .mode(0o600)
          .open(path)
          .await
          .map_err(|e| Failure::Other(e.to_string()))?,
      ),
      Sink::Memory(buf) => {
        buf.clear();
        None
      }
    };
    while let Some(frame) = tokio::time::timeout(Duration::from_secs(120), body.frame())
      .await
      .map_err(|_| Failure::Other(t("téléchargement bloqué", "download stalled").into()))?
    {
      let frame = frame.map_err(|e| Failure::Other(format!("HTTP : {e}")))?;
      let Ok(data) = frame.into_data() else { continue };
      received += data.len() as u64;
      if received > limit {
        return Err(Failure::Other(t("réponse plus grande que prévu", "response larger than expected").into()));
      }
      progress.store(received, Ordering::Relaxed);
      match (&mut file, &mut *sink) {
        (Some(f), _) => f.write_all(&data).await.map_err(|e| Failure::Other(e.to_string()))?,
        (None, Sink::Memory(buf)) => buf.extend_from_slice(&data),
        _ => {}
      }
    }
    if let Some(mut f) = file {
      f.flush().await.map_err(|e| Failure::Other(e.to_string()))?;
      f.sync_all().await.map_err(|e| Failure::Other(e.to_string()))?;
    }
    return Ok(());
  }
  Err(Failure::Other(t("trop de redirections", "too many redirects").into()))
}

/// GET via Tor vers GitHub. En cas de limite de débit, réessaie sur de nouveaux circuits.
pub async fn get(tor: &Tor, url: &str, accept: &str, limit: u64, sink: Sink<'_>, progress: &AtomicU64) -> Result<(), String> {
  get_from(tor, url, &GITHUB_HOSTS, accept, limit, sink, progress).await
}

/// GET via Tor vers un hôte de `hosts`. Refus ou limite de débit (fréquents pour les sorties
/// Tor) : réessaie sur de nouveaux circuits.
pub async fn get_from(tor: &Tor, url: &str, hosts: &[&str], accept: &str, limit: u64, mut sink: Sink<'_>, progress: &AtomicU64) -> Result<(), String> {
  for attempt in 0 .. 4 {
    let client: Tor = if attempt == 0 { tor.clone() } else { tor.isolated_client() };
    match get_once(&client, url, hosts, accept, limit, &mut sink, progress).await {
      Ok(()) => return Ok(()),
      Err(Failure::RateLimited) => continue,
      Err(Failure::Other(e)) => return Err(e),
    }
  }
  Err(t(
    "le serveur limite les requêtes depuis Tor en ce moment, réessayez plus tard",
    "the server is rate-limiting requests from Tor right now, try again later",
  )
  .into())
}


#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn only_github_over_https() {
    assert_eq!(
      parse("https://api.github.com/repos/a/b/releases?per_page=100", &GITHUB_HOSTS).unwrap(),
      Target { host: "api.github.com".into(), path: "/repos/a/b/releases?per_page=100".into() }
    );
    assert!(parse("http://github.com/x", &GITHUB_HOSTS).is_err());
    assert!(parse("https://github.com.evil.org/x", &GITHUB_HOSTS).is_err());
    assert!(parse("https://user@github.com/x", &GITHUB_HOSTS).is_err());
    assert!(parse("https://github.com:444/x", &GITHUB_HOSTS).is_err());
    assert!(parse("https://evil.org/x", &GITHUB_HOSTS).is_err());
    // Chaque usage a sa liste : le cours ne peut pas servir à joindre GitHub, ni l'inverse.
    assert!(parse("https://api.kraken.com/0/public/Ticker?pair=XMRUSD,XMREUR", &PRICE_HOSTS).is_ok());
    assert!(parse("https://api.kraken.com/0/public/Ticker", &GITHUB_HOSTS).is_err());
    assert!(parse("https://api.github.com/x", &PRICE_HOSTS).is_err());
  }
}
