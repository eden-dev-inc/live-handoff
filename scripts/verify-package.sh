#!/usr/bin/env bash
# Verify the shipped crate with isolated TCP-only and retained-cache applications.
set -euo pipefail
umask 077
case "$#:${1:-}" in
    0:) scope=full ;;
    1:--canary) scope=canary ;;
    1:--latency) scope=latency ;;
    1:--telemetry) scope=telemetry ;;
    *) echo "usage: $0 [--canary|--latency|--telemetry]" >&2; exit 2 ;;
esac
cd "$(dirname "$0")/.."
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
meta=$(cargo metadata --locked --no-deps --format-version=1)
version=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["packages"][0]["version"])' <<<"$meta")
target=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])' <<<"$meta")
name=live-handoff-$version
package=$target/package/$name.crate
revision=""
if [[ -d .git || -f .git ]]; then
    test -z "$(git status --porcelain --untracked-files=all)"
    revision=$(git rev-parse HEAD)
fi
cargo build --lib --locked
cargo fetch --locked
for md in README.md docs/policies.md docs/rollout.md docs/deploy.md; do
    rustdoc --edition 2024 --test "$md" \
        --extern live_handoff="$target/debug/liblive_handoff.rlib" -L "dependency=$target/debug/deps"
done
if [[ "$scope" == full || "$scope" == telemetry ]]; then
    for profile in telemetry logging; do
        cargo build --lib --locked --features "$profile"
        rustdoc --edition 2024 --test "docs/$profile.md" \
            --extern live_handoff="$target/debug/liblive_handoff.rlib" -L "dependency=$target/debug/deps"
    done
fi
cargo package --locked
sha256sum "$package"
stat -c '%s bytes' "$package"

python3 - "$package" "$stage" "$name" "$revision" <<'PY'
import json
import pathlib
import sys
import tarfile
import tomllib

archive, stage, name, revision = sys.argv[1:]
expected = {
    "Cargo.toml", "Cargo.toml.orig", "Cargo.lock", "README.md", "LICENSE",
    "CHANGELOG.md", "CONTRIBUTING.md", "SECURITY.md",
    "docs/cache.md", "docs/memory.md", "docs/policies.md", "docs/provenance.md", "docs/recovery.md",
    "src/lib.rs", "src/gate.rs", "src/upgrade.rs", "src/wire.rs", "src/flow.rs",
    "examples/server.rs", "examples/proxy.rs", "examples/common/mod.rs",
    "examples/policies.rs", "examples/measure.rs", "tests/upgrade.rs",
    "scripts/verify-package.sh", "scripts/verify-telemetry.py",
    "examples/common/host.rs", "docs/telemetry.md", "tests/telemetry.rs",
    "src/observe.rs", "src/telemetry.rs", "src/telemetry/logging.rs",
    "docs/logging.md", "tests/logging.rs",
    "src/upgrade/cache.rs", "examples/cache.rs",
    "docs/rollout.md", "examples/rollout.rs", "src/rollout.rs",
    "docs/deploy.md", "docs/latency.md", "docs/latency.csv",
    "src/rollout/confirmation.rs", "src/rollout/health.rs", "src/rollout/tests.rs",
}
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
    git = json.loads((src / ".cargo_vcs_info.json").read_text())["git"]
    if git["sha1"] != revision or git.get("dirty"):
        raise SystemExit("Package source does not match the reviewed commit")
    print("Source", revision)
for file in expected - {"Cargo.toml", "Cargo.toml.orig", "Cargo.lock", ".cargo_vcs_info.json"}:
    if (src / file).read_bytes() != pathlib.Path(file).read_bytes():
        raise SystemExit(f"Unexpected packaged content in {file}")
manifest = tomllib.loads((src / "Cargo.toml").read_text())
pkg = manifest["package"]
if pkg["name"] != "live-handoff" or pkg["repository"] != "https://github.com/eden-dev-inc/live-handoff":
    raise SystemExit("Unexpected public package identity")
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
    f"git clone --branch v{version} {repository}.git",
    f"https://crates.io/crates/live-handoff/{version})",
    f"{repository}/blob/v{version}/verification/confirmation/README.md)",
):
    if required not in readme:
        raise SystemExit(f"Missing release reference in README.md: {required}")
# Registry examples must work without a local checkout. Only the separate
# source instructions in the provenance guide use a path dependency.
for guide, feature in (
    ("README.md", None), ("docs/cache.md", "shardmap"),
    ("docs/telemetry.md", "telemetry"), ("docs/logging.md", "logging"),
    ("docs/provenance.md", None),
):
    lines = (src / guide).read_text().splitlines()
    declarations = [line for line in lines if line.startswith("live-handoff = ")]
    if len(declarations) != 1:
        raise SystemExit(f"Expected one Live Handoff dependency in {guide}")
    dependency = tomllib.loads(declarations[0])["live-handoff"]
    wanted = {"version": "=" + version}
    if guide == "docs/provenance.md":
        wanted["path"] = "../live-handoff"
    if feature:
        wanted["features"] = [feature]
    if dependency != wanted:
        raise SystemExit(f"Unexpected dependency in {guide}, expected {wanted}")
if manifest["package"]["license"] != "Apache-2.0" or set(manifest["dependencies"]) != {"rustix", "shardmap", "fast-telemetry", "eden_logger"}:
    raise SystemExit("Unexpected package license or dependency")
if manifest["features"] != {
    "default": [], "shardmap": ["dep:shardmap"], "telemetry": ["dep:fast-telemetry"],
    "logging": ["telemetry", "dep:eden_logger"],
}:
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

# Verify the sources Cargo actually selected. Only the application and the
# exact unpacked release may come from disk, even in cache-enabled builds.
verify_consumer() {
    local flags=()
    if [[ -n "${2:-}" ]]; then flags=(--features "$2"); fi
    cargo metadata --locked --offline --format-version 1 "${flags[@]}" >resolved.json
    python3 - "$name" "$1" "${2:-plain}" <<'PY'
import json, pathlib, sys
data = json.loads(pathlib.Path("resolved.json").read_text())
app = pathlib.Path.cwd()
expected = {app, app.parent / sys.argv[1]}
local = set()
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
    if package["name"] == "shardmap":
        cache.append((package["version"], set(nodes[package["id"]]["features"])))
if local != expected:
    raise SystemExit(f"Wrong local package origins {local}")
root = nodes[data["resolve"]["root"]]
if [d["name"] for d in root["deps"]] != ["live_handoff"]:
    raise SystemExit("Expected live-handoff as the only direct dependency")
if sys.argv[3] == "logging":
    if sorted(logger) != [("eden_logger", "0.1.2", {"sink"}), ("eden_logger_macros", "0.1.0", set())]:
        raise SystemExit(f"Unexpected Eden Logger dependency graph {logger}")
elif logger:
    raise SystemExit("Logging pulled in without opt-in")
if sys.argv[3] in {"telemetry", "logging"}:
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
# the one unpacked crate. Separate targets prevent reuse of the first binary.
cd "$stage"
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
[dependencies]
live-handoff = { path = "../$name", version = "=$version" }
EOF
    (
        cd "$side"
        cargo generate-lockfile --offline
        verify_consumer tcp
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
live-handoff = { path = "../$name", version = "=$version", features = ["shardmap"] }
EOF
    (
        cd "$app"
        cargo generate-lockfile --offline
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
            sha256sum target/release/examples/{rollout,server,proxy,policies,measure}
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
echo "Packaged consumer checks passed for $name"
