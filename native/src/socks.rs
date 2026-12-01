//! Pont SOCKS5 local vers le Tor embarqué, pour P2Pool.
//!
//! P2Pool est un programme à part : sans cela il se connecterait en direct, et ses pairs comme les
//! nœuds Monero qu'il interroge verraient l'adresse IP de l'utilisateur à côté de l'adresse du
//! wallet (publique sur la sidechain). Lancé avec `--socks5`, il envoie tout ici : RPC, flux ZMQ et
//! pairs, noms de domaine compris (aucune résolution DNS locale). Chaque connexion ressort par Tor.
//!
//! Le pont n'écoute que sur 127.0.0.1, sur un port choisi par le système, et ne sert que le
//! processus désigné par `serve_only` : un autre programme de la machine ne peut pas s'en servir
//! pour faire sortir son trafic par le Tor de l'app.

use std::{
  future::Future,
  net::{Ipv4Addr, Ipv6Addr},
  pin::Pin,
  sync::{
    atomic::{AtomicI32, Ordering},
    Arc,
  },
  time::Duration,
};

use metalxmr_core::i18n::t;
use tokio::{
  io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
  net::{TcpListener, TcpStream},
  task::{JoinHandle, JoinSet},
};

use crate::{
  net::{Stream, Tor},
  p2pool::process_has_tcp_peer,
};

/// Ouvre un flux vers `hôte:port` (par Tor dans l'app, vers un serveur local dans les tests).
pub type Connector =
  Arc<dyn Fn(String, u16) -> Pin<Box<dyn Future<Output = Result<Stream, String>> + Send>> + Send + Sync>;

/// Connexions relayées en même temps (P2Pool en garde une vingtaine).
const MAX_RELAYS: usize = 256;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// Un service .onion peut mettre plus d'une minute à répondre.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(120);

const VERSION: u8 = 5;
const NO_AUTH: u8 = 0;
const CMD_CONNECT: u8 = 1;
const REPLY_OK: u8 = 0;
const REPLY_REFUSED: u8 = 5;
const REPLY_BAD_COMMAND: u8 = 7;
const REPLY_BAD_ADDRESS: u8 = 8;

/// Connexions sortantes par Tor. Les adresses privées (réseau local) sont refusées par Arti.
pub fn through_tor(tor: Tor) -> Connector {
  Arc::new(move |host, port| {
    let tor = tor.clone();
    Box::pin(async move {
      let stream = tor.connect((host.as_str(), port)).await.map_err(|e| e.to_string())?;
      Ok(Box::pin(stream) as Stream)
    })
  })
}

async fn reply<S: AsyncWrite + Unpin>(stream: &mut S, code: u8) -> std::io::Result<()> {
  // Adresse liée : 0.0.0.0:0, le client n'en a pas l'usage.
  stream.write_all(&[VERSION, code, 0, 1, 0, 0, 0, 0, 0, 0]).await
}

/// Négociation SOCKS5 : renvoie la destination demandée. Seul CONNECT sans authentification est
/// accepté ; un nom de domaine n'est jamais résolu ici, il part tel quel dans Tor.
async fn read_target<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S) -> Result<(String, u16), ()> {
  let mut head = [0u8; 2];
  stream.read_exact(&mut head).await.map_err(drop)?;
  if head[0] != VERSION {
    return Err(());
  }
  let mut methods = vec![0u8; head[1] as usize];
  stream.read_exact(&mut methods).await.map_err(drop)?;
  if !methods.contains(&NO_AUTH) {
    let _ = stream.write_all(&[VERSION, 0xff]).await;
    return Err(());
  }
  stream.write_all(&[VERSION, NO_AUTH]).await.map_err(drop)?;

  let mut request = [0u8; 4];
  stream.read_exact(&mut request).await.map_err(drop)?;
  let [version, command, _, kind] = request;
  if version != VERSION {
    return Err(());
  }
  let host = match kind {
    1 => {
      let mut ip = [0u8; 4];
      stream.read_exact(&mut ip).await.map_err(drop)?;
      Ipv4Addr::from(ip).to_string()
    }
    4 => {
      let mut ip = [0u8; 16];
      stream.read_exact(&mut ip).await.map_err(drop)?;
      Ipv6Addr::from(ip).to_string()
    }
    3 => {
      let len = stream.read_u8().await.map_err(drop)? as usize;
      let mut name = vec![0u8; len];
      stream.read_exact(&mut name).await.map_err(drop)?;
      let valid = !name.is_empty() && name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'-');
      if !valid {
        let _ = reply(stream, REPLY_BAD_ADDRESS).await;
        return Err(());
      }
      String::from_utf8_lossy(&name).to_ascii_lowercase()
    }
    _ => {
      let _ = reply(stream, REPLY_BAD_ADDRESS).await;
      return Err(());
    }
  };
  let port = stream.read_u16().await.map_err(drop)?;
  if command != CMD_CONNECT {
    let _ = reply(stream, REPLY_BAD_COMMAND).await;
    return Err(());
  }
  Ok((host, port))
}

