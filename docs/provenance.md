# Source and package provenance

The library, documentation, scripts and examples are available under [Apache-2.0](../LICENSE). One `live-handoff` archive contains the library, the [embedded rustls fork](../rustls/README.md), its original license notices and both [rollout](../verification/confirmation/README.md) and [TLS](../verification/tls/README.md) verification inputs. The application supplies both binaries, admission checks, installation and supervision.

The optional `tls` feature compiles the included source with the standard library and the AWS-LC provider. The fork preserves the rustls choice of Apache-2.0, ISC or MIT. The compiler switches for this profile are private to the embedded module. In particular, enabling application logging leaves TLS protocol logging disabled. Compare `cargo tree --locked` with `cargo tree --locked --features tls` to see the additional registry dependencies.

## Dependencies

The optional [management feature](management.md) uses the same AWS-LC provider as the TLS profile for Ed25519 verification and SHA-256. It enables filesystem and process support in rustix. The standalone management build leaves TLS and its PKI dependencies disabled.

The [rolling supervisor](supervisor.md) enables rustix event, process and parameter support for epoll, pidfds and CPU time conversion.

The locked Linux build uses [rustix 1.1.6](https://crates.io/crates/rustix/1.1.6) for local packet I/O and socket descriptors. The default TCP graph uses registry dependencies. Their own licenses and notices continue to apply. The following are the declared license expressions for the TCP graph.

| Dependency | Role | License expression |
| --- | --- | --- |
| rustix 1.1.6 | Direct | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| linux-raw-sys 0.12.1 | Linux dependency | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| bitflags 2.13.2 | Linux dependency | MIT OR Apache-2.0 |
| errno 0.3.15, libc 0.2.191, windows-link 0.2.1, windows-sys 0.61.2 | Other configuration and target entries in the lockfile | MIT OR Apache-2.0 |

Use `cargo tree --locked --target x86_64-unknown-linux-gnu` for the resolved Linux graph. Add `--features shardmap` for the optional graph. The feature selects ShardMap 0.12.1 with `codec` and `succession` and no default features. ShardMap (Apache-2.0) and bytes-handoff are separate projects with their own licenses. No code from either is bundled here.

The optional cache dependency comes from [ShardMap 0.12.1](https://crates.io/crates/shardmap/0.12.1), built from [this source](https://github.com/d-tietjen/shard-kv/commit/ab90b6972be1411d12abae14579d4fb41be6e567). Cargo checks the registry checksum recorded in `Cargo.lock`. The [cache example](cache.md) uses the registry package directly. The verifier rejects local ShardMap overrides and alternate registries.

The optional [telemetry profile](telemetry.md) pins [fast-telemetry 0.11.0](https://crates.io/crates/fast-telemetry/0.11.0). Only its `macros` and `runtime` features are enabled. The runtime and its macro crate use Apache-2.0. In the locked Linux graph, `ryu` declares Apache-2.0 OR BSL-1.0, `unicode-ident` declares (MIT OR Apache-2.0) AND Unicode-3.0 and the other additional dependencies offer MIT or Apache-2.0. Inspect the exact versions with `cargo tree --locked --features telemetry --target x86_64-unknown-linux-gnu`. The verifier checks the two application graphs again after enabling telemetry, including the combination with ShardMap.

The optional [logging profile](logging.md) adds [eden_logger 0.1.2](https://crates.io/crates/eden_logger/0.1.2) with its `sink` feature and no defaults. It uses the public direct writer and typed sink API. The logger and its macro crate declare MIT. This profile includes `telemetry` and leaves the logger's separate trace-context dependency disabled. Inspect the locked graph with `cargo tree --locked --features logging`. The package verifier checks the application graphs against these profiles.

## Install from crates.io

These entries describe this source version. Until publication, use [the source instructions](#install-from-source) or the [0.8.0 release](https://crates.io/crates/live-handoff/0.8.0).

For the default TCP configuration use this entry in the application's manifest. Add `features = ["tls"]` for the [TLS profile](tls.md).

```toml
[dependencies]
live-handoff = { version = "=0.9.0" }
```

Run `cargo check`, then `cargo tree --locked --depth 1`. The only handoff dependency should be `live-handoff v0.9.0`. Record its checksum in the application's lockfile. When upgrading from a two-package checkout, remove any separate fork dependency or patch and import configuration types through `live_handoff::tls::rustls`.

## Install from source

To test a local change, place the [checkout](../README.md#try-it-locally) next to your application's directory. Replace the registry declaration in your application's `Cargo.toml` with the following entry. Keep any optional features you need.

```toml
[dependencies]
live-handoff = { version = "=0.9.0", path = "../live-handoff" }
```

Run these commands in the application directory.

```sh
git -C ../live-handoff status --porcelain
git -C ../live-handoff rev-parse HEAD
cargo check
cargo tree --locked --depth 1
```

A clean checkout produces no status lines. Check that Cargo resolves `live-handoff v0.9.0` from that directory. Record the full commit and the application's `Cargo.lock`. Cargo checks the package version but cannot freeze local edits. On another machine, check out the recorded commit in the same location before running `cargo check --locked`. Treat a different revision as a new candidate.

For [a verified candidate archive](#reproduce-a-candidate), check its SHA-256 and unpack it beside the application as `../live-handoff-0.9.0`. Use that directory as the dependency path. The embedded TLS code needs no patch.

```toml
[dependencies]
live-handoff = { version = "=0.9.0", path = "../live-handoff-0.9.0", features = ["tls"] }
```

## Reproduce a candidate

1. Select the exact reviewed revision of [Live Handoff](https://github.com/eden-dev-inc/live-handoff) in a clean checkout. Check the package version, [changelog](../CHANGELOG.md) and license. Check that installation examples, the manifest and the newest changelog entry agree. Use Rust 1.93.0 and record `rustc -Vv`.
2. Run the [contributor checks](../CONTRIBUTING.md) with the default TCP configuration and with all features. `bash scripts/verify-package.sh --canary` builds two applications for a quick walkthrough. Run the full verifier for release evidence.
3. Inspect the printed archive digest, byte count and revision. Confirm that the two builds have distinct executable hashes and that the demo checks the handler, build and result for every reply. Record [the client and control measurements](latency.md) separately. `bash scripts/verify-package.sh --latency` repeats both examples from two independent builds.
4. Run `cargo publish --locked --dry-run --registry crates-io`. Keep the verified package and its digest together with the exact revision. A dry run leaves the registry unchanged. Compare any rebuilt package byte for byte.

The full verifier includes the [release pair](versions.md). Keep the directional results for TCP and each TLS role with the exact package and worker digests. The fast canary compares application builds on a single library version.

For TLS, capture the [continuous traffic runs](tls-measurements.md) separately from the ownership checks. Record the two worker digests, connection count and worker grouping.

Before publishing, [replay the nine proofs and twelve deliberate failures](../verification/README.md) from the exact unpacked archive. CI checks the package contents and the pinned inputs. Full kernel replay is a separate release check. Require a fresh, complete result for the merged revision and compare its archive checksum with the review artifact and the dry run. Follow the [deployment checklist](tls.md#deployment-checklist) for each service.

The verification workflow uploads a review archive for pushes to `main` and pull requests from branches in this repository. Fork pull requests run the checks without uploading an archive. For a fork or an expired artifact, reproduce the package locally from the exact reviewed commit using the steps above.

The review archive contains one crate, `SOURCE`, `RUSTC` and `SHA256SUMS`. Unpack it in an empty directory, check `SOURCE` against the reviewed Git revision and run `sha256sum --check SHA256SUMS`. Compare the crate digest with the independent build record before unpacking it.

## Release handoff

Repository visibility and crate publication are separate decisions.

1. **Before opening the repository**, review the files and history on every branch, PRs and comments, linked work items, Actions logs, downloadable artifacts and any wiki pages. Keep internal ticket names and links out of release notes and source archives. Check that contribution tools will only post information intended for public readers. Verify the reporting route and the checks required for contributions to the default branch.
2. **Once the repository is public**, try the [canary](../README.md#try-it-locally) from an unauthenticated clone. Confirm the license, issue chooser and [private reporting instructions](../SECURITY.md) are accessible. Check that fork contributions run with read-only access and receive no deployment credentials.
3. **Before a registry release**, confirm the package owner or new-name availability and the exact approved commit, version, lockfile and archive checksum. Run the full checks above. An Actions artifact or dry run conveys no publishing approval.
4. **After an authorized publication**, compare the registry checksum and downloaded crate with the approved archive. Run `bash scripts/verify-package.sh --registry` from that same clean revision. It matches the registry checksum and builds fresh applications with the exact registry version and no path overrides. Repeat the [rollout](rollout.md) and [cache](cache.md) examples. Resolve any difference before recommending the new version.
