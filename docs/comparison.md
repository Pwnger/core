# Comparison

**English** | [Русский](comparison.ru.md)

Pwnger next to Tox, Briar, Session, Knit, Signal and WhatsApp. Facts only, from the documents and code of each project, December 2026. "Not found" does not mean "there is none". Sources are at the end.

Maturity is not in the tables: the others have years of use behind them, Pwnger has none.

## At a glance

| | Pwnger | Tox | Briar | Session | Knit | Signal | WhatsApp |
|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| No phone number | ✅ | ✅ | ✅ | ✅ | ✅ | ❌ ¹ | ❌ |
| No central servers | ✅ | ✅ | ✅ | ✅ | ✅ | ❌ | ❌ |
| End-to-end by default, groups too | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Post-quantum key exchange | ✅ | ❌ | ❌ | ❌ | ❌ ² | ✅ | 🟡 ³ |
| Past stays closed after a key theft | ✅ | ✅ | ✅ | ❌ | ✅ | ✅ | ✅ |
| Hides the IP address from the other person | ✅ | ❌ | ✅ | ✅ ⁴ | 🟡 ⁴ | 🟡 ⁴ | 🟡 ⁴ |
| Nobody learns who talks to whom | ✅ ⁵ | 🟡 | ✅ | 🟡 | ❌ | 🟡 | ❌ |
| Works without the internet | ✅ | 🟡 ⁶ | ✅ | ❌ | ✅ | ❌ | ❌ |
| Passes messages through strangers' phones | ✅ | ❌ | ❌ | ❌ | ✅ | ❌ | ❌ |
| Delivery while you are offline | 🟡 ⁷ | ❌ | 🟡 ⁷ | ✅ | 🟡 | ✅ | ✅ |
| Calls | ❌ | ✅ | ❌ | 🟡 | 🟡 ⁸ | ✅ | ✅ |
| Several devices | ❌ | ❌ | ❌ | ✅ | ❌ | ✅ | ✅ |
| Open source | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ❌ |
| External audit published | ❌ | ❌ | ✅ | ✅ | ❌ | 🟡 ⁹ | 🟡 ⁹ |

¹ Without a number only in a paid Android beta. ² Written, but off in releases. ³ Being rolled out for direct chats since December 2026. ⁴ Except in direct calls; an internet relay of Knit sees the address. ⁵ An optional mailbox sees numbers of writers, not who they are. ⁶ In a shared local network only. ⁷ The message waits at the sender, or in a mailbox of your own. ⁸ Voice for two; a group talks like over a walkie-talkie. ⁹ Parts of it: the protocol and the key directory of Signal, the backups, contacts and key directory of WhatsApp.

## Protection

| | Pwnger | Tox | Briar | Session | Knit | Signal | WhatsApp |
|---|---|---|---|---|---|---|---|
| Encryption | hybrid handshake and ratchet of its own | NaCl | a protocol of its own | a protocol of its own; open communities are not encrypted | like X3DH, a ratchet by epochs | PQXDH, Triple Ratchet | Signal protocol; channels are not encrypted |
| Quantum computer | handshake, key renewal, signatures; Tor itself is not protected | no | no | in development | written, off | handshake, key renewal | direct chats, rolling out |
| Recovery after a key theft | yes, if the exchange goes on without the thief | no: the thief can pose as others | no | no | session keys by epochs | yes | direct chats |
| Verifying a person | code; an invitation scanned in person verifies both | the number is the key | QR in person | compare the number | number and QR | code, automatic | code, automatic |
| Who sees the IP address | the first Tor node or the bridge | friends, open groups | the first Tor node | the first node; the other person in a call | nobody in the mesh; the relay server; the other person in a call | the server; the other person in a direct call | the server; the other person in a direct call |
| Who learns who talks to whom | nobody from the messages; somebody who watches both ends of Tor can guess by time; a mailbox sees numbers | DHT nodes, partly | nobody | a node sees the recipient's number | phones that pass messages on | the server knows the recipient, the sender is hidden | the company |
| Against blocking | Tor bridges built in and your own | proxy, relaying over TCP | Tor bridges built in | not found | a relay server of your own | domain fronting, proxies | proxy |
| Database on the device | always under a password | password optional | always under a password | key in the system | key in the system | key in the system | little information found |

## Without the internet

| | Pwnger | Tox | Briar | Knit |
|---|---|---|---|---|
| Connects by | Bluetooth, shared Wi-Fi, Wi-Fi Direct groups, a file | a shared network | Bluetooth, Wi-Fi, memory cards | Wi-Fi Aware, Bluetooth, optionally LoRa |
| Through other people's phones | yes, no hop limit | no | only members of the same group or blog | yes, up to 8 hops |
| Keeps other people's messages | 7 days | no | no | a day |
| What the one who passes it on sees | a sealed message, the address it goes to and a mark of the queue or the number of the writer | — | — | who writes to whom |
| Sends through somebody else's internet | yes, with the owner's consent | no | no | through relay servers |

Session, Signal and WhatsApp do not work without the internet.

## Features

