#!/usr/bin/env bash
# Exercise a single public dependency from the archive, or from crates.io after release.
set -euo pipefail
umask 077
origin=archive
if [[ "${1:-}" == --registry ]]; then
    origin=registry
    shift
fi
# The benchmark accepts workload flags after its selector.
if [[ "${1:-}" == --rolling-latency ]]; then
    scope=rolling_latency
    shift
elif [[ "${1:-}" == --tls-latency ]]; then
    scope=tls_latency
    shift
else
    case "$#:${1:-}" in
        0:) scope=full ;;
        1:--versions) scope=versions ;;
        1:--canary) scope=canary ;;
        1:--rolling) scope=rolling ;;
        1:--managed) scope=managed ;;
        1:--tls) scope=tls ;;
        1:--latency) scope=latency ;;
        1:--telemetry) scope=telemetry ;;
        *) echo "usage: $0 [--registry] [--versions|--canary|--managed|--rolling|--rolling-latency [options]|--tls|--latency|--telemetry|--tls-latency [options]]" >&2; exit 2 ;;
    esac
fi
cd "$(dirname "$0")/.."
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
meta=$(cargo metadata --locked --no-deps --format-version=1)
version=$(python3 -c 'import json, sys
[package] = json.load(sys.stdin)["packages"]
assert package["name"] == "live-handoff"
print(package["version"])' <<<"$meta")
target=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])' <<<"$meta")
name=live-handoff-$version
package=$target/package/$name.crate
revision=""
if [[ -d .git || -f .git ]]; then
    status=$(git status --porcelain --untracked-files=all)
    if [[ -n "$status" ]]; then
        echo "Commit your changes before checking the package" >&2
        exit 1
    fi
    revision=$(git rev-parse --verify 'HEAD^{commit}')
elif [[ "$scope" == full || "$scope" == versions ]]; then
    echo "Checking both releases requires a clean Git checkout" >&2
    exit 1
fi
cargo build --lib --locked
cargo fetch --locked
for md in README.md docs/policies.md docs/rollout.md docs/deploy.md docs/groups.md; do
    rustdoc --edition 2024 --test "$md" \
        --extern live_handoff="$target/debug/liblive_handoff.rlib" -L "dependency=$target/debug/deps"
done
if [[ "$scope" == full || "$scope" == managed ]]; then
    cargo build --lib --locked --features management
    rustdoc --edition 2024 --test docs/management.md \
        --extern live_handoff="$target/debug/liblive_handoff.rlib" -L "dependency=$target/debug/deps"
fi
if [[ "$scope" == full || "$scope" == telemetry ]]; then
    for profile in telemetry logging; do
        cargo build --lib --locked --features "$profile"
        rustdoc --edition 2024 --test "docs/$profile.md" \
            --extern live_handoff="$target/debug/liblive_handoff.rlib" -L "dependency=$target/debug/deps"
    done
fi
if [[ "$scope" == full || "$scope" == tls ]]; then
    cargo build --lib --locked --features tls,telemetry
    rustdoc --edition 2024 --test docs/telemetry.md --cfg 'feature="tls"' \
        --extern live_handoff="$target/debug/liblive_handoff.rlib" -L "dependency=$target/debug/deps"
    cargo build --lib --locked --features tls
    rustdoc --edition 2024 --test docs/tls.md \
        --extern live_handoff="$target/debug/liblive_handoff.rlib" -L "dependency=$target/debug/deps"
fi
if [[ "$scope" == full || "$scope" == rolling || "$scope" == rolling_latency ]]; then
    cargo build --lib --locked --features supervisor
    rustdoc --edition 2024 --test docs/supervisor.md \
        --extern live_handoff="$target/debug/liblive_handoff.rlib" -L "dependency=$target/debug/deps"
fi
cargo package --locked
sha256sum "$package"
stat -c '%s bytes' "$package"

python3 - "$package" "$stage" "$name" "$revision" <<'PY'
import hashlib
import json
import pathlib
import sys
import tarfile
import tomllib

