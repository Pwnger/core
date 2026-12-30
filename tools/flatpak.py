"""Sources of all crates for flatpak-builder, which builds without the network.

    python3 core/tools/flatpak.py > cargo-sources.json

Run it in the repository of the program and put the file next to the manifest. Addresses and checksums come from Cargo.lock."""
import json
import tomllib

sources = []
for crate in tomllib.load(open("Cargo.lock", "rb"))["package"]:
    # Our own crates and the patched ones in vendor/ are part of the code.
    if "checksum" not in crate:
        assert "source" not in crate, f"not from crates.io: {crate['name']}"
        continue
    name, version, checksum = crate["name"], crate["version"], crate["checksum"]
    folder = f"cargo/vendor/{name}-{version}"
    sources += [
        {"type": "archive", "archive-type": "tar-gzip", "sha256": checksum, "dest": folder,
         "url": f"https://static.crates.io/crates/{name}/{name}-{version}.crate"},
        {"type": "inline", "dest": folder, "dest-filename": ".cargo-checksum.json",
         "contents": json.dumps({"package": checksum, "files": {}})},
    ]
sources.append({
    "type": "inline", "dest": "cargo", "dest-filename": "config.toml",
    "contents": '[source.crates-io]\nreplace-with = "vendored"\n[source.vendored]\ndirectory = "cargo/vendor"\n'})
print(json.dumps(sources, indent=1))
