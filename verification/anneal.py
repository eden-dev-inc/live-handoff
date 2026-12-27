"""Check pinned source inputs and the matching Anneal kernel receipt."""

import hashlib
import json
from pathlib import Path
import subprocess

VERSION = "cargo-anneal 0.2.0-alpha.19"
RUSTC_COMMIT = "f8a08b688cbe60acc386ed1fbd1b7cbaaf5576b1"
LEAN_COMMIT = "eb6cafb7290e8bd5f2937522d8d804f58f02bafc"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def check_pins(here, parts):
    expected = json.loads((here / "sources.json").read_text())
    actual = {key: digest(value) for key, value in parts.items()}
    if actual != expected:
        changed = sorted(k for k in actual.keys() | expected.keys() if actual.get(k) != expected.get(k))
        raise SystemExit(f"Source drift. Review the {here.name} proof before updating "
                         f"sources.json ({', '.join(changed)}).")


def proof_files(here):
    return {name: (here / name).read_bytes() for name in ("Spec.lean", "Proof.lean", "request.json")}


def check_receipt(directory, staged, selected, edition, profile=2):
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
        and receipt["scope"] == {"kind": "selected_unit", "roots": [selected]}
        and [item["path"] for item in receipt["selected"]] == [selected]
        and receipt["selected"] == compiler_output["selected"]
        and receipt["request_sha256"] == digest((artifacts / "request.json").read_bytes())
        and receipt["capture_sha256"] == digest(capture)
        and compiler_output["configuration"] == receipt["configuration"]
        and compiler_output["program"]["mir_profile_version"] == profile
        and compiler_output["compiler"]["commit"] == RUSTC_COMMIT
        and receipt["configuration"]["target"] == "x86_64-unknown-linux-gnu"
        and receipt["configuration"]["edition"] == edition
        and receipt["elaboration_sandbox"] == "linux_bwrap"
        and not receipt["taint_reasons"]
        and audit["exactType"] and audit["replay"] and not audit["sorryDeclarations"]
        and LEAN_COMMIT in audit["toolchain"]
        and "con-ron" in audit["kernelsPassed"] and audit["theorem"] == "Proof.verify"
        and not audit["specWarnings"] and set(audit["axioms"]) <= {"propext"}
    ):
        raise SystemExit(f"Expected an audited, untainted verification of {selected}")
    captured = {entry["relative_path"]: entry["sha256"] for entry in receipt["sources"]}
    rust = {name: digest(data) for name, data in staged.items() if name.endswith(".rs")}
    compiled = {entry["path"]: entry["sha256"] for entry in compiler_output["source_files"]}
    if captured != rust or compiled != rust:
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


def verify(output, load_inputs, selected, edition, roots, *, profile=2):
    staged = load_inputs()
    if output is None:
        print(f"{selected} sources match the reviewed pins. No proof was run.")
        return
    version = subprocess.check_output(["cargo", "anneal", "--version"], text=True).strip()
    if version != VERSION:
        raise SystemExit(f"Expected {VERSION}, found {version}")
    output = Path(output).resolve()
    if output.exists() or any(output.is_relative_to(root) for root in roots):
        raise SystemExit("Choose a new output directory outside the source trees")
    output.mkdir(mode=0o700)
    for name, data in staged.items():
        (output / name).write_bytes(data)
    subprocess.run(
        ["cargo", "anneal", "verify", "--request", "request.json",
         "--receipt-out", "receipt.json", "--artifacts", "artifacts"],
        cwd=output, check=True,
    )
    check_receipt(output, staged, selected, edition, profile)
    if load_inputs() != staged:
        raise SystemExit("Verification inputs changed during the proof")
    print(f"Confirmed {selected}. Keep {output / 'receipt.json'} with its inputs.")
