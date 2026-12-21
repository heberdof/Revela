#!/usr/bin/env python3
"""Writes flatpak/cargo-sources.json from Cargo.lock: every crate Revela builds, as a source flatpak-builder
downloads and checks, so the Flatpak compiles with no network. Run it after Cargo.lock changes.

Usage: flatpak/cargo-fontes.py   (from Revela's folder)
"""
import json
import os
import sys
import tomllib

HERE = os.path.dirname(os.path.abspath(__file__))
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
# cargo reads this as $CARGO_HOME/config: the crates come from the folder, never from the network
CONFIG = '[source.vendored-sources]\ndirectory = "cargo/vendor"\n\n[source.crates-io]\nreplace-with = "vendored-sources"\n'


def sources(lock):
    out = []
    for p in lock["package"]:
        if "source" not in p:
            continue  # Revela's own crates, in the source folder
        if p["source"] != CRATES_IO or "checksum" not in p:
            sys.exit(f"not a crates.io crate with a checksum: {p['name']} {p['version']}")
        name, version, sha = p["name"], p["version"], p["checksum"]
        dest = f"cargo/vendor/{name}-{version}"
        out.append({"type": "archive", "archive-type": "tar-gzip",
                    "url": f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
                    "sha256": sha, "dest": dest})
        out.append({"type": "inline", "contents": json.dumps({"package": sha, "files": {}}),
                    "dest": dest, "dest-filename": ".cargo-checksum.json"})
    out.append({"type": "inline", "contents": CONFIG, "dest": "cargo", "dest-filename": "config"})
    return out


if __name__ == "__main__":
    with open(os.path.join(HERE, "..", "Cargo.lock"), "rb") as f:
        lock = tomllib.load(f)
    result = sources(lock)
    dests = [s["dest"] for s in result if s["type"] == "archive"]
    assert len(dests) == len(set(dests)), "two crates in the same folder"
    with open(os.path.join(HERE, "cargo-sources.json"), "w") as f:
        json.dump(result, f, indent=1)
        f.write("\n")
    print(len(dests), "crates")
