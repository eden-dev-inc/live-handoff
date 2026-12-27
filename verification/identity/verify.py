#!/usr/bin/env python3
"""Verify the identity decision over unsigned operation fields."""

import argparse
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE.parent))
import anneal


def inputs():
    parts = {
        "identity.rs": (ROOT / "src/rollout/identity.rs").read_bytes(),
        "src/rollout.rs": (ROOT / "src/rollout.rs").read_bytes(),
        "src/upgrade.rs": (ROOT / "src/upgrade.rs").read_bytes(),
        **anneal.proof_files(HERE),
    }
    anneal.check_pins(HERE, parts)
    return {
        "lib.rs": b"mod identity;\n",
        **{name: parts[name] for name in ("identity.rs", "Spec.lean", "Proof.lean", "request.json")},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check-source", action="store_true", help="check the source pins only")
    mode.add_argument("--output", type=Path, help="new directory for inputs, capture and receipt")
    args = parser.parse_args()
    anneal.verify(args.output, inputs, "identity::decide", "2024", [ROOT], profile=1)


if __name__ == "__main__":
    main()
