# Security

There has been no external audit. The [limits](docs/limits.md) are known and need no report.

## Report a vulnerability

Use [private reporting](https://github.com/Pwnger/core/security/advisories/new) on GitHub, for every repository of Pwnger, or write to abuse-pwnger@pwn-all.com. Please do not open a public issue before there is a fix.

Say what an attacker needs, what they get, and how to repeat it. A test or a few lines of code help most.

## Supported versions

Only the latest release gets fixes.

## Scope

- the protocol and the encryption, the parsing of data from the network and from links, QR codes and files;
- leaks of messages, contacts, keys, network addresses or the time of activity beyond what the [specification](docs/specification.md) says;
- access to the data on a locked device.
