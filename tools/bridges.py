#!/usr/bin/env python3
"""The bridges every client carries inside: crates/net/bridges.txt, the same ones Tor Browser has.

bridges.py           takes the current list from the Tor Project; every release build starts with this
bridges.py --check   writes nothing and fails if the list is out of date

No network is not an error: the build goes on with the list that is here.
"""
import http.client
import ipaddress
import json
import pathlib
import re
import sys
import urllib.request

URL = "https://bridges.torproject.org/moat/circumvention/builtin"
FILE = pathlib.Path(__file__).resolve().parent.parent / "crates/net/bridges.txt"
HEAD = "# Built-in bridges of the Tor Project. Written by tools/bridges.py, do not edit.\n"
# A line goes into the program, so only what is known to be a bridge passes. `meek` has no
# fingerprint of its bridge, and `arti` does not connect to a relay it cannot check.
KINDS = {
    "obfs4": re.compile(r"obfs4 [\d.]+:\d+ [0-9A-F]{40} cert=[A-Za-z0-9+/]{70} iat-mode=[012]"),
    "snowflake": re.compile(r"snowflake [\d.]+:\d+ [0-9A-F]{40}(?: (?:fingerprint|url|fronts?|ice|utls-imitate)=[!#-<>-\[\]-~]+)+", re.A),
}
MOST = 32  # of a kind


def real(line):
    """One line `arti` cannot read would spoil the whole group."""
    kind, place = line.split()[:2]
    address, port = place.split(":")
    try:
        # Snowflake has no address of its own and names one that is nobody's.
        ours = ipaddress.IPv4Address(address).is_global or kind == "snowflake"
        return ours and 0 < int(port) < 65536
    except ValueError:
        return False


def pick(answer):
    """The answer repeats bridges and shuffles them; the file must change only when they do."""
    out = []
    for kind, form in KINDS.items():
        lines = sorted({line for line in answer.get(kind, []) if form.fullmatch(line) and len(line) <= 1024 and real(line)})
        out += lines[:MOST]
    if not out:
        raise ValueError("no bridges in the answer")
    return HEAD + "".join(line + "\n" for line in out)


def main():
    try:
        with urllib.request.urlopen(URL, timeout=20) as reply:
            new = pick(json.loads(reply.read(1 << 20)))
    except (OSError, http.client.HTTPException, ValueError, AttributeError, TypeError) as error:
        print(f"bridges.py: the list stays as it is: {error}", file=sys.stderr)
        sys.exit("--check" in sys.argv)
    if new == FILE.read_text():
        print("bridges are up to date")
    elif "--check" in sys.argv:
        sys.exit("bridges are out of date: run tools/bridges.py")
    else:
        draft = FILE.with_suffix(".new")
        draft.write_text(new)
        draft.replace(FILE)
        print(f"{FILE}: {new.count(chr(10)) - 1} bridges, commit the file")


if __name__ == "__main__":
    good = "obfs4 9.9.9.9:1 " + "A" * 40 + " cert=" + "b" * 70 + " iat-mode=0"
    bad = [good + "\nsnowflake", good.replace("9.9.9.9", "999.9.9.9"), good.replace("9.9.9.9", "0.0.0.0"), good.replace(":1 ", ":70000 "), "x"]
    snow = "snowflake 192.0.2.3:80 " + "A" * 40 + " url=https://a.example/ ice=stun:b.example:3478"
    assert pick({"obfs4": [good, good, *bad], "snowflake": [snow, snow + " odd=1", snow + '"'], "meek": ["y"]}) == HEAD + good + "\n" + snow + "\n"
    main()
