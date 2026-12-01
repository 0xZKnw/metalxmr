//! `mxmr` : la commande des agents IA pour MetalXMR.
//!
//! Un client, rien de plus : il envoie une ligne JSON au socket local de l'app et affiche la
//! réponse. Il ne détient aucune clé, ne lit aucun coffre et ne peut ni changer les limites ni
//! approuver un paiement : tout cela reste dans l'app (voir native/src/agent.rs).

use std::{
  io::{Read, Write},
  os::unix::{fs::OpenOptionsExt, net::UnixStream},
  path::PathBuf,
  process::ExitCode,
  time::{Duration, Instant},
};

use serde_json::{json, Value};

const SKILL: &str = include_str!("../SKILL.md");

// Codes de sortie : stables, un agent s'y fie plus qu'au texte.
const OK: u8 = 0;
const FAILED: u8 = 1;
const USAGE: u8 = 2;
const PENDING: u8 = 3;
const DENIED: u8 = 4;
const FUNDS: u8 = 5;
const UNAVAILABLE: u8 = 6;
const UNAUTHORIZED: u8 = 7;
const EXPIRED: u8 = 8;
const RATE: u8 = 9;
const NOT_FOUND: u8 = 10;

const HELP: &str = "\
mxmr - Monero payments for AI agents, through the MetalXMR app (stagenet only for now)

mxmr holds no keys. The MetalXMR app applies the user's limits and asks them to approve
anything outside those limits.

USAGE
  mxmr <command> [options]

COMMANDS
  status                         Is MetalXMR reachable? Session time left and balance
  balance                        Balance and unlocked (spendable now) amount
  limits                         Spending limits, amount spent today, trusted recipients
  pay <address> <amount> --reason <text> [--key <id>] [--wait <seconds>]
                                 Pay an address. Amount in XMR, e.g. 0.05
  request <id> [--wait <seconds>]
                                 State of a payment request (pending, sent, denied, ...)
  requests                       The last 20 payment requests
  receive [--label <text>]       A fresh address to get paid on
  history                        Incoming and outgoing transactions
  proof <txid>                   Payment proof (transaction key) of a payment sent
  login                          Store the agent token, read from standard input
  logout                         Forget the stored token
  skill [install]                Print the agent skill, or install it in ~/.claude/skills/mxmr
  commands                       Machine-readable description of every command (JSON)

OPTIONS
  --json            Print JSON on standard output (recommended for agents)
  --socket <path>   Socket of the app (default: the MetalXMR data folder, or $MXMR_SOCKET)
  -h, --help        This help
  --version         Version

TOKEN
  Created in MetalXMR (Agents > New agent), shown once. Give it to mxmr with
  `mxmr login` (reads standard input) or the MXMR_TOKEN environment variable.
  Never pass it as an argument.

EXIT CODES
  0 done      1 failed       2 bad usage     3 waiting for the user's approval
  4 denied    5 not enough spendable funds   6 app not running, agents off or paused
  7 token missing or revoked  8 request expired  9 too many requests  10 not found
";

