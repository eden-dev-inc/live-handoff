#!/usr/bin/env python3
"""Verify the exact pending-transfer decision with a pinned Anneal release."""

import argparse
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE.parent))
import anneal


def fragment(path, start, end):
    text = path.read_bytes()
    if text.count(start) != 1:
        raise ValueError("missing or ambiguous declaration in " + path.name)
    begin = text.index(start)
    return text[begin:text.index(end, begin) + len(end)]


def inputs():
    src = ROOT / "src"
    parts = {
        "confirmation.rs": (src / "rollout/confirmation.rs").read_bytes(),
        "identity.rs": (src / "rollout/identity.rs").read_bytes(),
        "Rollout::fence": fragment(src / "rollout.rs", b"    pub fn fence(", b"\n    }\n"),
        **anneal.proof_files(HERE),
        "Owner": fragment(
            src / "gate.rs",
            b"#[derive(Clone, Copy, Debug, Eq, PartialEq)]\npub enum Owner {",
            b"\n}\n",
        ),
        "Operation": fragment(
            src / "upgrade.rs",
            b"#[derive(Clone, Copy, Debug, Eq, PartialEq)]\npub struct Operation {",
            b"\n}\n",
        ),
        "Rollout::confirm": fragment(src / "rollout.rs", b"    pub fn confirm(", b"\n    }\n"),
    }
    anneal.check_pins(HERE, parts)
    return {
        "lib.rs": parts["Owner"] + b"\nmod confirmation;\n",
        "confirmation.rs": parts["confirmation.rs"],
        **{name: parts[name] for name in ("Spec.lean", "Proof.lean", "request.json")},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check-source", action="store_true", help="check the Rust pins only")
    mode.add_argument("--output", type=Path, help="new directory for inputs, capture and receipt")
    args = parser.parse_args()
    anneal.verify(args.output, inputs, "confirmation::decide", "2024", [ROOT])


if __name__ == "__main__":
    main()
