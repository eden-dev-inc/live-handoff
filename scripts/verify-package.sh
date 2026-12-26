#!/usr/bin/env bash
# Verify both packages with isolated single-dependency applications.
set -euo pipefail
umask 077
# The benchmark accepts workload flags after its selector.
if [[ "${1:-}" == --tls-latency ]]; then
    scope=tls_latency
    shift
else
    case "$#:${1:-}" in
        0:) scope=full ;;
        1:--canary) scope=canary ;;
        1:--tls) scope=tls ;;
        1:--latency) scope=latency ;;
        1:--telemetry) scope=telemetry ;;
        *) echo "usage: $0 [--canary|--tls|--latency|--telemetry|--tls-latency [options]]" >&2; exit 2 ;;
    esac
fi
cd "$(dirname "$0")/.."
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
meta=$(cargo metadata --locked --no-deps --format-version=1)
version_of() {
    python3 -c 'import json, sys; [version] = [p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == sys.argv[1]]; print(version)' "$1" <<<"$meta"
}
version=$(version_of live-handoff)
fork=live-handoff-rustls-$(version_of live-handoff-rustls)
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
if [[ "$scope" == full || "$scope" == tls ]]; then
    cargo build --lib --locked --features tls,telemetry
    rustdoc --edition 2024 --test docs/telemetry.md --cfg 'feature="tls"' \
        --extern live_handoff="$target/debug/liblive_handoff.rlib" -L "dependency=$target/debug/deps"
    cargo build --lib --locked --features tls
    rustdoc --edition 2024 --test docs/tls.md \
        --extern live_handoff="$target/debug/liblive_handoff.rlib" -L "dependency=$target/debug/deps"
fi
# Cargo stages both workspace packages before their first registry release.
cargo package --workspace --locked
archive=$target/package/$fork.crate
sha256sum "$package" "$archive"
stat -c '%s bytes' "$package" "$archive"

python3 - "$package" "$stage" "$name" "$revision" "$archive" "$fork" <<'PY'
import hashlib
import json
import pathlib
import sys
import tarfile
import tomllib

archive, stage, name, revision, tls_archive, fork = sys.argv[1:]
with tarfile.open(tls_archive) as crate:
    members = crate.getmembers()
    files = {"Cargo.toml", "Cargo.toml.orig", "Cargo.lock", "README.md", "CHANGELOG.md",
             "LICENSE", "LICENSE-ISC", "LICENSE-APACHE", "LICENSE-MIT", "build.rs"}
    files.update(str(p.relative_to("rustls")) for p in pathlib.Path("rustls/src").rglob("*.rs"))
    if revision:
        files.add(".cargo_vcs_info.json")
    if sorted(m.name for m in members) != sorted(f"{fork}/{f}" for f in files) or not all(m.isfile() for m in members):
        raise SystemExit("Unexpected TLS package contents")
    crate.extractall(stage, filter="data")
tls = pathlib.Path(stage) / fork
if revision:
    vcs = json.loads((tls / ".cargo_vcs_info.json").read_text())
    if vcs["git"]["sha1"] != revision or vcs["git"].get("dirty") or vcs["path_in_vcs"] != "rustls":
        raise SystemExit("TLS package does not match the reviewed commit")
for path in files - {"Cargo.toml", "Cargo.toml.orig", "Cargo.lock", ".cargo_vcs_info.json"}:
    if (tls / path).read_bytes() != (pathlib.Path("rustls") / path).read_bytes():
        raise SystemExit(f"Unexpected TLS package content in {path}")
digest = hashlib.sha256()
for path in sorted(f for f in files if f.startswith("src/")) + ["build.rs"]:
    checksum = hashlib.sha256((tls / path).read_bytes()).hexdigest()
    digest.update(f"{checksum}  {path}\n".encode())
if f"# {digest.hexdigest()}" not in (tls / "README.md").read_text().splitlines():
    raise SystemExit("TLS source digest differs from the published comparison")
fork_manifest = tomllib.loads((tls / "Cargo.toml").read_text())
fork_pkg = fork_manifest["package"]
if (fork_pkg["name"] != "live-handoff-rustls" or fork_pkg["license"] != "Apache-2.0 OR ISC OR MIT"
        or fork != f"live-handoff-rustls-{fork_pkg['version']}"):
    raise SystemExit("Unexpected TLS package identity")
expected = {
    "Cargo.toml", "Cargo.toml.orig", "Cargo.lock", "README.md", "LICENSE",
    "CHANGELOG.md", "CONTRIBUTING.md", "SECURITY.md",
    "docs/cache.md", "docs/memory.md", "docs/policies.md", "docs/provenance.md", "docs/recovery.md",
    "scripts/measure-tls.py", "examples/common/tls_fixture.rs", "examples/common/tls_load.rs",
    "docs/tls-measurements.md", "docs/tls-trials.jsonl", "docs/tls-live-trials.jsonl", "docs/tcp-trials.csv",
    "src/tls.rs", "docs/tls.md", "examples/tls.rs", "scripts/verify-tls.py",
    "src/lib.rs", "src/gate.rs", "src/upgrade.rs", "src/wire.rs", "src/flow.rs",
    "examples/server.rs", "examples/proxy.rs", "examples/common/mod.rs",
    "examples/policies.rs", "examples/measure.rs", "tests/upgrade.rs", "tests/tls_traffic.py",
    "scripts/verify-package.sh", "scripts/verify-telemetry.py",
    "examples/common/host.rs", "docs/telemetry.md", "tests/telemetry.rs",
    "src/observe.rs", "src/telemetry.rs", "src/telemetry/logging.rs",
    "docs/logging.md", "tests/logging.rs",
    "src/upgrade/cache.rs", "examples/cache.rs",
    "docs/rollout.md", "examples/rollout.rs", "src/rollout.rs",
    "docs/deploy.md", "docs/latency.md", "docs/latency.csv",
    "src/rollout/confirmation.rs", "src/rollout/health.rs", "src/rollout/tests.rs",
    "verification/anneal.py", "verification/tls/README.md", "verification/tls/verify.py",
    "verification/tls/Spec.lean", "verification/tls/Proof.lean",
    "verification/tls/request.json", "verification/tls/sources.json",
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
    f"git clone {repository}.git",
    f"{repository}/blob/main/verification/confirmation/README.md)",
    f"{repository}/blob/main/docs/tls.md)",
    f"`{version}`",
):
    if required not in readme:
        raise SystemExit(f"Missing release reference in README.md: {required}")
