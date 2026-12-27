"""Check pinned source inputs and the matching Anneal kernel receipt."""

import hashlib
import json
from pathlib import Path
import subprocess

VERSION = "cargo-anneal 0.2.0-alpha.19"
RUSTC_COMMIT = "f8a08b688cbe60acc386ed1fbd1b7cbaaf5576b1"
LEAN_COMMIT = "eb6cafb7290e8bd5f2937522d8d804f58f02bafc"
TARGET = "x86_64-unknown-linux-gnu"
LEAN = f"Lean (version 4.35.0, {TARGET}, commit {LEAN_COMMIT}, Release)"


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


def check_capture(directory, staged, selected, edition, profile):
    """Bind successful proofs and failing controls to the exact requested compilation."""
    artifacts = directory / "artifacts"
    for name, data in staged.items():
        if (directory / name).read_bytes() != data:
            raise SystemExit(f"Changed verification input: {name}")
        if name.endswith((".lean", ".rs")):
            folder = "authored" if name.endswith(".lean") else "rust"
            if (artifacts / folder / name).read_bytes() != data:
                raise SystemExit(f"Changed Anneal input: {name}")

    request = (artifacts / "request.json").read_bytes()
    # Anneal writes the request with the pinned release's defaults filled in.
    expected = json.loads(staged["request.json"])
    expected["compilation"] = {
        "crate_type": "lib", "panic": "unwind", "edition": edition,
        "target": TARGET, "cfg": [], "env": {}, **expected["compilation"],
    }
    expected["proof"] = {
        "specification": "Spec.specs", "theorem": "Proof.verify",
        "specification_module": None, "theorem_module": None, **expected["proof"],
    }
    if json.loads(request) != expected or expected["scope"] != {
        "kind": "selected_unit", "roots": [selected],
    }:
        raise SystemExit(f"Unexpected Anneal request for {selected}")

    capture = (artifacts / "capture/capture.json").read_bytes()
    compiler = json.loads(capture)
    config = compiler["configuration"]
    rust = {name: digest(data) for name, data in staged.items() if name.endswith(".rs")}
    compiled = {entry["path"]: entry["sha256"] for entry in compiler["source_files"]}
    if not (
        compiled == rust and len(compiler["source_files"]) == len(rust)
        and [item["path"] for item in compiler["selected"]] == [selected]
        and compiler["program"]["mir_profile_version"] == profile
        and compiler["compiler"]["commit"] == RUSTC_COMMIT
        and all(config[key] == expected["compilation"][key]
                for key in ("crate_name", "crate_root", "crate_type", "cfg", "env", "panic"))
        and config["target"] == TARGET and config["edition"] == edition
        and config["declared_source_files"] == sorted(rust)
    ):
        raise SystemExit(f"Unexpected compiler capture for {selected}")
    data = (directory / "receipt.json").read_bytes()
    receipt = json.loads(data)
    if not (
        receipt["schema_version"] == 3 and receipt["elaboration_sandbox"] == "linux_bwrap"
        and receipt["taint_reasons"] == []
    ):
        raise SystemExit(f"Expected an untainted sandboxed receipt for {selected}")
    record = {
        "selected": selected, "result": receipt["status"], "receipt": digest(data),
        "request": digest(request), "capture": digest(capture), "rust": rust,
    }
    return receipt, compiler, record


def check_audit(audit):
    if not (
        audit["exactType"] is True and audit["replay"] is True
        and type(audit["replayedDeclarations"]) is int and audit["replayedDeclarations"] > 0
        and audit["sorryDeclarations"] == [] and audit["specWarnings"] == []
        and audit["toolchain"] == LEAN and audit["kernelsPassed"] == ["con-ron"]
        and audit["expected"] == "Expected.claim" and audit["theorem"] == "Proof.verify"
        and audit["specification"] == "Spec.specs" and audit["axioms"] in ([], ["propext"])
    ):
        raise SystemExit("Expected exact kernel replay without placeholders or warnings")


