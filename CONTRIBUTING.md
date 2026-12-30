# Contributing

Open an issue before a large change. Small fixes can go straight into a pull request.

Checked for every pull request:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p msgr-bridge --features testnet
cargo deny check
python3 tools/docs.py          # the English and the Russian documents match
```

Run it yourself before a large change: `python3 tools/coverage.py` wants 90 % of the lines of every crate except the bridge, which the Android client measures. It needs the Tor network.

- Data from the network is hostile: no `unwrap`, no indexing, sizes are limited before memory is taken.
- A new parser gets a fuzz target, a fixed bug gets a test.
- Primitives come from reviewed libraries only.
- A change of the protocol changes the [specification](docs/specification.md) and the test vectors in the same pull request.

Contributions are accepted under the [AGPL-3.0](LICENSE).
