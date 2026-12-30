#!/usr/bin/env python3
"""Replay the reviewed decisions and their failing controls in a clean release archive."""

import argparse
import io
import json
from pathlib import Path
import re
import runpy
import sys
import tarfile
import tomllib
from typing import NamedTuple

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(HERE))
import anneal


class Change(NamedTuple):
    name: str
    original: str
    replacement: str
    diagnostic: str

    def apply(self, staged, filename):
        original = self.original.encode()
        replacement = self.replacement.encode()
        if original == replacement or staged[filename].count(original) != 1:
            raise SystemExit(f"Review the single edit for {self.name}")
        return {**staged, filename: staged[filename].replace(original, replacement)}


class Suite(NamedTuple):
    selected: str
    profile: int
    changes: tuple[Change, ...]

    @property
    def filename(self):
        return self.selected.split("::")[0] + ".rs"


# Every control changes exactly one Rust decision while keeping the same Lean claim.
SUITES = {
    "admission": Suite("admission::allows", 1, (
        Change("repeated-attempt",
               "(last_id < id)",
               "(last_id <= id)",
               "RunsFrom Captured.body_0"),
        Change("stale-release",
               "(serving < candidate)",
               "(serving <= candidate)",
               "RunsFrom Captured.body_0"),
    )),
    "capacity": Suite("capacity::allows", 1, (
        Change("extra-group",
               "(active < limit)",
               "(active <= limit)",
               "RunsFrom Captured.body_0"),
    )),
    "limits": Suite("limits::fits", 1, (
        Change("over-budget",
               "& (output <= output_limit)",
               "| (output <= output_limit)",
               "RunsFrom Captured.body_0"),
    )),
    "progress": Suite("progress::valid", 1, (
        Change("ambiguous-reply",
               "(pending >= update_size) & (write == 0)",
               "(pending >= update_size) | (write == 0)",
               "RunsFrom Captured.body_0"),
    )),
    "identity": Suite("identity::decide", 1, (
        Change("inexact-identity",
               "offered_id == expected_id",
               "offered_id >= expected_id",
               "false"),
    )),
    "promotion": Suite("promotion::decide", 2, (
        Change("premature-transfer",
               "Stage::Promote if !idle => Action::InFlight",
               "Stage::Promote if !idle => Action::Promote",
               "Stage.promote true true false"),
    )),
    "custody": Suite("custody::decide", 2, (
        Change("stale-worker",
               "return Route::Closed;",
               "return Route::Replacement;",
               "Spec.reply mem decisionTy false"),
        Change("late-source",
               "Owner::Source if !released => Route::Original",
               "Owner::Source => Route::Original",
               "Spec.reply mem decisionTy true true"),
        Change("early-successor",
               "Owner::Successor if released => Route::Replacement",
               "Owner::Successor => Route::Replacement",
               "Spec.reply mem decisionTy true false"),
    )),
    "confirmation": Suite("confirmation::decide", 2, (
        Change("late-rollback",
               "Owner::Source if unconfirmed => Decision::RefuseSource",
               "Owner::Source if unconfirmed => Decision::RollBack",
               "Spec.reply mem decisionTy true true ⟨0, bound⟩"),
        Change("stale-confirmation",
               "return Decision::WrongOperation;",
               "return Decision::Promote;",
               "Spec.reply mem decisionTy false"),
    )),
    "routing": Suite("routing::decide", 2, (
        Change("busy-reassignment",
               "return Action::Busy;",
               "return Action::Candidate;",
               "Mode.source true"),
    )),
    "tls": Suite("activation::decide", 2, (
        Change("premature-install",
               "Check::Commit if passed => Decision::WaitForExit",
               "Check::Commit if passed => Decision::Install",
               "Check.commit true"),
        Change("failed-send-resume",
               "Check::Signal => Decision::Unconfirmed",
               "Check::Signal => Decision::Resume",
               "Check.signal false"),
    )),
}


