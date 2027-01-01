#!/bin/bash
# All fuzzers in turn, four at once: tools/fuzz.sh [seconds per target]. Exit code 1 means an error was found.
cd "$(dirname "$0")/../fuzz" || exit 1
seconds=${1:-45}
export MSGR_MODELS=$PWD/../target/models
python3 ../tools/mirror.py --take en en "$MSGR_MODELS" || exit 1
cargo +nightly run --release --quiet --bin seeds || exit 1
cargo +nightly fuzz build || exit 1
run() {
    log=$(cargo +nightly fuzz run "$1" -- -max_total_time="$2" -max_len=20000 -timeout=20 -rss_limit_mb=3000 2>&1)
    code=$?
    echo "$1: exit $code, $(grep -o 'Done [0-9]* runs' <<< "$log"), $(grep -o 'cov: [0-9]*' <<< "$log" | tail -1)"
    [ $code = 0 ] || { tail -40 <<< "$log"; return 1; }
}
export -f run
grep -A1 '^\[\[bin\]\]' Cargo.toml | sed -n 's/^name = "\(.*\)"/\1/p' | grep -v '^seeds$' |
    xargs -P4 -I{} bash -c 'run "$@"' _ {} "$seconds"
