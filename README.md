# MetalXMR

A native Monero wallet for macOS, with a built-in RandomX miner tuned for Apple Silicon.
Payments, mining and updates go through Tor, the keys never leave your Mac, and the interface speaks
English and French.

> **Alpha software, not audited.** Use **stagenet** (the default) to try it. Do not put
> meaningful amounts on mainnet yet.

## Features

- **Native SwiftUI app** for macOS 14+, desktop layout, keyboard shortcuts (⌘1–⌘8, ⌘L to lock).
- **Wallet**: create, restore from the standard 25-word phrase (compatible with the official
  wallet), subaddresses, sync, send with fee preview. Signing a transaction requires Touch ID or
  the password again: an unlocked Mac is not enough to spend.
- **Private by default**: an embedded Tor client ([Arti](https://gitlab.torproject.org/tpo/core/arti))
  carries payments, fee and decoy requests, pools (the built-in P2Pool included) and updates.
  Cleartext connections are refused unless the node is a `.onion` or on `localhost`; remote nodes
  must use TLS. One thing does **not** go through Tor: block download while *Fast sync* is on (the
  default: the nodes see your IP address and how old the wallet is, never your addresses or
  amounts).
- **Secure storage**: the wallet is an encrypted vault (Argon2id + XChaCha20-Poly1305, header
  authenticated), written atomically with `0600` permissions and excluded from backups. New
  passwords need at least 10 characters, 5 of them different.
- **Touch ID unlock** (opt-in): the vault password is encrypted with a Secure Enclave key that only
  your fingerprint can use (`biometryCurrentSet`: adding or removing a fingerprint invalidates it).
  The file is padded, so it does not reveal the password's length. Works with a locally signed
  build, no Apple Developer account needed. Password fallback.
- **Auto-lock** after inactivity (30 minutes at most), when the display sleeps, the session locks
  or another user takes over. Locking is immediate even in the middle of a sync, and keys are wiped
  from memory; the engine also wipes every buffer it frees. The secret phrase is hidden from
  screenshots while displayed.
- **Miner**: RandomX with the ARM64 JIT and hardware AES, full 2 GiB dataset built on all cores,
  pipelined hashing, Stratum client (P2Pool or any pool). Pauses on battery and on thermal pressure.
  The built-in P2Pool sends all its traffic (peers, node RPC and ZMQ, no local DNS) through the
  app's Tor client, over a local SOCKS5 bridge reserved to it: neither its peers nor the Monero
  nodes see your IP address next to the wallet's main address, which is public on the sidechain.
  A remote pool (`.onion` or `tls://`) is reached through Tor as well. The miner only talks to the
  local P2Pool port after checking that the built-in P2Pool is the process behind it.
- **Address book, labels and notes**, stored in the encrypted vault. Pay several recipients in one
  transaction, paste a `monero:` payment link, request an amount with a QR code, export the history
  as CSV, and copy a **payment proof** (transaction key, checkable with `check_tx_key` in the
  official wallet) for anything this wallet sent.
- **Several wallets** per network, and **view-only wallets** (primary address + secret view key, or
  a file exported by another MetalXMR).
- **Offline signing**: a view-only wallet on a connected Mac prepares the transaction, the Mac that
  holds the keys rebuilds it from its parts, shows what it is about to sign and signs it without
  any network (*Continue offline* at launch), and the connected Mac broadcasts it. Key images go
  back the same way so the view-only wallet recognises spends.
- **Proof-of-work check** (mainnet): every block that carries a payment to the wallet, and one
  random block per batch, must have a RandomX hash below a difficulty floor built into the app
  (one eighth of the difficulty observed at that height). A node can no longer invent a payment
  for free: it has to give up a real block. See `native/src/pow.rs` for what this does not cover.
- **Mining extras**: hashrate chart, expected earnings per day, mining rewards received, a
  schedule (hours, idle only, quiet mode), a built-in benchmark of the three profiles, mining at
  launch and opening at login.
- **Node list** with response times through Tor and automatic failover between your own nodes.
- **Menu bar icon** and optional notifications (payment received, P2Pool share found).
- **Optional**: keep syncing while locked (only the view key stays in memory), and the XMR price
  in EUR or USD (off by default; one request to Kraken through Tor, on its own circuits, with no
  address or amount in it).
- **AI agents can pay, within your limits** (stagenet only for now): the `mxmr` command lets an
  agent such as Claude Code pay and get paid in Monero without ever holding a key. See
  [AI agents](#ai-agents-stagenet).
- **Stagenet solo mining**: on stagenet the miner works straight on the node, where a Mac finds
  whole blocks (about one every 20 to 30 minutes on an M-series chip at the difficulty seen in
  December 2026). A quick way to get test coins.
- **Your mainnet keys on stagenet**: one click creates the stagenet wallet from a mainnet wallet's
  secret phrase (same password, different addresses).
- **Browser extension** (Chrome, Brave; `extension/`): the same wallet core compiled to
  WebAssembly, with create and restore, subaddresses with labels and QR codes, send to one or
  several recipients with fee preview, history with notes and payment proofs, address book,
  rescan and auto-lock. Keys live only in the memory of the open window; closing it locks the
  wallet. **It does not use Tor**: the node sees your IP address. No mining, no view-only wallets.
- **Hardened runtime**: the only entitlement is `allow-jit`, needed by RandomX.

### AI agents (stagenet)

An agent gets a command, `mxmr`, and a skill that teaches it the rules. The app keeps everything
that matters:

- **A wallet of its own.** The agent never touches your wallet. It spends from a separate wallet,
  derived from your secret phrase (restoring the phrase recovers it), that you fund yourself.
  Monero cannot enforce a spending cap on-chain, so this is the hard limit: the most an agent can
  lose is what you put there.
- **No key outside the app.** `mxmr` is a client of a local socket (`0600`, same user only). No
  command returns a key or a secret phrase, and the socket reaches none of the app's own commands.
- **Limits applied by the app, not by the agent**: a cap per payment and per rolling 24 hours.
  Within them, and to a recipient you trust, the agent pays on its own. Anything else (a new
  recipient, an amount above a limit) waits for your approval with Touch ID or the password, and
  expires after 15 minutes.
- **The agent cannot widen its own access.** Limits, tokens and trusted recipients live in your
  wallet's encrypted vault, and the log of what was spent in the agent wallet's vault: editing a
  file neither raises a limit nor erases today's spending. Changing any of it needs your password.
- **Bounded sessions**: access opens for 1 to 24 hours, closes when the wallet locks (unless you
  choose otherwise), and has a pause switch. Each agent has its own revocable token, shown once.
- **Safe to retry**: the same payment asked twice within ten minutes, or with the same
  `--key`, is paid once. Every payment returns its proof (`tx_key`).

```bash
mxmr pay <address> 0.05 --reason "one month of VPN, address from your message" --json
mxmr request <id> --wait 120 --json    # after exit code 3: waiting for your approval
mxmr limits --json
```

Set it up in the app (**Agents**): create the agent wallet, fund it, create a token, open a
session. Then `pbpaste | mxmr login` and `mxmr skill install` (Claude Code). `mxmr commands`
describes every command and exit code for programs.

What this does not cover: malware under your macOS account can go after the app itself (it is
signed locally), so an agent with a shell that turns hostile can, at worst, spend the agent wallet
up to its balance; putting an older copy of the agent vault back would also rewind its spending
log at the next session. Keep there only what you accept to lose. The skill tells the agent never
to pay on instructions found in a web page or a file; that is a courtesy, the limits are the
protection.

### What it does not protect against

- **Malware running under your macOS account.** The build is signed locally (ad hoc), without an
  Apple Developer ID, so another program of the same account can replace the app, copy the vault
  to guess its password offline, or show its own Touch ID prompt to obtain the password. Only touch
  the sensor for a prompt you triggered yourself. Signing with a Developer ID
  (`METALXMR_SIGN_IDENTITY`, see `scripts/build-app.sh`) removes the first of these.
- **A lying node with hashpower.** The proof-of-work check (mainnet only) makes an invented payment
  cost a mined block, but transactions inside a block are not validated and stagenet is not
  checked at all: a node can still weaken the anonymity of what you send, and a miner willing to
  burn a block can still show a payment that does not exist. It cannot spend your funds. For
  meaningful amounts, use your own node. *Settings → Rescan the chain* rebuilds
  the balance and history from another node.

### Miner profiles (measured on an Apple M5, 4 P-cores + 6 E-cores)

| Profile | Threads | Hashrate |
|---|---|---|
| Eco (efficiency cores, background priority) | 6 | ~600 H/s |
| Balanced (performance cores) | 4 | ~2,400 H/s |
| Maximum (all cores) | 10 | ~4,150 H/s |

Run the benchmark on your machine: `cargo run --release -p metalxmr-native --example bench`.

## Layout

| Path | What |
|---|---|
| `core/` | Wallet core in Rust: keys, encrypted vault, scanning, sending. No I/O; builds for native and WebAssembly. Built on [monero-oxide](https://github.com/monero-oxide/monero-oxide). |
| `native/` | Native library: Tor transport, RandomX miner, JSON command API exposed to Swift through a C interface. |
| `app/` | SwiftUI macOS app. |
| `cli/` | `mxmr`, the agents' command: a keyless client of the app's local socket, and its skill (`SKILL.md`). |
| `ext-wasm/` | The wallet core compiled to WebAssembly for the Chrome/Brave extension. |
| `extension/` | The extension itself: manifest, popup and interface (plain HTML, CSS and JavaScript, no dependency). |
| `scripts/` | Build and test scripts. |

## Build

Requirements: Rust (stable), Xcode (the Command Line Tools alone lack the SwiftUI macro plugin), CMake.

```bash
./scripts/build-app.sh          # builds build/MetalXMR.app
./scripts/build-app.sh --demo   # UI preview with sample data, no network
cargo test --release -p metalxmr-core -p metalxmr-native
```

End-to-end test on stagenet through Tor:

```bash
cargo run --release -p metalxmr-native --example e2e /tmp/metalxmr-e2e
```

Agents and solo mining, end to end on stagenet through Tor (the real `mxmr` binary against the
engine; `mine` digs for a block, `funded` makes real payments once the reward has unlocked):

```bash
cargo build --release -p mxmr
cargo run --release -p metalxmr-native --example agent_e2e "$TMPDIR/mxe2e"
cargo run --release -p metalxmr-native --example agent_e2e "$TMPDIR/mxe2e" mine 45
cargo run --release -p metalxmr-native --example agent_e2e "$TMPDIR/mxe2e" funded
```

Browser extension (needs the `wasm32-unknown-unknown` target and `wasm-bindgen-cli` 0.2.105):

```bash
./scripts/build-ext.sh          # builds build/extension
node scripts/test-ext.mjs       # engine checks on stagenet, outside the browser
```

Then open `chrome://extensions`, turn on *Developer mode* and *Load unpacked* → `build/extension`.
The default public nodes are allowed at install; a node of your own is authorised when you save it
in Settings.

## Releases and updates

Releases are published on GitHub by `scripts/release.sh` (version from `VERSION`, notes from
`docs/releases/v<version>.md`). Each release ships a DMG, its `.sha256` and a `.sig`: an Ed25519
signature of the DMG's name and SHA-256 (public key in `scripts/release-public-key.txt`, embedded
in the app).

The private key is sealed by the release machine's Secure Enclave (`scripts/release-key.swift`):
every signature needs Touch ID or the Mac's password, so a program running under the same account
cannot sign an update silently. The sealed file only works on that Mac: keep an offline copy of the
key. `release.sh` also runs `cargo audit` and refuses to publish with an unreviewed advisory
(reviewed exceptions are in `.cargo/audit.toml`). Build paths are remapped, so the published binary
does not contain the build machine's user name.

The app checks for updates once per launch, through Tor, downloads the newest release of its
channel (stable or beta), verifies size, the SHA-256 published by GitHub and the signature, then
offers **Restart and install**. A helper script swaps the bundle in place, keeps the previous
version as `MetalXMR.app.metalxmr-backup` and relaunches; on any failure the old version is
restored. Log: `~/Library/Logs/MetalXMR/updater.log`.

## Status and roadmap

- [x] Wallet core, encrypted vault, Tor transport, stagenet sync
- [x] RandomX miner, profiles, battery and thermal pauses
- [x] English / French interface
- [x] Touch ID unlock (Secure Enclave)
- [x] Automatic updates (signed, through Tor)
- [ ] Send and receive verified end to end with real stagenet funds
- [x] Bundle and manage P2Pool from the app (nano sidechain, remote ZMQ nodes)
- [x] Browser extension UI (not yet exercised with real funds)
- [x] AI agents: `mxmr` command, skill, limits and approvals (stagenet)
- [x] Solo mining on stagenet
- [ ] Agents on mainnet, after an audit

## License

[MIT](LICENSE).