archive, stage, name, revision = sys.argv[1:]
expected = {
    "Cargo.toml", "Cargo.toml.orig", "Cargo.lock", "README.md", "LICENSE",
    "CHANGELOG.md", "CONTRIBUTING.md", "SECURITY.md",
    "src/supervisor.rs", "src/supervisor/accept.rs", "src/supervisor/process.rs",
    "src/supervisor/cpu.rs", "src/supervisor/worker.rs", "src/supervisor/custody.rs",
    "examples/rolling.rs", "examples/common/rolling_worker.rs", "examples/common/rolling_driver.rs",
    "scripts/measure-rolling.py", "docs/supervisor.md", "tests/supervisor.rs",
    "docs/rolling-100.jsonl", "docs/rolling-200.jsonl",
    "verification/custody/Spec.lean", "verification/custody/Proof.lean",
    "verification/custody/README.md", "verification/custody/verify.py",
    "verification/custody/request.json", "verification/custody/sources.json",
    "src/management.rs", "src/management/admission.rs", "src/management/artifact.rs",
    "docs/management.md", "examples/managed.rs", "examples/common/managed_peers.rs", "tests/management.rs",
    "verification/admission/Spec.lean", "verification/admission/Proof.lean",
    "verification/admission/README.md", "verification/admission/verify.py",
    "verification/admission/request.json", "verification/admission/sources.json",
    "examples/common/group_plan.rs", "examples/groups.rs",
    "src/groups.rs", "src/groups/capacity.rs", "tests/groups.rs", "docs/groups.md",
    "verification/capacity/Spec.lean", "verification/capacity/Proof.lean",
    "verification/capacity/README.md", "verification/capacity/verify.py",
    "verification/capacity/request.json", "verification/capacity/sources.json",
    "docs/cache.md", "docs/memory.md", "docs/policies.md", "docs/provenance.md", "docs/recovery.md",
    "docs/shellflip.md",
    "examples/common/tls_recovery.rs", "tests/tls_recovery.py",
    "scripts/measure-tls.py", "examples/common/tls_fixture.rs", "examples/common/tls_load.rs",
    "docs/tls-measurements.md", "docs/tls-4-per-worker.jsonl", "docs/tls-8-per-worker.jsonl",
    "docs/tls-16-per-worker.jsonl", "docs/tls-64-per-worker.jsonl",
    "docs/tls-4096-16-per-worker.jsonl", "docs/tls-4096-64-per-worker.jsonl",
    "src/tls.rs", "docs/tls.md", "examples/tls.rs", "scripts/verify-tls.py",
    "src/lib.rs", "src/gate.rs", "src/upgrade.rs", "src/wire.rs", "src/flow.rs",
    "examples/server.rs", "examples/proxy.rs", "examples/common/mod.rs",
    "examples/policies.rs", "examples/measure.rs", "tests/upgrade.rs", "tests/tls_traffic.py",
    "scripts/verify-package.sh", "scripts/verify-telemetry.py", "docs/versions.md",
    "tests/versions/tcp.rs", "tests/versions/tls.rs", "tests/versions/exchange.rs",
    "tests/versions/check.py",
    "examples/common/host.rs", "docs/telemetry.md", "tests/telemetry.rs",
    "src/observe.rs", "src/telemetry.rs", "src/telemetry/logging.rs",
    "docs/logging.md", "tests/logging.rs",
    "src/upgrade/cache.rs", "examples/cache.rs",
    "docs/rollout.md", "examples/rollout.rs", "src/rollout.rs",
    "docs/deploy.md", "docs/latency.md",
    "src/rollout/confirmation.rs", "src/rollout/health.rs", "src/rollout/tests.rs",
    "src/rollout/routing.rs", "verification/routing/README.md", "verification/routing/verify.py",
    "verification/routing/Spec.lean", "verification/routing/Proof.lean",
    "verification/routing/request.json", "verification/routing/sources.json",
    "src/rollout/identity.rs", "verification/identity/README.md", "verification/identity/verify.py",
    "verification/identity/Spec.lean", "verification/identity/Proof.lean",
    "verification/identity/request.json", "verification/identity/sources.json",
    "src/rollout/promotion.rs", "verification/promotion/README.md", "verification/promotion/verify.py",
    "verification/promotion/Spec.lean", "verification/promotion/Proof.lean",
    "verification/promotion/request.json", "verification/promotion/sources.json",
    "verification/limits/README.md", "verification/limits/verify.py",
    "verification/limits/Spec.lean", "verification/limits/Proof.lean",
    "verification/limits/request.json", "verification/limits/sources.json",
    "verification/progress/README.md", "verification/progress/verify.py",
    "verification/progress/Spec.lean", "verification/progress/Proof.lean",
    "verification/progress/request.json", "verification/progress/sources.json",
    "verification/anneal.py", "verification/tls/README.md", "verification/tls/verify.py",
    "verification/tls/Spec.lean", "verification/tls/Proof.lean",
    "verification/tls/request.json", "verification/tls/sources.json",
}
expected.update({
    "rustls/README.md", "rustls/CHANGELOG.md", "rustls/LICENSE", "rustls/LICENSE-ISC", "rustls/LICENSE-APACHE",
    "rustls/LICENSE-MIT", "rustls/build.rs",
    "verification/README.md", "verification/release.py", "tests/verification.py",
    "verification/confirmation/README.md", "verification/confirmation/verify.py",
    "verification/confirmation/request.json", "verification/confirmation/sources.json",
    "verification/confirmation/Proof.lean", "verification/confirmation/Spec.lean",
})
sources = sorted(p.as_posix() for p in pathlib.Path("rustls/src").rglob("*.rs"))
expected.update(sources)
if revision:
    expected.add(".cargo_vcs_info.json")