async fn serve(mut client: TcpStream, connect: Connector) {
  let Ok(Ok((host, port))) = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_target(&mut client)).await else { return };
  match tokio::time::timeout(CONNECT_TIMEOUT, connect(host, port)).await {
    Ok(Ok(mut remote)) => {
      if reply(&mut client, REPLY_OK).await.is_ok() {
        let _ = tokio::io::copy_bidirectional(&mut client, &mut remote).await;
      }
    }
    _ => {
      let _ = reply(&mut client, REPLY_REFUSED).await;
    }
  }
}

/// Pont en service. Le détruire ferme le port et coupe toutes les connexions relayées.
pub struct Bridge {
  port: u16,
  client: Arc<AtomicI32>,
  task: JoinHandle<()>,
}

impl Bridge {
  /// Ouvre le pont sur un port libre de 127.0.0.1. Tant que `serve_only` n'a pas été appelé, toute
  /// connexion est refusée. Doit être appelé dans un runtime tokio.
  pub async fn start(connect: Connector) -> Result<Bridge, String> {
    let io = |e: std::io::Error| format!("{} {e}", t("pont Tor de P2Pool :", "P2Pool Tor bridge:"));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.map_err(io)?;
    let port = listener.local_addr().map_err(io)?.port();
    let client = Arc::new(AtomicI32::new(0));
    let allowed = client.clone();
    let task = tokio::spawn(async move {
      // Les relais vivent dans cette tâche : l'annuler les arrête tous.
      let mut relays = JoinSet::new();
      loop {
        tokio::select! {
          accepted = listener.accept() => {
            let Ok((stream, peer)) = accepted else {
              tokio::time::sleep(Duration::from_millis(100)).await;
              continue;
            };
            let pid = allowed.load(Ordering::Relaxed);
            // Le côté client de cette connexion doit appartenir au processus servi.
            if pid > 0 && relays.len() < MAX_RELAYS && process_has_tcp_peer(pid, peer.port(), port) {
              relays.spawn(serve(stream, connect.clone()));
            }
          }
          Some(_) = relays.join_next(), if !relays.is_empty() => {}
        }
      }
    });
    Ok(Bridge { port, client, task })
  }

  pub fn port(&self) -> u16 {
    self.port
  }

  /// Réserve le pont au processus `pid`.
  pub fn serve_only(&self, pid: u32) {
    self.client.store(pid as i32, Ordering::Relaxed);
  }
}

