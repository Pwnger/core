# Contributing

A change is taken only after the publisher has agreed to it: open an issue and wait for the answer before you write the code. This goes for small fixes too.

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

Whoever sends a change gives it under the [AGPL-3.0](LICENSE) and gives the publisher the same [additional permission](LICENSE-APP-STORE.md) for it. Without that the change could not go into the App Store.