with tarfile.open(archive) as crate:
    entries = crate.getmembers()
    actual = {m.name for m in entries}
    wanted = {f"{name}/{file}" for file in expected}
    if actual != wanted or len(entries) != len(actual) or not all(m.isfile() for m in entries):
        raise SystemExit(f"Unexpected package files {sorted(actual ^ wanted)}")
    crate.extractall(stage, filter="data")
src = pathlib.Path(stage) / name
if revision:
    vcs = json.loads((src / ".cargo_vcs_info.json").read_text())
    if vcs != {"git": {"sha1": revision}, "path_in_vcs": ""}:
        raise SystemExit("Package source does not match the reviewed commit")
    print("Source", revision)
for file in expected - {"Cargo.toml", "Cargo.toml.orig", "Cargo.lock", ".cargo_vcs_info.json"}:
    if (src / file).read_bytes() != pathlib.Path(file).read_bytes():
        raise SystemExit(f"Unexpected packaged content in {file}")
for trials in (src / "docs").glob("*.jsonl"):
    guide = "supervisor.md" if trials.name.startswith("rolling-") else "tls-measurements.md"
    measurements = (src / "docs" / guide).read_text()
    sha = hashlib.sha256(trials.read_bytes()).hexdigest()
    if not any(f"]({trials.name})" in row and sha in row for row in measurements.splitlines()):
        raise SystemExit(f"Trial data differs from the measurement guide for {trials.name}")
manifest = tomllib.loads((src / "Cargo.toml").read_text())
pkg = manifest["package"]
if pkg["name"] != "live-handoff" or pkg["repository"] != "https://github.com/eden-dev-inc/live-handoff":
    raise SystemExit("Unexpected public package identity")
if pkg["build"] != "rustls/build.rs":
    raise SystemExit("Unexpected TLS profile build script")
digest = hashlib.sha256()
for path in sources + ["rustls/build.rs"]:
    checksum = hashlib.sha256((src / path).read_bytes()).hexdigest()
    digest.update(f"{checksum}  {path.removeprefix('rustls/')}\n".encode())
if f"# {digest.hexdigest()}" not in (src / "rustls/README.md").read_text().splitlines():
    raise SystemExit("Embedded source differs from the documented comparison")
locked = tomllib.loads((src / "Cargo.lock").read_text())["package"]
if any(p["name"].startswith("live-handoff-") or p["name"] == "rustls" for p in locked):
    raise SystemExit("Unexpected separate TLS package in the distributed lockfile")
version = pkg["version"]
notes = (src / "CHANGELOG.md").read_text().splitlines()
latest = next((line for line in notes if line.startswith("### ")), None)
if latest != f"### {version}":
    raise SystemExit(f"Expected {version} as the first version in CHANGELOG.md")
provenance = (src / "docs/provenance.md").read_text()
if f"`live-handoff v{version}`" not in provenance or f"`../{name}`" not in provenance:
    raise SystemExit(f"Stale installation example in docs/provenance.md for {name}")
readme = (src / "README.md").read_text()
repository = pkg["repository"]
for required in (
    f"git clone {repository}.git",
    f"{repository}/blob/main/verification/confirmation/README.md)",
    f"{repository}/blob/main/docs/tls.md)",
    f"`{version}`",
):
    if required not in readme:
        raise SystemExit(f"Missing release reference in README.md: {required}")
# Registry examples use the manifest version, including optional TLS.
for guide, feature in (
    ("README.md", None), ("docs/cache.md", "shardmap"),
    ("docs/management.md", "management"), ("docs/supervisor.md", "supervisor"),
    ("docs/telemetry.md", "telemetry"), ("docs/logging.md", "logging"),
    ("docs/provenance.md", None), ("docs/tls.md", "tls"),
):
    lines = (src / guide).read_text().splitlines()
    declarations = [line for line in lines if line.startswith("live-handoff = ")]
    if guide == "docs/provenance.md":
        archive_dep = tomllib.loads(declarations.pop())["live-handoff"]
        checkout_dep = tomllib.loads(declarations.pop())["live-handoff"]
        if checkout_dep != {"path": "../live-handoff", "version": "=" + version}:
            raise SystemExit("Wrong source installation example")
        if archive_dep != {"path": f"../{name}", "version": "=" + version, "features": ["tls"]}:
            raise SystemExit("Wrong local archive example")
    if len(declarations) != 1:
        raise SystemExit(f"Expected one Live Handoff dependency in {guide}")
    dependency = tomllib.loads(declarations[0])["live-handoff"]
    wanted = {"version": "=" + version}
    if feature:
        wanted["features"] = [feature]
    if dependency != wanted:
        raise SystemExit(f"Unexpected dependency in {guide}, expected {wanted}")
tls_deps = ["aws-lc-rs", "pki-types", "subtle", "webpki", "zeroize"]
if pkg["license"] != "Apache-2.0" or set(manifest["dependencies"]) != {
    "rustix", "shardmap", "fast-telemetry", "eden_logger", *tls_deps,
}:
    raise SystemExit("Unexpected package license or dependency")