# Registry examples target the published version. Source guides use this candidate.
for guide, feature in (
    ("README.md", None), ("docs/cache.md", "shardmap"),
    ("docs/telemetry.md", "telemetry"), ("docs/logging.md", "logging"),
    ("docs/provenance.md", None), ("docs/tls.md", "tls"),
):
    lines = (src / guide).read_text().splitlines()
    declarations = [line for line in lines if line.startswith("live-handoff = ")]
    if guide == "docs/provenance.md":
        archive_dep = tomllib.loads(declarations.pop())["live-handoff"]
        if archive_dep != {"path": f"../{name}", "version": "=" + version, "features": ["tls"]}:
            raise SystemExit("Wrong candidate archive example")
    if len(declarations) != 1:
        raise SystemExit(f"Expected one Live Handoff dependency in {guide}")
    dependency = tomllib.loads(declarations[0])["live-handoff"]
    wanted = {"version": "=0.4.4"}
    if guide in {"docs/provenance.md", "docs/tls.md"}:
        wanted = {"version": "=" + version, "path": "../live-handoff"}
    if feature:
        wanted["features"] = [feature]
    if dependency != wanted:
        raise SystemExit(f"Unexpected dependency in {guide}, expected {wanted}")
if manifest["package"]["license"] != "Apache-2.0" or set(manifest["dependencies"]) != {"rustix", "rustls", "shardmap", "fast-telemetry", "eden_logger"}:
    raise SystemExit("Unexpected package license or dependency")
if manifest["features"] != {
    "default": [], "tls": ["dep:rustls"], "shardmap": ["dep:shardmap"], "telemetry": ["dep:fast-telemetry"],
    "logging": ["telemetry", "dep:eden_logger"],
}:
    raise SystemExit("Unexpected feature contract")
dep = manifest["dependencies"]["rustls"]
if dep != {"package": fork_pkg["name"], "version": "=" + fork_pkg["version"],
           "features": ["native-handoff"], "optional": True, "default-features": False}:
    raise SystemExit("Unexpected TLS dependency or features")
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

# Check that the distributed verifier can match the separately packaged fork.
python3 -IB "$stage/$name/verification/tls/verify.py" --fork "$stage/$fork" --check-source

# Only the application and the exact unpacked releases may come from disk.
verify_consumer() {
    local flags=()
    if [[ -n "${2:-}" ]]; then flags=(--features "$2"); fi
    cargo metadata --locked --offline --format-version 1 "${flags[@]}" >resolved.json
    python3 - "$name" "$1" "${2:-plain}" "$fork" <<'PY'
import json, pathlib, sys
data = json.loads(pathlib.Path("resolved.json").read_text())
app = pathlib.Path.cwd()
expected = {app, app.parent / sys.argv[1]}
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
    if package["name"] in {"live-handoff-rustls", "rustls", "aws-lc-rs"}:
        tls.append(package["name"])
        if package["name"] == "live-handoff-rustls":
            if set(nodes[package["id"]]["features"]) != {"native-handoff", "aws-lc-rs", "aws_lc_rs", "std"}:
                raise SystemExit("Unexpected TLS provider or features")
    if package["name"] == "shardmap":
        cache.append((package["version"], set(nodes[package["id"]]["features"])))
features = set(sys.argv[3].split(","))
if "tls" in features:
    expected.add(app.parent / sys.argv[4])
    if sorted(tls) != ["aws-lc-rs", "live-handoff-rustls"]:
        raise SystemExit(f"Expected only the packaged TLS fork and provider, got {tls}")
elif tls:
    raise SystemExit("TLS pulled in without opt-in")
if local != expected:
    raise SystemExit(f"Wrong local package origins {local}")
root = nodes[data["resolve"]["root"]]
if [d["name"] for d in root["deps"]] != ["live_handoff"]:
    raise SystemExit("Expected live-handoff as the only direct dependency")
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
[patch.crates-io]
live-handoff-rustls = { path = "../$fork" }
[features]
telemetry = ["live-handoff/telemetry"]
logging = ["telemetry", "live-handoff/logging"]
tls = ["live-handoff/tls"]
[[example]]
name = "tls"
required-features = ["tls"]
[dependencies]
live-handoff = { path = "../$name", version = "=$version" }
EOF
    (
        cd "$side"
        cargo generate-lockfile --offline
        verify_consumer tcp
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
                cargo generate-lockfile --offline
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
if [[ "$scope" == full || "$scope" == tls ]]; then
    timeout 60s python3 -IB "$name/tests/tls_traffic.py"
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
        --connections 1 8 --group-size 4 --trials 1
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
[patch.crates-io]
live-handoff-rustls = { path = "../$fork" }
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