| | Pwnger | Tox | Briar | Session | Knit | Signal | WhatsApp |
|---|---|---|---|---|---|---|---|
| Calls | no | voice, video, voice groups | no | for two, beta | voice for two, walkie-talkie for groups | groups up to 75 | up to 32 |
| Groups | up to 64 | with roles | yes, the creator invites | up to 100 | yes | up to 1000 | up to 1024 |
| Channels | yes | no | blogs, forums | open communities | a room nearby | no | yes |
| Attachments | voice, photos, video, files up to 256 MB | files without a limit while both are online | photos | up to 10 MB | up to 8 MB, directly up to 8 GB | up to 100 MB | up to 2 GB |
| Stories | yes | no | no | no | not found | yes | yes |
| Disappearing messages | yes | not found | 7 days | yes | not found | yes | yes |
| Message editing | no | not found | no | not found | being made | yes | yes |
| Backup | 24 words and an encrypted file | profile file | no | phrase: identity, recent contacts | file and key | cloud or device, encrypted | cloud, encryption optional |
| A message waits | 14 days at the sender or in your mailbox | until both are online | until both are online, or in your mailbox | 14 days | a day on phones nearby | up to 45 days | 30 days |
| Platforms | Android, Linux, Windows, macOS; iOS is in work | Android, 3 desktops | Android, desktop in beta | phones, 3 desktops | Android, iPhone | phones, 3 desktops | phones, Windows, macOS, browser |
| Licence | AGPL 3.0 | GPL 3.0 | GPL 3.0 | GPL 3.0 | GPL 3.0 | AGPL 3.0 | proprietary |

## Sources

- **Tox:** [c-toxcore](https://github.com/TokTok/c-toxcore/blob/master/README.md), [protocol](https://toktok.ltd/spec.html), [questions](https://tox.chat/faq.html), [key theft](https://github.com/TokTok/c-toxcore/issues/426).
- **Briar:** [how it works](https://briarproject.org/how-it-works/), [manual](https://briarproject.org/manual/), [maintenance mode](https://briarproject.org/news/2026-maintenance-mode/), [Mailbox](https://briarproject.org/download-briar-mailbox/), [images and disappearing messages](https://briarproject.org/news/2021-briar-1.3-released/), audits [2017](https://briarproject.org/news/2017-beta-released-security-audit/) and [2023](https://opentech.fund/wp-content/uploads/2024/06/report_briar-android.pdf).
- **Session:** [questions](https://getsession.org/faq), [protocol v2](https://getsession.org/blog/session-protocol-v2-update), [communities](https://sessionapp.zendesk.com/hc/en-us/articles/4439201907225-What-are-Communities), [node code](https://github.com/session-foundation/session-storage-server), [audit](https://blog.quarkslab.com/audit-of-session-secure-messaging-application.html).
- **Knit:** [description](https://github.com/getknit/knit/blob/main/README.md), [security](https://github.com/getknit/knit/blob/main/SECURITY.md), [changes](https://github.com/getknit/knit/blob/main/CHANGELOG.md), [storage times](https://github.com/getknit/knit/blob/main/app/src/main/java/app/getknit/knit/data/forward/ForwardRepository.kt), [hops](https://github.com/getknit/knit/blob/main/app/src/main/java/app/getknit/knit/mesh/protocol/Wire.kt), [iPhone](https://github.com/getknit/knit-ios).
- **Signal:** [PQXDH](https://signal.org/docs/specifications/pqxdh/), [Triple Ratchet](https://signal.org/blog/spqr/), [sealed sender](https://signal.org/blog/sealed-sender/), [no number, beta](https://www.privacyguides.org/news/2026/09/16/signal-enables-phone-number-less-registration-in-beta/), [backups](https://signal.org/blog/backup-improvements/), [key verification](https://signal.org/blog/automatic-key-verification/), [devices](https://signal.org/blog/a-synchronized-start-for-linked-devices/), [groups](https://support.signal.org/hc/en-us/articles/360007319331-Group-chats), [calls](https://signal.org/blog/call-links/).
- **WhatsApp:** [security whitepaper](https://www.whatsapp.com/security/WhatsApp-Security-Whitepaper.pdf), [post-quantum protection](https://engineering.fb.com/2026/12/21/security/accelerating-metas-migration-to-post-quantum-cryptography/), [policy](https://www.whatsapp.com/legal/privacy-policy), [channels](https://faq.whatsapp.com/290544379966533/), [calls](https://engineering.fb.com/2023/11/08/security/whatsapp-calls-enhancing-security/), [backups](https://engineering.fb.com/2021/09/10/security/whatsapp-e2ee-backups/), [files](https://blog.whatsapp.com/reactions-2gb-file-sharing-512-groups), [groups](https://faq.whatsapp.com/3242937609289432/), [group calls](https://faq.whatsapp.com/1148204430154253), audits of [backups](https://www.nccgroup.com/research/public-report-whatsapp-end-to-end-encrypted-backups-security-assessment/) and of the [key directory](https://www.nccgroup.com/research/public-report-whatsapp-auditable-key-directory-akd-implementation-review/).
- **Pwnger:** [specification](specification.md), [benchmark](benchmark.md), [limits](limits.md).