if manifest["features"] != {
    "default": [], "tls": [*(f"dep:{dep}" for dep in tls_deps), "rustix/event", "rustix/process"],
    "supervisor": ["rustix/event", "rustix/process", "rustix/param"],
    "management": ["dep:aws-lc-rs", "rustix/fs", "rustix/process"],
    "shardmap": ["dep:shardmap"], "telemetry": ["dep:fast-telemetry"],
    "logging": ["telemetry", "dep:eden_logger"],
} or not all(manifest["dependencies"][d]["optional"] for d in tls_deps):
    raise SystemExit("Unexpected feature contract")
dep = manifest["dependencies"]["shardmap"]
if not dep["optional"] or dep["default-features"] or dep["version"] != "=0.12.1" or set(dep["features"]) != {"codec", "succession"}:
    raise SystemExit("Unexpected ShardMap profile")
dep = manifest["dependencies"]["fast-telemetry"]
if not dep["optional"] or dep["default-features"] or dep["version"] != "=0.11.0" or set(dep["features"]) != {"macros", "runtime"}:
    raise SystemExit("Unexpected telemetry profile")
dep = manifest["dependencies"]["eden_logger"]
if not dep["optional"] or dep["default-features"] or dep["version"] != "=0.1.2" or dep["features"] != ["sink"]:
    raise SystemExit("Unexpected logging profile")
for dep in manifest["dependencies"].values():
    if set(dep) & {"git", "path", "registry", "registry-index"}:
        raise SystemExit("All dependencies must resolve from the public registry")
print(len(entries), "verified package files")
PY

python3 -IB "$stage/$name/verification/release.py" --check-source
python3 -IB "$stage/$name/tests/verification.py"
if [[ "$scope" == full || "$scope" == versions ]]; then
    # These external targets are outside cargo fmt's workspace. Use the
    # checkout's formatting rules even when the staging directory is not.
    rustfmt --edition 2024 --check --config-path "$PWD/rustfmt.toml" \
        "$stage/$name/tests/versions/tcp.rs" "$stage/$name/tests/versions/tls.rs"
fi

if [[ "$scope" == full || "$scope" == tls ]]; then
    # Build the embedded tests from the untouched archive. Check individual
    # outcomes so an accidentally disabled module cannot yield a green run.
    cargo test --locked --offline --lib --features tls \
        --manifest-path "$stage/$name/Cargo.toml" --target-dir "$stage/test-target" \
        -- handoff:: --test-threads=1 --format pretty --color never | tee "$stage/handoff-tests"
    python3 -IB - "$stage/handoff-tests" <<'PY'
from pathlib import Path
import sys

lines = Path(sys.argv[1]).read_text().splitlines()
cases = (
    "client::handoff::test::client_retains_per_connection_limits_and_clears_transfer_buffers",
    "handoff::buffers::test::bounded_envelope_rejects_oversize_counts_before_reserving",
    "handoff::buffers::test::inclusive_maximum_round_trips_and_an_extra_byte_refuses",
    "handoff::buffers::test::only_a_proper_prefix_of_a_supported_record_qualifies",
    "handoff::buffers::test::protects_exact_cursors_and_leaves_the_original_untouched",
    "handoff::buffers::test::refuses_over_budget_and_incomplete_or_ambiguous_input",
    "handoff::buffers::test::update_policy_preserves_legacy_bounds_and_rejects_ambiguous_progress",
    "server::handoff::test::a_short_write_retains_only_the_unsent_update_suffix",
    "server::handoff::test::damaged_or_incompatible_transfers_leave_the_source_intact",
)
for case in cases:
    if lines.count(f"test tls::rustls::{case} ... ok") != 1:
        raise SystemExit(f"Missing or repeated embedded test: {case}")
print("Verified", len(cases), "embedded TLS regression tests from the archive")
PY
fi

dependency="version = \"=$version\""
if [[ "$origin" == archive ]]; then
    dependency+=", path = \"../$name\""
fi
lock_consumer() {
    if [[ "$origin" == registry ]]; then
        cargo generate-lockfile
        cargo fetch --locked --quiet
    else
        cargo generate-lockfile --offline
    fi
}

