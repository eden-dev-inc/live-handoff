#!/usr/bin/env python3
"""Verify the routing decision and the model of its caller."""

import argparse
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE.parent))
import anneal


def inputs():
    parts = {
        "routing.rs": (ROOT / "src/rollout/routing.rs").read_bytes(),
        "src/rollout.rs": (ROOT / "src/rollout.rs").read_bytes(),
        "src/rollout/health.rs": (ROOT / "src/rollout/health.rs").read_bytes(),
        **anneal.proof_files(HERE),
    }
    anneal.check_pins(HERE, parts)
    return {
        "lib.rs": b"mod routing;\n",
        **{name: parts[name] for name in ("routing.rs", "Spec.lean", "Proof.lean", "request.json")},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check-source", action="store_true", help="check the source pins only")
    mode.add_argument("--output", type=Path, help="new directory for inputs, capture and receipt")
    args = parser.parse_args()
    anneal.verify(args.output, inputs, "routing::decide", "2024", [ROOT])


if __name__ == "__main__":
    main()