fn commands() -> Value {
  json!({
    "name": "mxmr",
    "version": env!("CARGO_PKG_VERSION"),
    "network": "stagenet",
    "global_options": {
      "--json": "print JSON on stdout; errors are {\"ok\":false,\"code\":...,\"error\":...}",
      "--socket <path>": "socket of the app (or MXMR_SOCKET)",
    },
    "environment": { "MXMR_TOKEN": "agent token", "MXMR_SOCKET": "socket of the app" },
    "amounts": "decimal XMR strings, e.g. \"0.05\"",
    "commands": {
      "status": { "args": [], "returns": ["agent", "net", "session_until", "session_seconds_left", "balance"] },
      "balance": { "args": [], "returns": ["balance", "unlocked", "pending_out", "scanned_height"] },
      "limits": { "args": [], "returns": ["max_per_payment", "max_per_day", "spent_today", "remaining_today", "approve_new_recipients", "trusted_recipients", "pending_ttl_seconds"] },
      "pay": {
        "args": ["<address>", "<amount>"],
        "options": {
          "--reason <text>": "required; shown to the user and kept in the log",
          "--key <id>": "idempotency key (letters, digits, - _ .; at most 64); same key = same payment",
          "--wait <seconds>": "wait this long for the user's approval before returning",
        },
        "returns": ["id", "status", "tx", "tx_key", "fee", "why", "expires", "duplicate"],
        "status_values": ["sent", "pending", "denied", "expired", "failed"],
        "why_values": ["new_recipient", "over_payment_limit", "over_daily_limit"],
      },
      "request": { "args": ["<id>"], "options": { "--wait <seconds>": "wait while it is pending" }, "returns": "same as pay" },
      "requests": { "args": [], "returns": "list of requests, newest first" },
      "receive": { "args": [], "options": { "--label <text>": "name of the address" }, "returns": ["index", "address", "label"] },
      "history": { "args": [], "returns": "list of {tx, amount, incoming, fee, dest, height, time, confirmations, subaddress, label}" },
      "proof": { "args": ["<txid>"], "returns": ["tx", "tx_key", "dests"] },
      "login": { "args": [], "stdin": "the token" },
      "logout": { "args": [] },
      "skill": { "args": ["[install]"] },
      "commands": { "args": [] },
    },
    "exit_codes": {
      "0": "done", "1": "failed", "2": "bad usage or invalid request", "3": "waiting for the user's approval",
      "4": "denied by the user", "5": "not enough spendable funds", "6": "app not running, agents off or paused",
      "7": "token missing or revoked", "8": "request expired", "9": "too many requests", "10": "not found",
    },
  })
}

struct Failure {
  exit: u8,
  code: String,
  message: String,
}

fn fail(exit: u8, code: &str, message: impl Into<String>) -> Failure {
  Failure { exit, code: code.to_owned(), message: message.into() }
}

fn usage(message: impl Into<String>) -> Failure {
  fail(USAGE, "usage", message)
}

fn home() -> Result<PathBuf, Failure> {
  std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| fail(FAILED, "failed", "HOME is not set"))
}

fn token_path() -> Result<PathBuf, Failure> {
  let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
    Some(dir) => PathBuf::from(dir),
    None => home()?.join(".config"),
  };
  Ok(base.join("mxmr").join("token"))
}

fn read_token() -> Result<String, Failure> {
  if let Ok(token) = std::env::var("MXMR_TOKEN") {
    if !token.trim().is_empty() {
      return Ok(token.trim().to_owned());
    }
  }
  match std::fs::read_to_string(token_path()?) {
    Ok(token) if !token.trim().is_empty() => Ok(token.trim().to_owned()),
    _ => Err(fail(UNAUTHORIZED, "unauthorized", "no agent token: create one in MetalXMR (Agents > New agent), then run `mxmr login`")),
  }
}

struct Options {
  json: bool,
  socket: Option<PathBuf>,
  wait: u64,
  reason: Option<String>,
  key: Option<String>,
  label: Option<String>,
  positional: Vec<String>,
}

fn parse(args: Vec<String>) -> Result<Options, Failure> {
  let mut options = Options { json: false, socket: None, wait: 0, reason: None, key: None, label: None, positional: vec![] };
  let mut args = args.into_iter();
  while let Some(arg) = args.next() {
    let mut value = |name: &str| args.next().ok_or_else(|| usage(format!("{name} needs a value")));
    match arg.as_str() {
      "--json" => options.json = true,
      "--socket" => options.socket = Some(PathBuf::from(value("--socket")?)),
      "--wait" => {
        options.wait = value("--wait")?.parse::<u64>().map_err(|_| usage("--wait takes a number of seconds"))?.min(900);
      }
      "--reason" => options.reason = Some(value("--reason")?),
      "--key" => options.key = Some(value("--key")?),
      "--label" => options.label = Some(value("--label")?),
      // Le jeton en argument resterait visible dans la liste des processus et l'historique.
      "--token" => return Err(usage("the token is never passed as an argument: use `mxmr login` or MXMR_TOKEN")),
      other if other.starts_with('-') && other.len() > 1 => return Err(usage(format!("unknown option {other}"))),
      _ => options.positional.push(arg),
    }
  }
  Ok(options)
}