def load_inputs():
    """Check the inventory even if an entire proof directory has gone missing."""
    found = {p.parent.name for p in HERE.glob("*/verify.py")}
    names = [change.name for suite in SUITES.values() for change in suite.changes]
    if (found != SUITES.keys() or len(found) != 10 or len(set(names)) != len(names)
            or len(names) != 15 or set(names) & found):
        raise SystemExit("Expected ten distinct decisions and fifteen distinct controls")
    inputs = {}
    for name, suite in SUITES.items():
        staged = runpy.run_path(str(HERE / name / "verify.py"))["inputs"]()
        if set(staged) != {"request.json", "lib.rs", suite.filename, "Spec.lean", "Proof.lean"}:
            raise SystemExit(f"Unexpected proof inputs for {name}")
        request = json.loads(staged["request.json"])
        if request["scope"] != {"kind": "selected_unit", "roots": [suite.selected]}:
            raise SystemExit(f"Unexpected verification scope for {name}")
        if not suite.changes:
            raise SystemExit(f"Missing control for {name}")
        for change in suite.changes:
            change.apply(staged, suite.filename)
        inputs[name] = staged
    return inputs


def check_archive(root, archive, sha256, revision):
    """Compare the complete unpacked tree, including this checker, with reviewed bytes."""
    data = archive.read_bytes()
    if anneal.digest(data) != sha256 or not re.fullmatch("[a-f0-9]{40}", revision):
        raise SystemExit("Expected the reviewed archive checksum and full Git revision")
    package = tomllib.loads((root / "Cargo.toml").read_text())["package"]
    if package["name"] != "live-handoff" or package["edition"] != "2024":
        raise SystemExit("Unexpected package identity")
    prefix = f"live-handoff-{package['version']}/"
    files = set()
    for path in root.rglob("*"):
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            raise SystemExit("Unpack into an empty directory without links")
        if path.is_file():
            files.add(prefix + path.relative_to(root).as_posix())
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tar:
        for member in tar:
            if not member.isfile() or member.name not in files:
                raise SystemExit("Unexpected, missing or duplicate archive entry")
            files.remove(member.name)
            path = root / member.name.removeprefix(prefix)
            if path.read_bytes() != tar.extractfile(member).read():
                raise SystemExit(f"Unpacked file differs from the archive at {member.name}")
    if files:
        raise SystemExit("Unpacked tree contains files absent from the archive")
    vcs = json.loads((root / ".cargo_vcs_info.json").read_bytes())
    if vcs != {"git": {"sha1": revision}, "path_in_vcs": ""}:
        raise SystemExit("Expected a clean package from the reviewed revision")
    return {"package": prefix[:-1], "sha256": sha256, "revision": revision}


def collect(output, inputs, *, execute=False):
    """Check every receipt both when produced and again before recording the set."""
    proofs, controls = {}, {}
    for name, suite in SUITES.items():
        staged = inputs[name]
        if execute:
            print(f"Checking {suite.selected}", flush=True)
            anneal.run(output / name, staged)
        proofs[name] = anneal.check_receipt(
            output / name, staged, suite.selected, "2024", suite.profile
        )
        for change in suite.changes:
            changed = change.apply(staged, suite.filename)
            directory = output / change.name
            if execute:
                print(f"Checking rejection of {change.name}", flush=True)
                anneal.run(directory, changed, expect_failure=True)
            controls[change.name] = anneal.check_failure(
                directory, changed, suite.selected, suite.profile, change.diagnostic
            )
    return {"anneal": anneal.VERSION, "proofs": proofs, "controls": controls}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check-source", action="store_true", help="check pins only, no proof")
    mode.add_argument("--archive", type=Path, help="reviewed .crate matching this unpacked tree")
    parser.add_argument("--sha256", help="independently verified archive digest")
    parser.add_argument("--revision", help="reviewed full Git revision")
    parser.add_argument("--output", type=Path, help="new private directory outside the package")
    args = parser.parse_args()
    evidence = (args.sha256, args.revision, args.output)
    if args.check_source:
        if any(x is not None for x in evidence):
            parser.error("source checks cannot produce release evidence")
        load_inputs()
        print("Checked ten decision inputs and fifteen control edits. No proof was run.")
        return
    if not all(evidence):
        parser.error("--archive requires --sha256, --revision and --output")
    package = check_archive(ROOT, args.archive, args.sha256, args.revision)
    inputs = load_inputs()
    anneal.check_version()
    anneal.new_directory(args.output, [ROOT])
    results = collect(args.output, inputs, execute=True)
    if collect(args.output, inputs) != results:
        raise SystemExit("Verification results changed during replay")
    check_archive(ROOT, args.archive, args.sha256, args.revision)
    pending = args.output / "manifest.tmp"
    with pending.open("x") as manifest:
        json.dump({**package, **results}, manifest, indent=2, sort_keys=True)
        manifest.write("\n")
    pending.rename(args.output / "manifest.json")
    print("Verified ten selected Rust decisions and rejected fifteen controls.")


if __name__ == "__main__":
    main()
