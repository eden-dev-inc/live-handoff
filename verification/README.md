# Verify a release of Live Handoff

A release needs two kinds of evidence for the same crate. Lean checks the selected Rust decisions below. Separate applications built from the package check the worker and socket effects. Neither Anneal nor Lean is a runtime dependency.

## What the kernel checks

Each proof relates a Rust function captured by Anneal to its Lean specification. The decision is compiled in a small library with the same Rust source. Source pins also cover related callers. The proofs establish the decision for valid inputs under the specified memory model. A pinned caller still needs review and integration tests.

| Selected function | Checked behavior | Required caller input | Edit that must fail |
| --- | --- | --- | --- |
| [`admission::allows`](admission/README.md) | Both the rollout ID and signed release number increase | Last reserved ID and serving release | Reuse a reserved ID or reinstall the same release |
| [`custody::decide`](custody/README.md) | Only the matching owner on the authorized side of release can reopen a route | Exact worker identities, confirmed resume or activation and observed source exit | Accept stale evidence, resume after release or promote before release |
| [`capacity::allows`](capacity/README.md) | Another group can start exactly when both the roster and concurrency limit allow the next increment | Current issued and unresolved counts, including uncertain transfers | Admit another group when already at the limit |
| [`limits::fits`](limits/README.md) | Three inclusive queue limits over six unsigned 64-bit values | Correct queue lengths and per-queue caps | Let one queue excuse excess on another |
| [`progress::valid`](progress/README.md) | Pending output, write position and update size agree for the supplied output type | Correct generation and output provenance | Permit an ambiguous deferred reply |
| [`activation::decide`](tls/README.md) | Both TLS workers follow the 14 setup, release, signal and activation cases | Authentic events, real exit and current authorization | Install before exit, or resume after a failed send |
| [`routing::decide`](routing/README.md) | Assign the next request without moving an active one, across 64 input combinations | Serialized admission and truthful membership and health | Reassign a busy connection |
| [`identity::decide`](identity/README.md) | Require the same profile and either a newer or an exact ID over four unsigned 64-bit values | Unique operation IDs and the applicable comparison rule | Accept a later ID for a pending report |
| [`promotion::decide`](promotion/README.md) | Seal admission and promote only when permitted, across 96 combinations | Accurate phase, eligibility, deadline, health and in-flight count | Promote before the last request finishes |
| [`confirmation::decide`](confirmation/README.md) | Apply only an exact owner report, including all 12 pending and uncertain cases | Authenticated owner report for the current operation | Reopen the source after uncertainty, or accept a stale confirmation |

The [pool](custody/Spec.lean), [routing](routing/Spec.lean), [transfer](confirmation/Spec.lean) and [TLS](tls/Spec.lean) models reason about sequences of decisions. The host must translate observations into those inputs and carry out each returned action exactly once. Review each suite's guide for its assumptions. Anneal uses [experimental compiler capture and MIR semantics](https://github.com/google/anneal/blob/anneal-v0.2.0-alpha.19/docs/alpha.md). The checks rely on the pinned compiler, model, Lean kernel and foundation, and the integrity of the verification environment. They do not prove binary equivalence, TLS cryptography, worker code outside the decisions, OS behavior, scheduling or latency.

## Fast checks

From a checkout or an unpacked crate, use Python 3.12.

```sh
python3 -IB verification/release.py --check-source
python3 -IB tests/verification.py
```

The first command checks the input hashes, selected roots and uniqueness of all fifteen edits. The tests check how the verifier handles invalid input. Hosted CI runs these checks from source and the package with read-only repository access. It also runs the Rust and application tests. **A successful CI run alone does not establish a kernel result.** Keep the full proof run on a separate Linux host with working bubblewrap isolation. Use reviewed source and no deployment or publishing credentials.

## Full replay

Start with the exact reviewed commit and the independent SHA-256 of its review archive as described in [package provenance](../docs/provenance.md#reproduce-a-candidate). Run the [contributor checks](../CONTRIBUTING.md#check-a-clean-checkout) on Linux x86-64 with glibc and Rust 1.93.0. Compare the resulting crate with the reviewed artifact. Set `ARCHIVE` to its absolute path, `REVISION` to the full reviewed Git commit and `SHA256` to the independently verified digest. A new merge commit needs a fresh run even if only the packaged revision changed.

In an isolated shell, install [the pinned Anneal release](https://github.com/google/anneal/releases/tag/anneal-v0.2.0-alpha.19) and its tools. It supplies the verification compiler and Lean. Keep the working directory private.

```sh
set -eu
umask 077
review=$(mktemp -d)
export XDG_CACHE_HOME="$review/cache"
export PATH="$review/cli/bin:$PATH"
cargo install --locked --root "$review/cli" cargo-anneal@0.2.0-alpha.19
cargo anneal setup
```

Check the digest before extracting the trusted artifact. Run the driver from the fresh unpacked directory. Put all build products and results outside that directory.

```sh
printf '%s  %s\n' "$SHA256" "$ARCHIVE" | sha256sum --check -
mkdir "$review/package"
tar -xzf "$ARCHIVE" -C "$review/package"
cd "$review"/package/live-handoff-*
python3 -IB verification/release.py --archive "$ARCHIVE" \
  --sha256 "$SHA256" --revision "$REVISION" --output "$review/results"
```

Require exit status zero and `Verified ten selected Rust decisions and rejected fifteen controls.` The driver compares the entire tree with the archive before and after replay. It checks the Git revision, pins, compiler, sandbox, captured sources, proof modules, theorem type and kernel replay. Every positive result must be an untainted `selected_unit_verified` receipt without proof placeholders. Each negative run changes one Rust expression in a fresh copy. It must capture that change and fail the original execution proof with the expected Lean type mismatch. A build error, timeout or missing tool fails the release check.

Only a complete run writes `results/manifest.json`. Compare its revision and SHA-256 with the release record. Keep the manifest, staged inputs, compiler captures and receipts together privately. Raw artifacts may contain local paths. A copied manifest cannot replace a fresh run. For a retry, investigate the first failure and use a new output directory. Never weaken the sandbox, skip a suite or update pins simply to make a release pass.

## Check the effects

In the clean Git checkout run `bash scripts/verify-package.sh`. It builds separate applications, checks [TCP policies](../docs/policies.md) and [A/B rollouts](../docs/rollout.md), and exercises the embedded TLS queues, partial writes, pending updates and refusals. Two worker builds must agree on who serves each numbered request on the original TLS 1.3 connection. The [interruption cases](../docs/tls.md#interrupted-workers) check whether to resume, activate or reconnect. They also check that unrelated traffic can continue during a delayed request. Complete the [deployment checklist](../docs/tls.md#deployment-checklist) with the exact builds and workload before enabling handoff in a service.