fn socket_path(options: &Options) -> Result<PathBuf, Failure> {
  if let Some(path) = &options.socket {
    return Ok(path.clone());
  }
  if let Some(path) = std::env::var_os("MXMR_SOCKET").filter(|v| !v.is_empty()) {
    return Ok(PathBuf::from(path));
  }
  Ok(home()?.join("Library/Application Support/MetalXMR/agent.sock"))
}

/// Une requête, une réponse. Rend `data`, ou l'échec avec son code de sortie.
fn call(options: &Options, mut request: Value, with_token: bool) -> Result<Value, Failure> {
  if with_token {
    request["token"] = json!(read_token()?);
  }
  let unavailable = || fail(UNAVAILABLE, "off", "MetalXMR is not running, or agent access is turned off (MetalXMR > Agents)");
  let mut stream = UnixStream::connect(socket_path(options)?).map_err(|_| unavailable())?;
  // Un paiement passe par Tor : la réponse peut prendre plus d'une minute.
  let _ = stream.set_read_timeout(Some(Duration::from_secs(240)));
  let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
  stream.write_all(format!("{request}\n").as_bytes()).map_err(|_| unavailable())?;
  let mut text = String::new();
  stream
    .take(4 << 20)
    .read_to_string(&mut text)
    .map_err(|_| fail(FAILED, "failed", "no answer from MetalXMR (it may still be sending: check `mxmr requests`)"))?;
  let reply: Value = serde_json::from_str(text.trim()).map_err(|_| fail(FAILED, "failed", "unreadable answer from MetalXMR"))?;
  if reply["ok"] == true {
    return Ok(reply["data"].clone());
  }
  let code = reply["code"].as_str().unwrap_or("failed").to_owned();
  let exit = match code.as_str() {
    "invalid" => USAGE,
    "funds" | "funds_locked" => FUNDS,
    "off" | "paused" => UNAVAILABLE,
    "unauthorized" => UNAUTHORIZED,
    "rate" => RATE,
    "not_found" => NOT_FOUND,
    _ => FAILED,
  };
  Err(Failure { exit, code, message: reply["error"].as_str().unwrap_or("request refused").to_owned() })
}

/// Code de sortie d'une demande de paiement d'après son état.
fn request_exit(entry: &Value) -> u8 {
  match entry["status"].as_str() {
    Some("sent") => OK,
    Some("pending") => PENDING,
    Some("denied") => DENIED,
    Some("expired") => EXPIRED,
    _ => FAILED,
  }
}

/// Attend la décision de l'utilisateur, au plus `wait` secondes.
fn follow(options: &Options, mut entry: Value) -> Result<Value, Failure> {
  let deadline = Instant::now() + Duration::from_secs(options.wait);
  while entry["status"] == "pending" && Instant::now() < deadline {
    std::thread::sleep(Duration::from_secs(2));
    entry = call(options, json!({ "cmd": "request", "id": entry["id"] }), true)?;
  }
  Ok(entry)
}

fn text(value: &Value, key: &str) -> String {
  match &value[key] {
    Value::String(s) => s.clone(),
    Value::Null => String::new(),
    other => other.to_string(),
  }
}

