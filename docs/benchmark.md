# Benchmark

[Русский](benchmark.ru.md)

The real Tor network, 30 December 2026, version 0.1.2. Tor is run by volunteers, and its speed changes from hour to hour: this is one day, not a promise.

## The client

Two console clients and a mailbox on one server. Every message goes through the relays of Tor and back to the same machine. Hardware: 1 virtual core of AMD EPYC 9355P, 4 GB of memory, Fedora 45.

| Step | Seconds |
|---|---|
| From the start to being online | 6.7 and 7.2 |
| Getting acquainted by a link | 14.8 and 15.5 |
| A message, half of them faster | 1.0 |
| A message, 95 of 100 faster | 3.9 |
| A message, the slowest of 80 | 5.5 |
| Delivery receipt, half of them faster | 1.8 |
| Photo, from a PNG of 1.5 MB | 24.3 |
| 100 messages in a row | 18.2 |
| 1,000 messages in a row | 150.9 |
| Message and the first part of a photo into the mailbox | 18.1 |
| The message from the mailbox, after coming online | 9.3 |
| The photo from the mailbox, after coming online | 22.0 |

| Load | Who | Processor, s | Received, MB | Sent, MB | Memory, MB |
|---|---|---|---|---|---|
| 100 messages in a row | sender | 0.36 | 0.49 | 0.43 | 35 |
| 100 messages in a row | recipient | 0.22 | 0.44 | 0.49 | 31 |
| 1,000 messages in a row | sender | 10.99 | 4.75 | 4.29 | 39 |
| 1,000 messages in a row | recipient | 4.98 | 4.38 | 4.76 | 34 |
| 10 minutes of silence | first client | 0.45 | 0.15 | 0.13 | 39 |
| 10 minutes of silence | second client | 0.49 | 0.15 | 0.14 | 35 |
| 10 minutes of silence | mailbox | 0.52 | 0.14 | 0.13 | 26 |

Silence costs the console about 1.7 MB an hour, the cover traffic of Tor included: on a computer it is always on. The memory includes the whole state of Tor.

## The mailbox

One mailbox, its owners and the writers on another machine, a poll of every owner open all the time, messages at random moments. Hardware of the mailbox: 2 virtual cores of AMD EPYC 9354P, 8 GB of memory, Debian 13.

| Owners | Messages | Not sent | Half are faster, s | 95 of 100 are faster, s | Processor, % of a core | Memory, MB | Received, kbit/s | Sent, kbit/s |
|---|---|---|---|---|---|---|---|---|
| 0 | 0 | 0 | — | — | — | 31 | — | — |
| 40 | 319 | 2 | 1.3–1.7 | 4.7–22.3 | 0.8 | 35 | 176 | 198 |
| 200 | 1,223 | 4 | 1.2–1.9 | 5.0–15.3 | 1.5 | 66 | 343 | 370 |

Every program served 8 owners; the times run from the best program to the worst. In one of the 25 programs more than 5 of 100 messages did not leave at once. A messenger repeats such a message, the load program does not.

## Repeat it

Needs Linux with systemd, root and a built [console](https://github.com/Pwnger/linux-client) next to this repository.

```sh
cargo build --release -p pwnger-mailbox
python3 tools/live.py target/release/pwnger-mailbox --texts 40 --burst 100 1000 --idle 600
# the mailbox: one link per line, 8 owners, 0.5 messages a second, 120 seconds
cargo run --release -p pwnger-mailbox --example load 8 0.5 120 < links.txt
```

## Not measured

The window, large groups and channels, a phone and its battery, a mobile network, a whole day of work.
