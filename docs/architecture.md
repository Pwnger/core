# Architecture

**English** | [Русский](architecture.ru.md)

![How a message travels](img/protocol.svg)

## Parts

```mermaid
flowchart TB
    subgraph clients [Clients]
        AN[Android<br/>Kotlin] --- BR[UniFFI bridge]
        AP[iOS, planned<br/>Swift] --- BR
        LG[Linux, Windows, macOS<br/>Rust, GTK 4]
        LC[Console<br/>Rust]
    end
    BR --> CO
    LG --> CO
    LC --> CO
    subgraph core [This repository]
        CO[msgr-core<br/>identity, conversations, files,<br/>groups, stories, database]
        CO --> NE[msgr-net<br/>Tor, requests, cryptography]
        BL[msgr-bluetooth<br/>Linux] --> CO
        MB[mailbox program] --> NE
    end
    NE --> TOR((Tor, by arti))
```

The core does not depend on a platform or an interface. A client passes the password and the folder in and gets events out.

## Identity

```mermaid
flowchart LR
    W[24 words] -->|HKDF-SHA-512| S1[ML-DSA-87 key<br/>signatures]
    W --> S2[P-384 key<br/>signatures]
    W --> S3[Tor addresses<br/>new ones in time]
    S1 --> F[Fingerprint]
    S2 --> F
```

The words are created on the device. The same words give the same identity on another device. The safety code of two people is made from both fingerprints.

## First contact

```mermaid
sequenceDiagram
    participant A as Anna
    participant B as Boris
    A->>B: Link or QR code with a one-time secret and Anna's fingerprint
    A->>B: Anna's public keys, signed, they must match the fingerprint
    B->>A: Boris's public keys, signed, sealed for the link
    A->>B: Second half of the key exchange
    B->>A: First message: both hold the same keys
    Note over A,B: ML-KEM-1024 in both directions together with P-384
```

A link works once. Whoever has it first becomes the contact, so the safety code is what proves the person. When an invitation is scanned from the other screen, both are verified if the scan takes no more than about two minutes and the answer comes within ten. Without the mark of a verified contact on either side, compare the codes.

## A message

```mermaid
flowchart LR
    T[Text] --> R[Ratchet<br/>a key per message] --> E[Envelope<br/>2768 bytes] --> Q{Is the contact<br/>online?}
    Q -->|yes| D[Their Tor service]
    Q -->|no| W[Waits in the sender's<br/>database, up to 14 days]
    Q -->|no, and there is a mailbox| M[Mailbox]
```

- Every message has its own key. ML-KEM and ECDH keys are renewed during the conversation, so a stolen key opens neither the past nor, after a renewal, the future.
- All envelopes have the same size. Files are cut into equal encrypted pieces.
- A message counts as delivered when the other side has written it to its database and confirmed it.

## Who sees what

| | Content | Who writes to whom | IP address on the internet | Time of traffic |
|---|---|---|---|---|
| Internet provider | no | no | sees that Tor is used | yes |
| First Tor node or bridge | no | no | yes | yes |
| Other Tor nodes | no | no | no | partly |
| Mailbox | no | numbers of writers, not who they are | no | yes |
| Person nearby who passes a message on | no | the address it goes to; with a service a mark of the queue, with a mailbox the number of the writer | no, but over Wi-Fi the local one | yes |
| Contact | their own conversation | their own conversation | no | when you are online |

## Without the internet

Devices nearby exchange sealed messages over Bluetooth, a common Wi-Fi or Wi-Fi Direct groups. A device keeps other people's messages for up to 7 days and passes them on. A device with the internet can send them to Tor, if its owner allowed it. An exchange by file works with no radio at all.

## On the device

```mermaid
flowchart LR
    P[Password] -->|Argon2id, 64 MiB| K[Key of the database]
    K --> DB[(Database<br/>every record AES-256-GCM)]
    H[Password of a hidden chat] --> HC[Shows the chat until the app is left]
    D[Duress password] --> X[Destroys the key,<br/>opens an empty app]
```

Next to the database lie the keys of files that open once, encrypted too, and the settings of the program: its look, the lock, the notifications. The settings are not encrypted and hold no names or messages. On Android, with the fingerprint turned on, the password lies there too, under a key of the system's Keystore that only the fingerprint opens. The entry relays of Tor are kept in the database. The rest of the Tor state, the keys and open files are in memory only.