impl Drop for Bridge {
  fn drop(&mut self) {
    self.task.abort();
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  async fn negotiate(bytes: &[u8]) -> (Result<(String, u16), ()>, Vec<u8>) {
    let (mut ours, mut theirs) = tokio::io::duplex(1024);
    ours.write_all(bytes).await.unwrap();
    let target = read_target(&mut theirs).await;
    drop(theirs);
    let mut answered = Vec::new();
    ours.read_to_end(&mut answered).await.unwrap();
    (target, answered)
  }

  #[tokio::test]
  async fn reads_the_requested_destination() {
    // Nom de domaine : rendu tel quel (en minuscules), jamais résolu ici.
    let mut request = vec![5, 1, 0, 5, 1, 0, 3, 20];
    request.extend_from_slice(b"Node2.MoneroDevs.org");
    request.extend_from_slice(&18089u16.to_be_bytes());
    let (target, answered) = negotiate(&request).await;
    assert_eq!(target, Ok(("node2.monerodevs.org".to_string(), 18089)));
    assert_eq!(answered, [5, 0]);

    let (target, _) = negotiate(&[5, 1, 0, 5, 1, 0, 1, 93, 95, 228, 56, 0x94, 0x02]).await;
    assert_eq!(target, Ok(("93.95.228.56".to_string(), 37890)));

    let mut v6 = vec![5, 1, 0, 5, 1, 0, 4];
    v6.extend_from_slice(&"2a01:4f9:6a:1a0d::2".parse::<Ipv6Addr>().unwrap().octets());
    v6.extend_from_slice(&37890u16.to_be_bytes());
    assert_eq!(negotiate(&v6).await.0, Ok(("2a01:4f9:6a:1a0d::2".to_string(), 37890)));
  }

  #[tokio::test]
  async fn refuses_what_it_does_not_relay() {
    // Authentification exigée par le client : refusée (méthode 0xff).
    let (target, answered) = negotiate(&[5, 1, 2]).await;
    assert!(target.is_err());
    assert_eq!(answered, [5, 0xff]);
    // BIND et UDP : seul CONNECT est relayé.
    let (target, answered) = negotiate(&[5, 1, 0, 5, 2, 0, 1, 1, 2, 3, 4, 0, 80]).await;
    assert!(target.is_err());
    assert_eq!(answered[.. 4], [5, 0, 5, REPLY_BAD_COMMAND]);
    // Nom d'hôte avec autre chose que lettres, chiffres, points et tirets.
    let mut odd = vec![5, 1, 0, 5, 1, 0, 3, 9];
    odd.extend_from_slice(b"a b\r\n.com");
    odd.extend_from_slice(&[0, 80]);
    let (target, answered) = negotiate(&odd).await;
    assert!(target.is_err());
    assert_eq!(answered[.. 4], [5, 0, 5, REPLY_BAD_ADDRESS]);
    // Autre protocole (SOCKS4, HTTP…).
    assert!(negotiate(&[4, 1, 0, 80]).await.0.is_err());
  }

  /// Le pont relaie pour le processus désigné, et pour lui seul.
  #[tokio::test]
  async fn relays_for_the_designated_process_only() {
    // « Internet » : un serveur local qui renvoie ce qu'il reçoit.
    let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_port = echo.local_addr().unwrap().port();
    tokio::spawn(async move {
      loop {
        let (mut socket, _) = echo.accept().await.unwrap();
        tokio::spawn(async move {
          let (mut r, mut w) = socket.split();
          let _ = tokio::io::copy(&mut r, &mut w).await;
        });
      }
    });
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = asked.clone();
    let connect: Connector = Arc::new(move |host, port| {
      seen.lock().unwrap().push((host, port));
      Box::pin(async move {
        let stream = TcpStream::connect(("127.0.0.1", echo_port)).await.map_err(|e| e.to_string())?;
        Ok(Box::pin(stream) as Stream)
      })
    });
    let bridge = Bridge::start(connect).await.unwrap();

    let mut request = vec![5, 1, 0, 5, 1, 0, 3, 11];
    request.extend_from_slice(b"example.org");
    request.extend_from_slice(&443u16.to_be_bytes());

    // Personne n'est encore désigné, puis un autre processus (launchd) : rien n'est relayé.
    for pid in [None, Some(1)] {
      if let Some(pid) = pid {
        bridge.serve_only(pid);
      }
      let mut stranger = TcpStream::connect(("127.0.0.1", bridge.port())).await.unwrap();
      let _ = stranger.write_all(&request).await;
      let mut answer = Vec::new();
      let _ = stranger.read_to_end(&mut answer).await;
      assert!(answer.is_empty(), "le pont a répondu à un inconnu");
    }
    assert!(asked.lock().unwrap().is_empty());

    // Notre propre processus désigné : négociation, puis les octets font l'aller-retour.
    bridge.serve_only(std::process::id());
    let mut client = TcpStream::connect(("127.0.0.1", bridge.port())).await.unwrap();
    client.write_all(&request).await.unwrap();
    let mut answer = [0u8; 12];
    client.read_exact(&mut answer).await.unwrap();
    assert_eq!(answer[.. 4], [5, 0, 5, REPLY_OK]);
    client.write_all(b"bonjour").await.unwrap();
    let mut back = [0u8; 7];
    client.read_exact(&mut back).await.unwrap();
    assert_eq!(&back, b"bonjour");
    assert_eq!(*asked.lock().unwrap(), vec![("example.org".to_string(), 443)]);

    // Pont détruit : le port se ferme et la connexion relayée est coupée.
    let port = bridge.port();
    drop(bridge);
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut rest)).await.expect("connexion coupée");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
  }
}
