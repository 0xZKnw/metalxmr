# MetalXMR

A native Monero wallet for macOS, with a built-in RandomX miner tuned for Apple Silicon.
Payments, mining and updates go through Tor, the keys never leave your Mac, and the interface speaks
English and French.

> **Alpha software, not audited.** Use **stagenet** (the default) to try it. Do not put
> meaningful amounts on mainnet yet.

## Features

- **Native SwiftUI app** for macOS 14+, desktop layout, keyboard shortcuts (⌘1–⌘5, ⌘L to lock).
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
- **Hardened runtime**: the only entitlement is `allow-jit`, needed by RandomX.

### What it does not protect against

- **Malware running under your macOS account.** The build is signed locally (ad hoc), without an
  Apple Developer ID, so another program of the same account can replace the app, copy the vault
  to guess its password offline, or show its own Touch ID prompt to obtain the password. Only touch
  the sensor for a prompt you triggered yourself. Signing with a Developer ID
  (`METALXMR_SIGN_IDENTITY`, see `scripts/build-app.sh`) removes the first of these.
- **A lying node.** Blocks are not verified (no proof-of-work check), so a public node can show an
  incoming payment that does not exist or weaken the anonymity of what you send. It cannot spend
  your funds. For meaningful amounts, use your own node. *Settings → Rescan the chain* rebuilds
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
| `ext-wasm/` | The wallet core compiled to WebAssembly for a future Chrome/Brave extension (engine works and is tested; no UI yet). |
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
- [ ] Browser extension UI

## License

[MIT](LICENSE).