def check_receipt(directory, staged, selected, edition, profile=2):
    receipt, compiler, record = check_capture(directory, staged, selected, edition, profile)
    if receipt["status"] != "selected_unit_verified":
        raise SystemExit(f"Missing verification of {selected}")
    audit = receipt["audit"]
    check_audit(audit)
    if not (
        receipt["scope"] == {"kind": "selected_unit", "roots": [selected]}
        and receipt["selected"] == compiler["selected"]
        and receipt["request_sha256"] == record["request"]
        and receipt["capture_sha256"] == record["capture"]
        and receipt["configuration"] == compiler["configuration"]
        and receipt["spec_warnings"] == []
        and audit["bindings"] == {
            "captureSha256": record["capture"], "requestSha256": record["request"],
            "modelManifestSha256": receipt["model_manifest_sha256"],
            "specificationManifestSha256": receipt["specification_manifest_sha256"],
        }
    ):
        raise SystemExit(f"Audit does not match the requested capture of {selected}")
    captured = {entry["relative_path"]: entry["sha256"] for entry in receipt["sources"]}
    if captured != record["rust"] or len(receipt["sources"]) != len(captured):
        raise SystemExit("Anneal captured different Rust inputs")
    artifacts = directory / "artifacts"
    modules = {entry["module"]: entry["sourceSha256"] for entry in audit["sources"]}
    if len(modules) != len(audit["sources"]):
        raise SystemExit("Duplicate module in Lean audit")
    for name, data in {
        "Spec": staged["Spec.lean"],
        "Proof": staged["Proof.lean"],
        "Captured": (artifacts / "capture/Captured.lean").read_bytes(),
        "Expected": (artifacts / "generated/Expected.lean").read_bytes(),
    }.items():
        if modules.get(name) != digest(data):
            raise SystemExit(f"Anneal checked a different {name} module")
    return {**record, "modules": modules, "kernels": audit["kernelsPassed"],
            "declarations": audit["replayedDeclarations"]}


def check_failure(directory, staged, selected, profile, diagnostic):
    receipt, _, record = check_capture(directory, staged, selected, "2024", profile)
    required = ("/work/in/Proof.lean", "Type mismatch", "unchanged", diagnostic)
    if not (
        receipt["status"] == "proof_failed" and receipt["phase"] == "audit"
        and all(fragment in receipt["detail"] for fragment in required)
    ):
        raise SystemExit(f"Expected the execution proof to reject {directory.name}")
    return {**record, "phase": receipt["phase"]}


def check_version():
    version = subprocess.check_output(["cargo", "anneal", "--version"], text=True).strip()
    if version != VERSION:
        raise SystemExit(f"Expected {VERSION}, found {version}")


def new_directory(output, roots):
    if output.exists() or output.is_symlink() or any(
        output.resolve().is_relative_to(root) for root in roots
    ):
        raise SystemExit("Choose a new output directory outside the source trees")
    output.mkdir(mode=0o700)


def run(output, staged, *, roots=(), expect_failure=False):
    new_directory(output, roots)
    for name, data in staged.items():
        (output / name).write_bytes(data)
    with (output / "verify.log").open("xb") as log:
        result = subprocess.run(
            ["cargo", "anneal", "verify", "--request", "request.json",
             "--receipt-out", "receipt.json", "--artifacts", "artifacts"],
            cwd=output, stdout=log, stderr=subprocess.STDOUT, timeout=900,
        )
    if result.returncode < 0 or (result.returncode != 0) != expect_failure:
        raise SystemExit(f"Unexpected result for {output.name}. Check the private verify.log")


def verify(output, load_inputs, selected, edition, roots, *, profile=2):
    staged = load_inputs()
    if output is None:
        print(f"{selected} sources match the reviewed pins. No proof was run.")
        return
    check_version()
    output = Path(output)
    run(output, staged, roots=roots)
    check_receipt(output, staged, selected, edition, profile)
    if load_inputs() != staged:
        raise SystemExit("Verification inputs changed during the proof")
    print(f"Confirmed {selected}. Keep the private receipt with its inputs.")