# A release check also matches Cargo's registry checksum against the local archive.
verify_consumer() {
    local flags=()
    if [[ -n "${2:-}" ]]; then flags=(--features "$2"); fi
    cargo metadata --locked --offline --format-version 1 "${flags[@]}" >resolved.json
    python3 - "$name" "$1" "${2:-plain}" "$origin" "$package" "${3:-}" <<'PY'
import hashlib, json, pathlib, sys, tomllib
data = json.loads(pathlib.Path("resolved.json").read_text())
app = pathlib.Path.cwd()
expected = {app}
if sys.argv[4] == "archive":
    expected.add(app.parent / sys.argv[1])
else:
    lock = tomllib.loads((app / "Cargo.lock").read_text())
    [resolved] = [p for p in lock["package"] if p["name"] == "live-handoff"]
    expected_sha = sys.argv[6] or hashlib.sha256(pathlib.Path(sys.argv[5]).read_bytes()).hexdigest()
    if resolved["checksum"] != expected_sha:
        raise SystemExit("Published package differs from the local archive")
local = set()
tls = []
cache = []
telemetry = []
logger = []
nodes = {node["id"]: node for node in data["resolve"]["nodes"]}
for package in data["packages"]:
    if package["source"] is None:
        local.add(pathlib.Path(package["manifest_path"]).resolve().parent)
    elif package["source"] != "registry+https://github.com/rust-lang/crates.io-index":
        raise SystemExit("Unexpected dependency source")
    if package["name"] in {"fast-telemetry", "fast-telemetry-macros"}:
        telemetry.append((package["name"], package["version"], set(nodes[package["id"]]["features"])))
    if package["name"] in {"eden_logger", "eden_logger_macros"}:
        logger.append((package["name"], package["version"], set(nodes[package["id"]]["features"])))
    if package["name"] == "rustls" or package["name"].startswith("live-handoff-"):
        raise SystemExit("A second TLS package was resolved")
    if package["name"] in {"aws-lc-rs", "rustls-webpki", "rustls-pki-types"}:
        tls.append(package["name"])
    if package["name"] == "shardmap":
        cache.append((package["version"], set(nodes[package["id"]]["features"])))
features = set(sys.argv[3].split(","))
if "tls" in features:
    if sorted(tls) != ["aws-lc-rs", "rustls-pki-types", "rustls-webpki"]:
        raise SystemExit(f"Expected only the embedded TLS provider and PKI dependencies, got {tls}")
elif "management" in features:
    if tls != ["aws-lc-rs"]:
        raise SystemExit(f"Expected only the signing provider for management, got {tls}")
elif tls:
    raise SystemExit("TLS pulled in without opt-in")
if local != expected:
    raise SystemExit(f"Wrong local package origins {local}")
root = nodes[data["resolve"]["root"]]
if [d["name"] for d in root["deps"]] != ["live_handoff"]:
    raise SystemExit("Expected live-handoff as the only direct dependency")
# The release-pair workers identify themselves by their package version.
# Verify both the direct dependency and the actual files Cargo will compile.
if sys.argv[2] == "pair":
    import tarfile
    label, approved = sys.argv[1], sys.argv[6]
    version = label.removeprefix("live-handoff-")
    [lib] = [p for p in data["packages"] if p["name"] == "live-handoff"]
    [consumer] = [p for p in data["packages"] if p["id"] == root["id"]]
    if (lib["id"] != root["deps"][0]["pkg"] or lib["version"] != version
            or consumer["version"] != version):
        raise SystemExit("Expected exactly the requested library and worker versions")
    enabled = set(nodes[lib["id"]]["features"])
    if enabled != ({"default", "tls"} if "tls" in features else {"default"}):
        raise SystemExit(f"Wrong release-pair features {enabled}")
    directory = pathlib.Path(lib["manifest_path"]).resolve().parent
    if sys.argv[4] == "registry":
        # Cargo's downloaded archive and extracted source share the index ID.
        source = directory.parents[2] / "cache" / directory.parent.name / f"{label}.crate"
    else:
        source = pathlib.Path(sys.argv[5])
    if directory.name != label or hashlib.sha256(source.read_bytes()).hexdigest() != approved:
        raise SystemExit(f"Unexpected archive for {label}")
    files = {p.relative_to(directory).as_posix() for p in directory.rglob("*") if p.is_file()}
    if sys.argv[4] == "registry":
        files.discard(".cargo-ok")
    with tarfile.open(source) as archive:
        for member in archive:
            relative = member.name.removeprefix(label + "/")
            if (not member.isfile() or relative == member.name or relative not in files
                    or (directory / relative).read_bytes() != archive.extractfile(member).read()):
                raise SystemExit(f"Worker source differs from {label}")
            files.remove(relative)
    if files:
        raise SystemExit(f"Unexpected files in {label}")
    transport = "tls" if "tls" in features else "tcp"
    print(f"Verified {label} {sys.argv[4]} {transport} sha256={approved}")
if "logging" in features:
    if sorted(logger) != [("eden_logger", "0.1.2", {"sink"}), ("eden_logger_macros", "0.1.0", set())]:
        raise SystemExit(f"Unexpected Eden Logger dependency graph {logger}")
elif logger:
    raise SystemExit("Logging pulled in without opt-in")
if features & {"telemetry", "logging"}:
    if sorted(telemetry) != [("fast-telemetry", "0.11.0", {"macros", "runtime"}), ("fast-telemetry-macros", "0.11.0", set())]:
        raise SystemExit(f"Unexpected telemetry dependency graph {telemetry}")
elif telemetry:
    raise SystemExit("Telemetry pulled in without opt-in")
if sys.argv[2] == "cache":
    if len(cache) != 1 or cache[0][0] != "0.12.1" or not {"codec", "succession"} <= cache[0][1] or "default" in cache[0][1]:
        raise SystemExit("Expected the published ShardMap 0.12.1 cache profile")
elif cache:
    raise SystemExit("TCP-only consumer unexpectedly depends on ShardMap")
PY
}

