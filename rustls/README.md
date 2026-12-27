# Embedded rustls for Live Handoff

The `tls` feature builds a downstream fork of [rustls 0.23.48](https://github.com/rustls/rustls/tree/caa8b108a545eebbb9e7425a501660f464389a82/rustls) as the `live_handoff::tls::rustls` module. Live Handoff maintains these changes. This directory has no Cargo manifest. The Live Handoff package version identifies both the public API and the included source.

Use [the worker guide](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls.md) to enroll a socket and build compatible configurations. Import the configuration types through the module above. A separate rustls dependency defines its own types. When moving from the old two-package layout, remove the fork dependency and any Cargo override, then rebuild and qualify both applications.

## Build profile

[The build script](build.rs) selects the standard library, AWS-LC and native handoff only when `tls` is enabled. It sets private configuration flags for the imported source. It does not download, generate or patch Rust code. Application logging selects the host event sink independently of the library's disabled protocol logs. The root manifest lists the provider and certificate dependencies as optional. Default TCP consumers do not compile those dependencies.

The client and server support a supervised handoff on an enrolled TLS 1.3 connection. Use `Profile::preflight` while the owner still serves traffic and call `prepare_with` at an application boundary. The [shared decision](src/handoff/activation.rs) governs source ownership and orders the replacement's checks. The [Lean guide](../verification/tls/README.md) describes exactly what is proven and which observations the host supplies.

## Review an update

The [last standalone source](https://github.com/eden-dev-inc/live-handoff/tree/1ccc410f34339a0faf13b066c04f3dffc0dfaf8a/rustls) records the original transfer changes against upstream. Those changes cover the two roles, worker authorization, a single control exchange, bounded queues and pending key updates. To inspect the integration separately, run this in a checkout with that revision in its history.

```sh
git diff 1ccc410f34339a0faf13b066c04f3dffc0dfaf8a -- Cargo.toml src/tls.rs rustls
```

Embedding moves crate-relative paths below `crate::tls::rustls`, moves allocation support to the root, scopes configuration switches to this profile and adopts Rust 2024 lifetime capture. The imported code follows the parent crate's formatting and production lint rules. The nine handoff regressions run under `cargo test --locked --features tls --lib -- handoff::` using the packaged generator, Python 3.12 and OpenSSL. The generator creates synthetic identities in a private temporary directory. The tests read the identities into memory and remove the directory during setup. The full package check also exercises the public client and server APIs against an independent peer. Other upstream fixture-dependent tests still require the original workspace, certificates and support crates.

Review the [queue limits](../verification/limits/README.md) and [output progress](../verification/progress/README.md) alongside the ownership check. These proofs cover the admission predicates. The tests cover queue measurement, partial records, retained cursors, short writes and continued service after refusal.

For an upstream refresh, start from the recorded upstream revision. Compare the upstream changes with the standalone source, port the applicable changes to the embedded module and review both handoff directions. Keep the original notices. Run the upstream tests with their fixtures, then the [contributor checks](../CONTRIBUTING.md) and all proofs from the exact unpacked package. Requalify each worker pair before deployment.

The package verifier checks a deterministic digest of the Rust files, sorted by relative path, followed by the build script. Recompute it from the root of a checkout or unpacked crate after reviewing a change.

```sh
(cd rustls && { find src -name '*.rs' -print | LC_ALL=C sort | xargs sha256sum; sha256sum build.rs; } | sha256sum)
# 10abf8b1ddc84cce4dff0a0a002584df280dfc0906083c5c99456f78fbd08d41
```

## Licenses and reports

The [original notice](LICENSE) and the choice of [Apache-2.0](LICENSE-APACHE), [ISC](LICENSE-ISC) or [MIT](LICENSE-MIT) apply to this source. Use the [private reporting guide](../SECURITY.md) for sensitive reports.