fn describe_request(entry: &Value) -> String {
  let mut out = format!("{}  {} XMR to {}\n", text(entry, "status"), text(entry, "amount"), text(entry, "dest"));
  out += &format!("id      {}\nreason  {}\n", text(entry, "id"), text(entry, "reason"));
  match entry["status"].as_str() {
    Some("sent") => {
      out += &format!("tx      {}\nfee     {} XMR\n", text(entry, "tx"), text(entry, "fee"));
      if !text(entry, "tx_key").is_empty() {
        out += &format!("tx_key  {}\n", text(entry, "tx_key"));
      }
    }
    Some("pending") => {
      out += &format!("why     {}\nApprove it in MetalXMR, then: mxmr request {} --wait 120\n", text(entry, "why"), text(entry, "id"));
    }
    Some("failed") => out += &format!("error   {}\n", text(entry, "error")),
    _ => {}
  }
  if entry["duplicate"] == true {
    out += "(same request as before: nothing was paid twice)\n";
  }
  out
}

fn describe(command: &str, data: &Value) -> String {
  match command {
    "status" => format!(
      "MetalXMR is reachable ({})\nagent    {}\nsession  {} min left\nbalance  {} XMR ({} spendable now)\n",
      text(data, "net"),
      text(data, "agent"),
      data["session_seconds_left"].as_u64().unwrap_or(0) / 60,
      text(&data["balance"], "balance"),
      text(&data["balance"], "unlocked"),
    ),
    "balance" => format!(
      "balance  {} XMR\nunlocked {} XMR (spendable now)\n",
      text(data, "balance"),
      text(data, "unlocked")
    ),
    "limits" => format!(
      "per payment      {} XMR\nper day          {} XMR ({} spent, {} left)\nnew recipients   {}\ntrusted          {}\n",
      text(data, "max_per_payment"),
      text(data, "max_per_day"),
      text(data, "spent_today"),
      text(data, "remaining_today"),
      if data["approve_new_recipients"] == true { "need the user's approval" } else { "allowed within the limits" },
      data["trusted_recipients"].as_array().map_or(0, Vec::len),
    ),
    "pay" | "request" => describe_request(data),
    "requests" => data.as_array().into_iter().flatten().fold(String::new(), |out, e| {
      out + &format!("{}  {:8}  {} XMR  {}\n", text(e, "id"), text(e, "status"), text(e, "amount"), text(e, "reason"))
    }),
    "receive" => format!("{}\n", text(data, "address")),
    "history" => data.as_array().into_iter().flatten().fold(String::new(), |out, e| {
      let sign = if e["incoming"] == true { "+" } else { "-" };
      out + &format!("{sign}{} XMR  {} conf  {}\n", text(e, "amount"), text(e, "confirmations"), text(e, "tx"))
    }),
    "proof" => format!("tx      {}\ntx_key  {}\n", text(data, "tx"), text(data, "tx_key")),
    _ => format!("{data}\n"),
  }
}

fn login() -> Result<String, Failure> {
  let mut token = String::new();
  std::io::stdin().take(4096).read_to_string(&mut token).map_err(|_| usage("could not read the token from standard input"))?;
  let token = token.trim();
  if !token.starts_with("mxmr_") || token.len() > 200 || !token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
    return Err(usage("that does not look like a MetalXMR agent token (it starts with mxmr_)"));
  }
  let path = token_path()?;
  let io = |e: std::io::Error| fail(FAILED, "failed", format!("could not store the token: {e}"));
  let dir = path.parent().expect("le chemin du jeton a un dossier parent");
  std::fs::create_dir_all(dir).map_err(io)?;
  // Lisible par l'utilisateur seul, et jamais écrit à travers un fichier préexistant.
  let _ = std::fs::remove_file(&path);
  let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).map_err(io)?;
  file.write_all(token.as_bytes()).map_err(io)?;
  Ok(format!("token stored in {}\n", path.display()))
}

fn install_skill() -> Result<String, Failure> {
  let dir = home()?.join(".claude/skills/mxmr");
  let io = |e: std::io::Error| fail(FAILED, "failed", format!("could not install the skill: {e}"));
  std::fs::create_dir_all(&dir).map_err(io)?;
  std::fs::write(dir.join("SKILL.md"), SKILL).map_err(io)?;
  Ok(format!("skill installed in {}\n", dir.display()))
}