# Generate applications outside the producer's workspace. Each declares just
# one dependency. Keep a separate executable for every build and transport.
cd "$stage"
build_version_worker() (
    side=$1
    mkdir "pair-$side"
    cd "pair-$side"
    candidate=$name
    if [[ "$side" == a ]]; then
        origin=registry
        version=$2
        name=live-handoff-$version
        dependency="version = \"=$version\""
        checksum=$3
    else
        checksum=$(sha256sum "$package" | cut -d' ' -f1)
    fi
    cat >Cargo.toml <<EOF
[package]
name = "cycle-$side"
version = "$version"
edition = "2024"
rust-version = "1.93"
[workspace]
[dependencies]
live-handoff = { $dependency }
[features]
tls = ["live-handoff/tls"]
[[bin]]
name = "tcp-$side"
path = "../$candidate/tests/versions/tcp.rs"
[[bin]]
name = "tls-$side"
path = "../$candidate/tests/versions/tls.rs"
required-features = ["tls"]
EOF
    lock_consumer
    for transport in tcp tls; do
        flags=()
        features=""
        if [[ "$transport" == tls ]]; then
            features=tls
            flags=(--features tls)
        fi
        verify_consumer pair "$features" "$checksum"
        cargo build --locked --offline --release --bin "$transport-$side" \
            "${flags[@]}" --target-dir "$stage/tls"
        cp "$stage/tls/release/$transport-$side" "$transport"
    done
)

compare_release() {
    local reference=$1
    build_version_worker a "$reference" "$2"
    timeout 120s python3 -IB "$name/tests/versions/check.py" "$reference" "$version"
    mv pair-a "pair-a-$reference"
}

if [[ "$scope" == full || "$scope" == versions ]]; then
    # Use the same candidate executables with the previous release and
    # the original single-crate baseline. Both use the one-shot protocol.
    build_version_worker b
    compare_release 0.6.6 9d11d65a4cdd6e87025af8d051c73d37db91bc8647da3c499f181ffc4fd886c7
    compare_release 0.8.0 9922cf722ddc3b1451fb2769320fcc86ec42eb05afe4fd8ed6638ebdab68c921
    if [[ "$scope" == versions ]]; then exit 0; fi
fi

for side in a b; do
    mkdir "$side"
    cp -R "$name/examples" "$side/"
    rm "$side/examples/cache.rs"
    app_version=1.0.0
    if [[ "$side" == b ]]; then app_version=2.0.0; fi
    cat >"$side/Cargo.toml" <<EOF
[package]
name = "upgrade-demo-$side"
version = "$app_version"
edition = "2024"
rust-version = "1.93"
[workspace]
[features]
telemetry = ["live-handoff/telemetry"]
logging = ["telemetry", "live-handoff/logging"]
tls = ["live-handoff/tls"]
management = ["live-handoff/management"]
supervisor = ["live-handoff/supervisor"]
[[example]]
name = "rolling"
required-features = ["supervisor"]
[[example]]
name = "managed"
required-features = ["management"]
[[example]]
name = "tls"
required-features = ["tls"]
[dependencies]
live-handoff = { $dependency }
EOF
    (
        cd "$side"
        lock_consumer
        verify_consumer tcp
        if [[ "$scope" == full || "$scope" == rolling || "$scope" == rolling_latency ]]; then
            profiles=(plain)
            if [[ "$scope" == rolling_latency ]]; then
                profiles=(telemetry)
            elif [[ "$side" == a ]]; then
                profiles+=(telemetry logging)
            fi
            for profile in "${profiles[@]}"; do
                features=supervisor
                if [[ "$profile" != plain ]]; then features+=",$profile"; fi
                verify_consumer tcp "$features"
                cargo build --locked --offline --example rolling --release --features "$features" --target-dir "$stage/tls"
                cp "$stage/tls/release/examples/rolling" "rolling-$profile"
            done
            if [[ "$scope" != full ]]; then exit 0; fi
        fi
        if [[ "$scope" == full || "$scope" == managed ]]; then
            verify_consumer tcp management
            cargo build --locked --offline --example managed --release --features management --target-dir "$stage/tls"
            cp "$stage/tls/release/examples/managed" managed
            if [[ "$side" == a ]]; then
                for profile in telemetry logging; do
                    verify_consumer tcp "management,$profile"
                    cargo build --locked --offline --example managed --release --features "management,$profile" --target-dir "$stage/tls"
                    cp "$stage/tls/release/examples/managed" "managed-$profile"
                done
            fi
            if [[ "$scope" == managed ]]; then exit 0; fi
        fi
        if [[ "$scope" == full || "$scope" == tls ]]; then
            for profile in plain telemetry logging; do
                features=tls
                if [[ "$profile" != plain ]]; then features+=",$profile"; fi
                verify_consumer tcp "$features"
                cargo build --locked --offline --example tls --release --features "$features" --target-dir "$stage/tls"
                cp "$stage/tls/release/examples/tls" "worker-$profile"
            done
        fi
        if [[ "$scope" == full || "$scope" == tls_latency ]]; then
            # Only the load generator needs rustix to receive a batch of
            # descriptors. Keep the single-dependency applications unchanged.
            mkdir ../"load-$side"
            cp -R examples ../"load-$side/"
            cp Cargo.toml ../"load-$side/"
            (
                cd ../"load-$side"
                cat >>Cargo.toml <<'EOF'
[dev-dependencies]
rustix = { version = "1.1.6", features = ["event", "net", "time"] }
[[example]]
name = "tls-load"
path = "examples/common/tls_load.rs"
required-features = ["tls", "telemetry"]
EOF
                lock_consumer
                cargo build --locked --offline --example tls-load --release --features tls,telemetry --target-dir "$stage/tls"
                cp "$stage/tls/release/examples/tls-load" worker
            )
        fi
        if [[ "$scope" == tls || "$scope" == tls_latency ]]; then exit 0; fi
        if [[ "$scope" == canary ]]; then
            cargo build --locked --offline --example rollout --release --target-dir target
        elif [[ "$scope" == latency ]]; then
            cargo build --locked --offline --example rollout --example measure --release --target-dir target
        else
            cargo build --locked --offline --examples --release --target-dir target
        fi
        cargo tree --locked --offline --depth 1
    )
