#!/usr/bin/env python3
"""Verify the exact pending-transfer decision with a pinned Anneal release."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
VERSION = "cargo-anneal 0.2.0-alpha.19"
RUSTC_COMMIT = "f8a08b688cbe60acc386ed1fbd1b7cbaaf5576b1"
SELECTED = "confirmation::decide"


def fragment(path, start, end):
    text = path.read_bytes()
    if text.count(start) != 1:
        raise ValueError("missing or ambiguous declaration in " + path.name)
    begin = text.index(start)
    return text[begin:text.index(end, begin) + len(end)]


def sources():
    src = ROOT / "src"
    return {
        "confirmation.rs": (src / "rollout/confirmation.rs").read_bytes(),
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


def digest(data):
    return hashlib.sha256(data).hexdigest()


def checked_sources():
    parts = sources()
    expected = json.loads((HERE / "sources.json").read_text())
    actual = {key: digest(value) for key, value in parts.items()}
    if actual != expected:
        changed = sorted(k for k in actual.keys() | expected.keys() if actual.get(k) != expected.get(k))
        raise SystemExit("Source drift. Review the confirmation proof before updating "
                         f"sources.json ({', '.join(changed)}).")
    return parts


def inputs(parts):
    # The minimal parent contains the real enum. Neither the controller
    # nor any of the runtime dependencies is part of the captured unit.
    return {
        "lib.rs": parts["Owner"] + b"\nmod confirmation;\n",
        "confirmation.rs": parts["confirmation.rs"],
        **{name: (HERE / name).read_bytes() for name in ("Spec.lean", "Proof.lean", "request.json")},
    }


def check_receipt(directory, staged):
    for name, data in staged.items():
        if (directory / name).read_bytes() != data:
            raise SystemExit(f"Changed verification input: {name}")

    artifacts = directory / "artifacts"
    capture = (artifacts / "capture/capture.json").read_bytes()
    compiler_output = json.loads(capture)
    receipt = json.loads((directory / "receipt.json").read_text())
    audit = receipt["audit"]
    if not (
        receipt["schema_version"] == 3
        and receipt["status"] == "selected_unit_verified"
        and receipt["scope"] == {"kind": "selected_unit", "roots": [SELECTED]}
        and [item["path"] for item in receipt["selected"]] == [SELECTED]
        and receipt["selected"] == compiler_output["selected"]
        and receipt["capture_sha256"] == digest(capture)
        and compiler_output["compiler"]["commit"] == RUSTC_COMMIT
        and receipt["configuration"]["target"] == "x86_64-unknown-linux-gnu"
        and receipt["configuration"]["edition"] == "2024"
        and receipt["elaboration_sandbox"] == "linux_bwrap"
        and not receipt["taint_reasons"]
        and audit["exactType"] and audit["replay"] and not audit["sorryDeclarations"]
        and audit["kernelsPassed"] and audit["theorem"] == "Proof.verify"
    ):
        raise SystemExit("Expected an audited, untainted verification of the confirmation function")
    captured = {entry["relative_path"]: entry["sha256"] for entry in receipt["sources"]}
    rust = {file: digest(staged[file]) for file in ("lib.rs", "confirmation.rs")}
    if captured != rust:
        raise SystemExit("Anneal captured different Rust inputs")
    modules = {entry["module"]: entry["sourceSha256"] for entry in audit["sources"]}
    for name, data in {
        "Spec": staged["Spec.lean"],
        "Proof": staged["Proof.lean"],
        "Captured": (artifacts / "capture/Captured.lean").read_bytes(),
        "Expected": (artifacts / "generated/Expected.lean").read_bytes(),
    }.items():
        if modules.get(name) != digest(data):
            raise SystemExit(f"Anneal checked a different {name} module")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check-source", action="store_true", help="check the Rust pins only")
    mode.add_argument("--output", type=Path, help="new directory for inputs, capture and receipt")
    args = parser.parse_args()
    parts = checked_sources()
    if args.check_source:
        print("Confirmation sources match the reviewed pins. No proof was run.")
        return
    version = subprocess.check_output(["cargo", "anneal", "--version"], text=True).strip()
    if version != VERSION:
        raise SystemExit(f"Expected {VERSION}, found {version}")
    output = args.output.resolve()
    if output.exists() or output.is_relative_to(ROOT):
        raise SystemExit("Choose a new output directory outside the checkout")
    staged = inputs(parts)
    output.mkdir()
    for name, data in staged.items():
        (output / name).write_bytes(data)
    subprocess.run(
        ["cargo", "anneal", "verify", "--request", "request.json",
         "--receipt-out", "receipt.json", "--artifacts", "artifacts"],
        cwd=output, check=True,
    )
    check_receipt(output, staged)
    if inputs(checked_sources()) != staged:
        raise SystemExit("Verification inputs changed during the proof")
    print(f"Confirmed {SELECTED}. Keep {output / 'receipt.json'} with its inputs.")


if __name__ == "__main__":
    main()
