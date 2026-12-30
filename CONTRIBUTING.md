# Contributing

## Report a problem or propose a change

For sensitive behavior, follow the [private reporting guide](SECURITY.md). For a public issue, use synthetic data and include the smallest example that shows the behavior. Share the commit, Rust version, Linux architecture and enabled features. For a connection problem, say which request was in flight, who owned the socket and what the client saw.

Before a pull request, start a topic branch from current `main`. Explain the observable change and include a focused regression test when behavior changes. For a documentation change, run the commands you changed. Keep client latency separate from controller timing and describe the workload for any comparison.

## Check a clean checkout

Follow the [quickstart](README.md#try-it-locally) for prerequisites. CI uses Rust 1.93.0 with rustfmt and Clippy. Install OpenSSL for the embedded TLS tests and examples. Use only synthetic local traffic. The package verifier requires a clean Git checkout, so commit your edits locally before running it.

```sh
python3 -IB verification/release.py --check-source
python3 -IB tests/verification.py
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked --features supervisor
cargo test --locked --features management
cargo test --locked --features tls
cargo test --locked --features telemetry
cargo test --locked --features logging
cargo test --locked --features shardmap
cargo test --locked --features shardmap,telemetry
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features
bash scripts/verify-package.sh
cargo publish --locked --dry-run --registry crates-io
```

Run `bash scripts/verify-package.sh --canary` from a clean checkout for just the two-build rollout demo. The full check also covers transport policies, cache retention and TLS. Run `bash scripts/verify-package.sh --tls` with the OpenSSL CLI for just the [TLS scenarios](docs/tls.md). Verify changes to the fork against its [source and update notes](rustls/README.md). For local comparisons, run `bash scripts/verify-package.sh --latency` and follow [the measurement guide](docs/latency.md). For TLS performance, follow [the workload guide](docs/tls-measurements.md). Compare one and two simultaneous groups with `--tls-latency --max-active 1 2` on the same worker builds. Keep the raw trial summaries with their measured source and checksums. The ordinary verifier checks both roles during a delayed request and requires neighbors to keep serving. Use `--check-slow` with `--tls-latency` and at least two sockets in one group to repeat that check. The full and TLS checks include the [worker interruptions](docs/tls.md#interrupted-workers). These commands leave the registry unchanged.

The full verifier also [checks the release pair](docs/versions.md). Use `bash scripts/verify-package.sh --versions` with rustfmt and OpenSSL to repeat just that comparison. Keep the previous registry version and its reviewed checksum together when changing the baseline. Recheck each direction before recommending a move.

The source checks compare the reviewed inputs without running Lean. If the Rust or proof inputs change, review the statement, update the affected pins and reproduce the corresponding [rolling worker](verification/custody/README.md), [worker limit](verification/capacity/README.md), [queue limits](verification/limits/README.md), [output progress](verification/progress/README.md), [identity](verification/identity/README.md), [promotion](verification/promotion/README.md), [routing](verification/routing/README.md), [confirmation](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/confirmation/README.md) or [TLS](verification/tls/README.md) proof. Before release, run the [full verification command](verification/README.md) on the exact unpacked crate. It runs all ten proofs and fifteen deliberate failures. Keep generated receipts and build paths private. No proof tool is needed by library consumers.

Explain changes to compatibility or recovery. Avoid new dependencies on the ordinary read and write path. The verification workflow runs on GitHub-hosted Linux with read-only repository access. Pull requests from forks run the checks without uploading a review archive.

Run `bash scripts/verify-package.sh --managed` with OpenSSL 3 to exercise the signed [management API](docs/management.md) from two packaged applications. The 256-connection rollback in the managed and full checks needs room for both ends of each loopback connection. Use a file descriptor limit of at least 1,024. Review the [admission proof](verification/admission/README.md) before changing how release and attempt numbers are compared.

The full verifier includes the [telemetry comparison](docs/telemetry.md). Use `bash scripts/verify-package.sh --telemetry` to reproduce it. Keep the default and cache-only graphs free of fast-telemetry and Eden Logger. Add any new outcome to the packaged comparison and document its event code. Exercise typed sinks, JSON and queue pressure when changing logging.

Contributions are accepted under the project’s Apache-2.0 license. Keep third-party notices with any material that requires them. Follow the [private reporting guide](SECURITY.md) for sensitive issues.

Run `bash scripts/verify-package.sh --rolling` with at least 1,024 file descriptors to check the [TCP pool](docs/supervisor.md). The plain, telemetry and logging runs compare two builds through a transfer and return, including interrupted workers. Run the [matched trials](docs/supervisor.md#measure-a-deployment) separately on reserved CPUs when changing the measured path. Keep the workload, observation scope, tested versions and checksums with the results.