done
if [[ "$scope" == rolling_latency ]]; then
    python3 -IB "$name/scripts/measure-rolling.py" a/rolling-telemetry b/rolling-telemetry "$@"
    exit 0
fi
if [[ "$scope" == full || "$scope" == rolling ]]; then
    EDEN_LOG_LEVEL='debug;info;warn;error' python3 -IB "$name/scripts/verify-telemetry.py" rolling
    if [[ "$scope" == rolling ]]; then exit 0; fi
fi
if [[ "$scope" == full || "$scope" == managed ]]; then
    # The release signer is a separate process. Remove the throwaway key
    # before the service handles any operator actions.
    mkdir -m700 staging
    openssl genpkey -algorithm ED25519 -out signing.pem
    openssl pkey -in signing.pem -pubout -outform DER | tail -c 32 > public.key
    a/managed --manifest b/managed > message
    openssl pkeyutl -sign -rawin -inkey signing.pem -in message -out signature
    rm signing.pem
    python3 -IB "$name/scripts/verify-telemetry.py" managed
    test -z "$(ls -A staging)"
    if [[ "$scope" == managed ]]; then exit 0; fi
fi
if [[ "$scope" == full || "$scope" == tls ]]; then
    timeout 60s python3 -IB "$name/tests/tls_traffic.py"
    for profile in plain logging; do
        timeout 180s python3 -IB "$name/tests/tls_recovery.py" "a/worker-$profile" "b/worker-$profile" "$profile"
    done
    for profile in plain telemetry logging pressure; do
        binary=$profile
        if [[ "$binary" == pressure ]]; then binary=logging; fi
        sha256sum "a/worker-$binary" "b/worker-$binary"
        timeout 180s python3 -I "$name/scripts/verify-tls.py" "a/worker-$binary" "b/worker-$binary" "$profile"
    done
fi
if [[ "$scope" == tls_latency ]]; then
    python3 -I "$name/scripts/measure-tls.py" load-a/worker load-b/worker "$@"
    exit 0
fi
if [[ "$scope" == full ]]; then
    # Check overlap and ownership on both sides without imposing a CI timing target.
    timeout 180s python3 -I "$name/scripts/measure-tls.py" load-a/worker load-b/worker \
        --connections 1 12 --group-size 4 --max-active 1 2 --trials 1 --check-slow --check-groups
fi
if [[ "$scope" == tls ]]; then exit 0; fi
a=$stage/a/target/release/examples
b=$stage/b/target/release/examples
if cmp -s "$a/rollout" "$b/rollout"; then
    echo "Expected independent handler builds" >&2
    exit 1
fi
sha256sum "$a/rollout" "$b/rollout"
# Keep each original decision for comparison with the instrumented application.
plain() {
    local case_name=$1
    shift
    if ! timeout 60s "$@" 2>"$case_name.err" | tee "$case_name.out"; then
        cat "$case_name.err" >&2
        return 1
    fi
    cat "$case_name.err" >&2
}

modes=(canary)
if [[ "$scope" == full || "$scope" == telemetry ]]; then modes+=(promote rollback expire fail cancel); fi
for mode in "${modes[@]}"; do
    if [[ "$scope" == latency ]]; then echo "TRIAL 1"; fi
    echo "Rollout $mode"
    plain "$mode" "$a/rollout" "$mode" "$b/rollout"
    python3 - "$mode" "$stage/$mode.out" "$stage/$name/docs/rollout.md" <<'PY'
