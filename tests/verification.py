#!/usr/bin/env python3
"""Fast rejection tests for the release checker. These do not run the kernel."""

from pathlib import Path
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "verification"))
import anneal
import release


class Inputs(unittest.TestCase):
    def test_decisions_and_unique_controls(self):
        inputs = release.load_inputs()
        self.assertEqual(set(inputs), {
            "admission", "capacity", "confirmation", "custody", "identity", "limits", "progress", "promotion", "routing", "tls",
        })
        controls = []
        for name, suite in release.SUITES.items():
            for change in suite.changes:
                original = inputs[name]
                changed = change.apply(original, suite.filename)
                self.assertEqual([p for p in changed if changed[p] != original[p]], [suite.filename])
                controls.append(change.name)
        self.assertEqual(len(controls), 15)
        self.assertEqual(len(set(controls)), 15)

    def test_missing_suite(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(release, "HERE", Path(tmp)):
            with self.assertRaisesRegex(SystemExit, "ten distinct decisions"):
                release.load_inputs()

    def test_missing_or_changed_proof(self):
        original = Path.read_bytes
        proof = release.HERE / "limits/Proof.lean"

        def missing(path):
            if path == proof:
                raise FileNotFoundError(path)
            return original(path)

        def changed(path):
            if path == proof:
                return b"changed proof input"
            return original(path)

        with patch.object(Path, "read_bytes", missing), self.assertRaises(FileNotFoundError):
            release.load_inputs()
        with patch.object(Path, "read_bytes", changed), self.assertRaisesRegex(SystemExit, "drift"):
            release.load_inputs()

    def test_edited_or_ambiguous_control(self):
        change = release.SUITES["limits"].changes[0]
        for copies in (0, 2):
            with self.assertRaisesRegex(SystemExit, "single edit"):
                change.apply({"limits.rs": change.original.encode() * copies}, "limits.rs")

    def test_old_results_and_in_tree_outputs_are_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for path in (root, root / "new"):
                with self.assertRaisesRegex(SystemExit, "new output"):
                    anneal.new_directory(path, [root])

    def test_missing_receipts(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(FileNotFoundError):
                release.collect(Path(tmp), release.load_inputs())

    def test_control_requires_the_expected_lean_failure(self):
        directory = Path("deliberate-change")
        for status, phase, detail in (
            ("selected_unit_verified", "audit", ""),
            ("proof_failed", "capture", "unavailable compiler"),
            ("proof_failed", "audit", "timeout"),
            ("proof_failed", "audit", "/work/in/Proof.lean Type mismatch unchanged other"),
        ):
            receipt = dict(status=status, phase=phase, detail=detail)
            with self.subTest(detail=detail), patch.object(
                anneal, "check_capture", return_value=(receipt, None, {})
            ), self.assertRaisesRegex(SystemExit, "execution proof"):
                anneal.check_failure(directory, {}, "activation::decide", 2, "Check.commit true")

    def test_audit_requires_exact_replay(self):
        # A minimal audit fragment exercises the rejection rules in isolation.
        audit = dict(exactType=True, replay=True, replayedDeclarations=1, sorryDeclarations=[],
                     specWarnings=[], toolchain=anneal.LEAN, kernelsPassed=["con-ron"],
                     expected="Expected.claim", theorem="Proof.verify", specification="Spec.specs",
                     axioms=["propext"])
        anneal.check_audit(audit)
        for key, value in (
            ("exactType", "false"), ("replay", False), ("replayedDeclarations", 0),
            ("sorryDeclarations", ["Proof.verify"]), ("specWarnings", ["warning"]),
            ("toolchain", "unknown"), ("kernelsPassed", []), ("theorem", "Other.verify"),
            ("axioms", ["unchecked"]), ("expected", "Other.claim"), ("specification", "Other.specs"),
        ):
            with self.subTest(key=key), self.assertRaisesRegex(SystemExit, "exact kernel replay"):
                anneal.check_audit({**audit, key: value})


class Archive(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / "tree"
        self.root.mkdir()
        self.archive = Path(tmp.name) / "sample.crate"
        self.revision = "a" * 40
        (self.root / "Cargo.toml").write_text(
            '[package]\nname="live-handoff"\nversion="1.0.0"\nedition="2024"\n'
        )
        (self.root / ".cargo_vcs_info.json").write_text(
            '{"git":{"sha1":"' + self.revision + '"},"path_in_vcs":""}'
        )
        with tarfile.open(self.archive, "w:gz") as tar:
            for path in self.root.iterdir():
                tar.add(path, arcname="live-handoff-1.0.0/" + path.name)
        self.sha = anneal.digest(self.archive.read_bytes())
        release.check_archive(self.root, self.archive, self.sha, self.revision)

    def test_wrong_checksum_or_commit(self):
        with self.assertRaisesRegex(SystemExit, "checksum"):
            release.check_archive(self.root, self.archive, "0" * 64, self.revision)
        with self.assertRaisesRegex(SystemExit, "clean package"):
            release.check_archive(self.root, self.archive, self.sha, "b" * 40)

    def test_stale_tree(self):
        marker = self.root / ".cargo_vcs_info.json"
        marker.write_text("{}")
        with self.assertRaisesRegex(SystemExit, "differs"):
            release.check_archive(self.root, self.archive, self.sha, self.revision)
        marker.unlink()
        with self.assertRaisesRegex(SystemExit, "missing"):
            release.check_archive(self.root, self.archive, self.sha, self.revision)

    def test_extra_file_or_link(self):
        extra = self.root / "extra"
        extra.touch()
        with self.assertRaisesRegex(SystemExit, "absent"):
            release.check_archive(self.root, self.archive, self.sha, self.revision)
        extra.unlink()
        extra.symlink_to("Cargo.toml")
        with self.assertRaisesRegex(SystemExit, "links"):
            release.check_archive(self.root, self.archive, self.sha, self.revision)


if __name__ == "__main__":
    unittest.main()
