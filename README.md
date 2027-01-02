<div align="center">

<img src="docs/img/icon.svg" width="88" alt="">

# Pwnger Core

**The protocol, the encryption and the network of the Pwnger messenger, in Rust.**

[![CI](https://github.com/Pwnger/core/actions/workflows/ci.yml/badge.svg)](https://github.com/Pwnger/core/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2FPwnger%2Fcore%2Fmain%2Frust-toolchain.toml&query=%24.toolchain.channel&label=rust&color=b7410e)](rust-toolchain.toml)
[![AGPL-3.0](https://img.shields.io/badge/licence-AGPL--3.0-0e5a52)](LICENSE)

**English** | [Русский](README.ru.md)

[Architecture](docs/architecture.md) · [Specification](docs/specification.md) · [Comparison](docs/comparison.md) · [Benchmark](docs/benchmark.md) · [Limits](docs/limits.md) · [Privacy policy](PRIVACY.md)

</div>

---

> [!IMPORTANT]
> There has been no external security audit. Do not rely on Pwnger where a mistake can cost somebody their safety.

## What it is

Pwnger is a private messenger without servers of its own. Every person's device is a service in the Tor network, and messages go straight from one to the other; a mailbox can take them in instead. Without the internet they go over Wi-Fi and Bluetooth, through people nearby. An identity is made on the device from 24 words: no phone number, no email.

This repository holds everything the clients share. They contain only the interface.

```mermaid
flowchart LR
    A[Your device] -->|both online| T((Tor)) --> B[Their device]
    A -->|they are offline| M[(Mailbox<br/>optional)] --> B
    A -.->|no internet| N[People nearby<br/>Wi-Fi, Bluetooth] -.-> B
```

## Highlights

- **Hybrid encryption.** ML-KEM-1024 and ML-DSA-87 together with P-384, AES-256-GCM and SHA-384. Keys are renewed as the conversation goes on.
- **Only Tor.** The client is [arti](https://gitlab.torproject.org/tpo/core/arti), built in. It writes no state to the disk: only the chosen entry relays are kept, in the encrypted database. It knows a few bridges for blocked networks, and you can add your own.
- **No accounts and no servers of the project.** Nobody holds a list of who talks to whom; what can still be guessed from the time of traffic is in [Limits](docs/limits.md). A mailbox for the time you are offline is optional and runs on a Linux computer of yours.
- **Works without the internet.** Messages pass through other people's phones, which cannot read them but do see the address each one goes to.
- **Text, voice, photos, video, files up to 256 MB, places, stories, checklists, stickers and sets of them, groups up to 64 people, channels with views and reactions.**
- **Blocking a person, in common groups too.**
- **Translation on the device.** Messages in 59 languages are translated by the models of Firefox Translations. Nothing leaves the device; the files of a language are downloaded when you ask for it, through Tor or directly, as you choose.
- **View once, disappearing messages, hidden chats, a duress password, an encrypted backup.**

## Clients

| Platform | Repository | Interface |
|---|---|---|
| Android 10+ | [android-client](https://github.com/Pwnger/android-client) | Kotlin, Jetpack Compose |
| Linux | [linux-client](https://github.com/Pwnger/linux-client) | Rust, GTK 4 and a console |
| Windows 10 1809+, beta | [windows-client](https://github.com/Pwnger/windows-client) | Rust, GTK 4 |
| macOS 15+, Apple silicon, beta | [macos-client](https://github.com/Pwnger/macos-client) | Rust, GTK 4 |
| iOS, in work | [ios-client](https://github.com/Pwnger/ios-client) | Swift |

## Build and test

Needs Linux, rustup (it installs the right Rust by itself), CMake, a C compiler, libclang and the D-Bus headers.

```sh
git clone https://github.com/Pwnger/core && cd core
cargo test --workspace
```

| Directory | What is inside |
|---|---|
| `crates/net` | Tor, the mailbox protocol, formats, cryptography |
| `crates/core` | identity, conversations, groups, stories, the encrypted database |
| `crates/guard` | the main keys kept out of swap and dumps, the process closed to other programs |
| `crates/bluetooth` | exchange over Bluetooth on Linux |
| `crates/translate` | translation of messages on the device |
| `crates/words` | translations of the Rust programs |
| `crates/bridge` | the interface for Kotlin and Swift, made by UniFFI |
| `crates/mailbox` | the mailbox program ([guide](docs/mailbox.md)) |
| `fuzz` | fuzzing of every parser of untrusted data |

## Documentation

| | |
|---|---|
| [Architecture](docs/architecture.md) | how it works, in pictures |
| [Specification](docs/specification.md) | the protocol byte by byte, the threat model |
| [Test vectors](docs/vectors/protocol-v2.json) | for implementations in other languages |
| [Comparison](docs/comparison.md) | Tox, Briar, Session, Knit, Signal, WhatsApp |
| [Benchmark](docs/benchmark.md) | speed, memory, traffic |
| [Limits](docs/limits.md) | what Pwnger does not protect from |
| [Mailbox](docs/mailbox.md) | how to run your own |
| [Translation](docs/translation.md) | how to add a language |

## Security

Report a vulnerability in private: [SECURITY.md](SECURITY.md).

## Licence

[GNU AGPL 3.0](LICENSE) with an [additional permission](LICENSE-APP-STORE.md) for the publisher to distribute the program in the App Store. `vendor/` holds crates of the Tor Project with the changes from `patches/`, under MIT or Apache 2.0. Countries of Tor relays come from the [IPFire Location](https://www.ipfire.org/location) database, CC BY-SA 4.0.
