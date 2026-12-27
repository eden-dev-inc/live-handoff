#!/usr/bin/env python3
"""Check the shared TLS worker activation decision from a checkout or one archive."""

import argparse
from pathlib import Path
import sys
import tomllib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE.parent))
import anneal


def inputs():
    package = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]
    if (package["name"], package["edition"]) != ("live-handoff", "2024"):
        raise SystemExit("Expected the Live Handoff package (Rust 2024)")
    fork = ROOT / "rustls"
    if (fork / "Cargo.toml").exists():
        raise SystemExit("Expected the embedded library")
    handoff = fork / "src" / "handoff"
    parts = {
        "activation.rs": (handoff / "activation.rs").read_bytes(),
        "channel.rs": (handoff / "channel.rs").read_bytes(),
        "buffers.rs": (handoff / "buffers.rs").read_bytes(),
        "handoff.rs": (fork / "src/handoff.rs").read_bytes(),
        "client/handoff.rs": (fork / "src/client/handoff.rs").read_bytes(),
        "server/handoff.rs": (fork / "src/server/handoff.rs").read_bytes(),
        "profile": (fork / "build.rs").read_bytes(),
        "module": (ROOT / "src/tls.rs").read_bytes(),
        "rustls": (fork / "src/lib.rs").read_bytes(),
        **anneal.proof_files(HERE),
    }
    anneal.check_pins(HERE, parts)
    return {
        "lib.rs": b"mod activation;\n",
        **{name: parts[name] for name in ("activation.rs", "Spec.lean", "Proof.lean", "request.json")},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check-source", action="store_true", help="check the source pins only")
    mode.add_argument("--output", type=Path, help="new directory for inputs, capture and receipt")
    args = parser.parse_args()
    anneal.verify(args.output, inputs, "activation::decide", "2024", [ROOT])


if __name__ == "__main__":
    main()