from pathlib import Path
import sys

mode, path, guide = sys.argv[1:]
lines = Path(path).read_text().splitlines()
expected = [(1, 1), (3, 2), (2, 1)]
if mode == "canary":
    expected += [(4, 1), (5, 2), (6, 1), (7, 1)]
    if lines[-1:] != ["phase=RolledBack requests=7"]:
        raise SystemExit("Canary rollback did not finish")
    transcript = "\n".join(lines)
    if f"```text\n{transcript}\n```" not in Path(guide).read_text():
        raise SystemExit("Packaged rollout transcript differs from the two-build run")
elif mode == "fail":
    expected += [(7, 2), (5, 1)]
    if lines[-1:] != ["phase=RolledBack requests=5"]:
        raise SystemExit("Application failure did not preserve the client for rollback")
elif mode == "cancel":
    expected += [(5, 1)]
    if lines[-1:] != ["phase=RolledBack requests=4"]:
        raise SystemExit("Cancellation did not leave exactly four completed replies")
else:
    expected += [(4, 2)]
    expected += [(5, 2), (6, 2)] if mode == "promote" else [(5, 1)]
replies = []
for request, version in expected:
    handler = "Source" if version == 1 else "Candidate"
    result = 255 if (request, version) == (7, 2) else request + version
    replies.append(f"request={request} handler={handler} build={version} result={result}")
if lines[:-1] != ["prepared A=1 B=2", *replies]:
    raise SystemExit(f"Unexpected handler, reply order or count for {mode}")
PY
done
if [[ "$scope" == canary ]]; then exit 0; fi
if [[ "$scope" == latency ]]; then
    sha256sum "$a/measure" "$b/measure"
    timeout 60s "$a/measure" "$b/measure"
    for trial in {2..11}; do
        echo "TRIAL $trial"
        timeout 30s "$a/rollout" canary "$b/rollout" | tee "$stage/repeat.out"
        cmp "$stage/canary.out" "$stage/repeat.out"
        timeout 60s "$a/measure" "$b/measure"
    done
    exit 0
fi
for app in server proxy; do
    if cmp -s "$a/$app" "$b/$app"; then
        echo "Expected distinct application builds for $app" >&2
        exit 1
    fi
    sha256sum "$a/$app" "$b/$app"
    for mode in handoff refuse abort; do
        plain "$app-$mode" "$a/$app" "$mode" "$b/$app"
    done
done
for policy in drain timeout stragglers recycle; do
    plain "policies-$policy" "$a/policies" "$policy" "$b/policies"
done
plain groups "$a/groups"
plain measure "$a/measure" "$b/measure"
# Exercise the optional registry dependency in two fresh applications.
for side in a b; do
    app="cache-$side"
    mkdir -p "$app/src/common"
    cp "$name/examples/cache.rs" "$app/src/main.rs"
    cp "$name/examples/common/host.rs" "$app/src/common/"
    app_version=1.0.0
    if [[ "$side" == b ]]; then app_version=2.0.0; fi
    cat >"$app/Cargo.toml" <<EOF
[package]
name = "$app"
version = "$app_version"
edition = "2024"
rust-version = "1.93"
[workspace]
[features]
telemetry = ["live-handoff/telemetry"]
logging = ["telemetry", "live-handoff/logging"]
[dependencies]
live-handoff = { $dependency, features = ["shardmap"] }
EOF
    (
        cd "$app"
        lock_consumer
        verify_consumer cache
        cargo build --locked --offline --release --target-dir target
        cargo tree --locked --offline --depth 1
    )
done
a=cache-a/target/release/cache-a
b=cache-b/target/release/cache-b
if cmp -s "$a" "$b"; then
    echo "Expected independent cache application builds" >&2
    exit 1
fi
sha256sum "$a" "$b"
for mode in handoff interrupt abandon abort refuse; do
    plain "cache-$mode" "$a" "$mode" "$b"
done

# Rebuild each side with the same lock, changing only the host's opt-in.
# The verifier runs the same requests and compares decisions and measurements.
for profile in telemetry logging; do
    echo "Verify $profile"
    for side in a b; do
        (
            cd "$side"
            verify_consumer tcp "$profile"
            cargo build --locked --offline --features "$profile" --release --examples --target-dir target
            sha256sum target/release/examples/{rollout,server,proxy,policies,measure,groups}
        )
        (
            cd "cache-$side"
            verify_consumer cache "$profile"
            cargo build --locked --offline --features "$profile" --release --target-dir target
            sha256sum "target/release/cache-$side"
        )
    done
    EDEN_LOG_LEVEL='debug;info;warn;error' python3 -I "$name/scripts/verify-telemetry.py" "$profile"
done
echo "Consumer checks passed for $name ($origin)"
