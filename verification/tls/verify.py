#!/usr/bin/env python3
"""Check the shared TLS worker activation decision from Git or both archives."""

import argparse
from pathlib import Path
import sys
import tomllib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE.parent))
import anneal


def inputs(fork):
    # Pin the driver, both callers and the release and installation boundaries
    # for review. Only the pure activation module is compiled by Anneal.
    package = tomllib.loads((fork / "Cargo.toml").read_text())["package"]
    if (package["name"], package["version"], package["edition"]) != (
        "live-handoff-rustls", "0.1.2", "2021"
    ):
        raise SystemExit("Expected live-handoff-rustls 0.1.2 (Rust 2021)")
    handoff = fork / "src" / "handoff"
    parts = {
        "activation.rs": (handoff / "activation.rs").read_bytes(),
        "channel.rs": (handoff / "channel.rs").read_bytes(),
        "buffers.rs": (handoff / "buffers.rs").read_bytes(),
        "handoff.rs": (fork / "src/handoff.rs").read_bytes(),
        "client/handoff.rs": (fork / "src/client/handoff.rs").read_bytes(),
        "server/handoff.rs": (fork / "src/server/handoff.rs").read_bytes(),
        **anneal.proof_files(HERE),
    }
    anneal.check_pins(HERE, parts)
    return {
        "lib.rs": b"mod activation;\n",
        **{name: parts[name] for name in ("activation.rs", "Spec.lean", "Proof.lean", "request.json")},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fork", type=Path, default=ROOT / "rustls",
                        help="rustls source directory or unpacked live-handoff-rustls package")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check-source", action="store_true", help="check the source pins only")
    mode.add_argument("--output", type=Path, help="new directory for inputs, capture and receipt")
    args = parser.parse_args()
    fork = args.fork.resolve()
    if not (fork / "src/handoff/activation.rs").is_file():
        parser.error("Use --fork to supply the matching live-handoff-rustls source directory")
    anneal.verify(args.output, lambda: inputs(fork), "activation::decide", "2021", [ROOT, fork])


if __name__ == "__main__":
    main()
