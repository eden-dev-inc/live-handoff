#!/usr/bin/env python3
"""Verify the rolling worker admission decision with a pinned Anneal release."""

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
        "custody.rs": (src / "supervisor/custody.rs").read_bytes(),
        **{path: (ROOT / path).read_bytes() for path in (
            "src/supervisor.rs", "src/supervisor/accept.rs", "src/supervisor/process.rs",
            "src/supervisor/worker.rs", "src/wire.rs",
        )},
        **anneal.proof_files(HERE),
        "Owner": fragment(
            src / "gate.rs",
            b"#[derive(Clone, Copy, Debug, Eq, PartialEq)]\npub enum Owner {",
            b"\n}\n",
        ),
    }
    anneal.check_pins(HERE, parts)
    return {
        "lib.rs": parts["Owner"] + b"\nmod custody;\n",
        "custody.rs": parts["custody.rs"],
        **{name: parts[name] for name in ("Spec.lean", "Proof.lean", "request.json")},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check-source", action="store_true", help="check the Rust pins only")
    mode.add_argument("--output", type=Path, help="new directory for inputs, capture and receipt")
    args = parser.parse_args()
    anneal.verify(args.output, inputs, "custody::decide", "2024", [ROOT])


if __name__ == "__main__":
    main()
