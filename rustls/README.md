# Live Handoff rustls

This is a downstream fork of [rustls 0.23.48](https://github.com/rustls/rustls/tree/caa8b108a545eebbb9e7425a501660f464389a82/rustls). The package name is `live-handoff-rustls`. Its releases have their own version numbers. The upstream rustls project does not maintain this fork.

Applications should depend on [Live Handoff](https://github.com/eden-dev-inc/live-handoff) with the `tls` feature. Its `tls::rustls` export supplies the matching configuration types. No global Cargo override is necessary. Read the [worker guide](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls.md) before deploying.

## What changed

The `native-handoff` feature adds an authenticated, single-use transfer between supervised Linux workers for a supported TLS 1.3 connection. `server::handoff` and `client::handoff` own their respective endpoints. The shared `handoff` module checks workers, manages the control channel and enforces queue limits. The connection, record and TLS 1.3 state machines track progress across an approved transfer. The socket must be enrolled before the handshake.

Authenticate control with `Profile::preflight` on a separate task while A serves. Call `prepare_with` at a safe application boundary to offer current state. Both profiles accept a process-local observer for setup and the existing source and successor actions. The observer sees only an endpoint role, phase, success flag and elapsed time. Ordinary TLS I/O stays outside this interface.

The [activation decision](src/handoff/activation.rs) is shared by both receiving roles. Live Handoff includes the [Lean specification and reproduction guide](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/tls/README.md) for that decision. Run the proof against this fork before releasing a changed implementation.

This distribution mirrors the upstream package layout for `src/` and `build.rs`. It omits the upstream workspace, test certificates, binary fixtures and support crates. The manifest spells out the workspace dependency versions, changes the package metadata and enables the extra Linux feature. Upstream unit tests require the upstream workspace. The parent project tests this package through its public API with fresh loopback identities.

## Compare or update the source

From the repository root, set `upstream` to the `rustls/` library directory of the upstream revision linked above. These read-only comparisons show the changes. The second command exits with status 1 when the files differ.

```sh
cmp "$upstream/build.rs" rustls/build.rs
diff -ru --exclude=testdata "$upstream/src" rustls/src
```

For 0.1.3, the source comparison adds 12 Rust files and modifies 18. The Rust 1.93 build uses `tls13()` for the TLS 1.3-only suite check and current standard library helpers for iteration, arithmetic, option checks and errors. The combined digest below covers the sorted list of all 119 Rust files followed by the build script.

```sh
(cd rustls && { find src -name '*.rs' -print | LC_ALL=C sort | xargs sha256sum; sha256sum build.rs; } | sha256sum)
# 4edf734b7e86598bc1538af9cf26bea14dfdf29794a626f9a7ed6a1c9095a9ff
```

Review upstream fixes and the difference above before refreshing the library. Check the dependency versions, features and license files against the new upstream revision. Run upstream tests with its fixtures and repeat the [two-build checks](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls.md#try-both-roles) in the parent workspace. Review both transfer directions for every supported build pair. A matching package version alone cannot establish compatibility. Update this record, both manifests, the lockfile and changelogs with each refresh.

## Licenses and reports

Retain the [original license notice](LICENSE) and the choice of [Apache-2.0](LICENSE-APACHE), [ISC](LICENSE-ISC) or [MIT](LICENSE-MIT). Follow the [private reporting guide](https://github.com/eden-dev-inc/live-handoff/blob/main/SECURITY.md) for concerns about this fork.
