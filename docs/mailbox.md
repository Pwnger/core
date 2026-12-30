# Mailbox

**English** | [Русский](mailbox.ru.md)

A small program that keeps encrypted messages while their recipient is away. It is for those who are rarely online: phones, and people whose contacts live in another time zone. Without a mailbox both people have to be online together now and then, or to meet nearby.

> [!IMPORTANT]
> There has been no external security audit.

- Works in the Tor network through `arti`. No domain, open port or public address: a home computer or a Raspberry Pi behind a router is enough.
- Mail, keys and Tor state stay in memory. Nothing is written to disk, the secret is entered at start.
- Does not know who writes or what. Sees the numbers of writers, the time and the size.
- A restart erases the mail. Senders keep their messages for 14 days and send them again when they are online; what is not sent again in that time is lost.

## Run

Needs Linux, rustup (it installs the right Rust by itself), CMake and a C compiler.

```sh
git clone https://github.com/Pwnger/core && cd core
cargo build --release -p pwnger-mailbox
./target/release/pwnger-mailbox new    # the secret: write it down on paper
./target/release/pwnger-mailbox run    # asks for the secret and goes online
./target/release/pwnger-mailbox link   # a link and a QR code for one person
```

Paste the link in the messenger: Connection → Bridges, mailbox and countries, or `/mailbox <link>` in the console. Every person gets their own link. `run` and `link` may work on different machines: everything is derived from the secret.

| Option | Default | Meaning |
|---|---|---|
| `run --megabytes` | 512 | memory for the mail of all owners |
| `link --megabytes` | 50 | space for one owner |
| `link --days` | 365 | how many days the link works |

The language comes from `LC_ALL`, `LC_MESSAGES` or `LANG`.

## A systemd service

`crates/mailbox/pwnger-mailbox.service` starts the program after every boot. The secret is stored encrypted with a key of this machine:

```sh
sudo install -m 755 target/release/pwnger-mailbox /usr/local/bin/
./target/release/pwnger-mailbox new | tee /dev/tty | sudo systemd-creds encrypt --name=secret - /etc/pwnger-mailbox.secret
sudo install -m 644 crates/mailbox/pwnger-mailbox.service /etc/systemd/system/
sudo systemctl enable --now pwnger-mailbox
```

The price is a secret on disk, even if encrypted. To avoid it, start `run` by hand.

## Good to know

- **Swap.** Memory can reach the disk through it. Turn it off with `swapoff -a` or encrypt it. The service does not use swap.
- **A single link cannot be revoked.** It works until its date. If it leaks, a stranger can see how many messages arrive and erase them, but cannot read them. The way out is a new secret and new links.
- **A removed contact** can no longer write here: with its next visit the messenger tells the mailbox their number, the last 256 of them. Somebody who still shares a group with you stays allowed until you leave the group.
- One writer takes at most a quarter of the owner's space. Messages are kept for 14 days.
- Stories lie here as one encrypted copy for a day at most and take no more than 3/8 of the owner's space.
