# MetalXMR

A native Monero wallet for macOS, with a built-in RandomX miner tuned for Apple Silicon.
Everything goes through Tor, the keys never leave your Mac, and the interface speaks
English and French.

> **Alpha software, not audited.** Use **stagenet** (the default) to try it. Do not put
> meaningful amounts on mainnet yet.

## Features

- **Native SwiftUI app** for macOS 14+, desktop layout, keyboard shortcuts (⌘1–⌘5, ⌘L to lock).
- **Wallet**: create, restore from the standard 25-word phrase (compatible with the official
  wallet), subaddresses, sync, send with fee preview and explicit confirmation.
- **Private by default**: an embedded Tor client ([Arti](https://gitlab.torproject.org/tpo/core/arti))
  carries all traffic. Cleartext connections are refused unless the node is a `.onion` or on
  `localhost`; remote nodes must use TLS.
- **Secure storage**: the wallet is an encrypted vault (Argon2id + XChaCha20-Poly1305, header
  authenticated), written atomically with `0600` permissions and excluded from backups.
- **Touch ID unlock**: the vault password is encrypted with a Secure Enclave key that only your
  fingerprint can use (`biometryCurrentSet`: adding or removing a fingerprint invalidates it).
  Works with a locally signed build, no Apple Developer account needed. Password fallback.
- **Auto-lock** after inactivity, when the display sleeps or the session locks; keys are wiped
  from memory. The secret phrase is hidden from screenshots while displayed.
- **Miner**: RandomX with the ARM64 JIT and hardware AES, full 2 GiB dataset built on all cores,
  pipelined hashing, Stratum client (P2Pool or any pool). Pauses on battery and on thermal pressure.
- **Hardened runtime**: the only entitlement is `allow-jit`, needed by RandomX.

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

## Status and roadmap

- [x] Wallet core, encrypted vault, Tor transport, stagenet sync
- [x] RandomX miner, profiles, battery and thermal pauses
- [x] English / French interface
- [x] Touch ID unlock (Secure Enclave)
- [ ] Send and receive verified end to end with real stagenet funds
- [ ] Bundle and manage P2Pool from the app
- [ ] Browser extension UI

## License

[MIT](LICENSE).
