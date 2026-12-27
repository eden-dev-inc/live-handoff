#!/usr/bin/env python3
"""Verify the TLS output and write progress."""

import argparse
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE.parent))
import anneal


def inputs():
    parts = {
        "progress.rs": (ROOT / "rustls/src/handoff/buffers/progress.rs").read_bytes(),
        "rustls/src/handoff/buffers.rs": (ROOT / "rustls/src/handoff/buffers.rs").read_bytes(),
        "rustls/src/handoff/state.rs": (ROOT / "rustls/src/handoff/state.rs").read_bytes(),
        "rustls/src/common_state.rs": (ROOT / "rustls/src/common_state.rs").read_bytes(),
        "rustls/src/client/handoff.rs": (ROOT / "rustls/src/client/handoff.rs").read_bytes(),
        "rustls/src/server/handoff.rs": (ROOT / "rustls/src/server/handoff.rs").read_bytes(),
        "rustls/src/handoff/buffers/test.rs": (ROOT / "rustls/src/handoff/buffers/test.rs").read_bytes(),
        **anneal.proof_files(HERE),
    }
    anneal.check_pins(HERE, parts)
    return {
        "lib.rs": b"mod progress;\n",
        **{name: parts[name] for name in ("progress.rs", "Spec.lean", "Proof.lean", "request.json")},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check-source", action="store_true", help="check the source pins only")
    mode.add_argument("--output", type=Path, help="new directory for inputs, capture and receipt")
    args = parser.parse_args()
    anneal.verify(args.output, inputs, "progress::valid", "2024", [ROOT], profile=1)


if __name__ == "__main__":
    main()