/// Exécute la commande. Rend le texte à afficher et le code de sortie.
fn run(options: &Options) -> Result<(String, u8), Failure> {
  let command = options.positional.first().map(String::as_str).unwrap_or_default();
  let args = &options.positional[options.positional.len().min(1) ..];
  let arity = |n: usize, what: &str| if args.len() == n { Ok(()) } else { Err(usage(format!("usage: mxmr {what}"))) };
  let show = |data: &Value| if options.json { format!("{data}\n") } else { describe(command, data) };

  match command {
    "status" | "balance" | "limits" | "requests" | "history" => {
      arity(0, command)?;
      if command == "status" {
        // D'abord sans jeton : distingue « app absente » de « jeton manquant ».
        call(options, json!({ "cmd": "hello" }), false)?;
      }
      let data = call(options, json!({ "cmd": command }), true)?;
      Ok((show(&data), OK))
    }
    "pay" => {
      arity(2, "pay <address> <amount> --reason <text> [--key <id>] [--wait <seconds>]")?;
      let reason = options.reason.clone().ok_or_else(|| usage("--reason is required: say what the payment is for"))?;
      let request = json!({ "cmd": "pay", "dest": args[0], "amount": args[1], "reason": reason, "key": options.key.clone().unwrap_or_default() });
      let entry = follow(options, call(options, request, true)?)?;
      Ok((show(&entry), request_exit(&entry)))
    }
    "request" => {
      arity(1, "request <id> [--wait <seconds>]")?;
      let entry = follow(options, call(options, json!({ "cmd": "request", "id": args[0] }), true)?)?;
      Ok((show(&entry), request_exit(&entry)))
    }
    "receive" => {
      arity(0, "receive [--label <text>]")?;
      let data = call(options, json!({ "cmd": "receive", "label": options.label.clone().unwrap_or_default() }), true)?;
      Ok((show(&data), OK))
    }
    "proof" => {
      arity(1, "proof <txid>")?;
      let data = call(options, json!({ "cmd": "proof", "tx": args[0] }), true)?;
      Ok((show(&data), OK))
    }
    "login" => {
      arity(0, "login  (the token is read from standard input)")?;
      login().map(|out| (out, OK))
    }
    "logout" => {
      let _ = std::fs::remove_file(token_path()?);
      Ok(("token forgotten\n".to_owned(), OK))
    }
    "skill" => match args.first().map(String::as_str) {
      None => Ok((SKILL.to_owned(), OK)),
      Some("install") => install_skill().map(|out| (out, OK)),
      Some(_) => Err(usage("usage: mxmr skill [install]")),
    },
    "commands" => Ok((format!("{}\n", commands()), OK)),
    "" => Err(usage("no command given; see `mxmr --help`")),
    other => Err(usage(format!("unknown command `{other}`; see `mxmr --help`"))),
  }
}

fn main() -> ExitCode {
  let args: Vec<String> = std::env::args().skip(1).collect();
  if args.iter().any(|a| a == "-h" || a == "--help") || args.is_empty() {
    print!("{HELP}");
    return ExitCode::from(if args.is_empty() { USAGE } else { OK });
  }
  if args.iter().any(|a| a == "--version") {
    println!("mxmr {}", env!("CARGO_PKG_VERSION"));
    return ExitCode::from(OK);
  }
  let json_wanted = args.iter().any(|a| a == "--json");
  match parse(args).and_then(|options| run(&options)) {
    Ok((out, exit)) => {
      print!("{out}");
      ExitCode::from(exit)
    }
    Err(failure) => {
      if json_wanted {
        println!("{}", json!({ "ok": false, "code": failure.code, "error": failure.message }));
      } else {
        eprintln!("mxmr: {}", failure.message);
      }
      ExitCode::from(failure.exit)
    }
  }
}
