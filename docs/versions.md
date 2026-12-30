# Check an upgrade and return between releases

After B takes ownership, going back to A requires another deployment. Keep the earlier **build** available. Start a **new process** of that build and check that it can take ownership from B under current policy. A retired process never resumes.

## Run the release pair

Use a clean checkout on Linux x86-64 with the [build prerequisites](../README.md#try-it-locally), Rust 1.93.0 with rustfmt, Python 3.12, OpenSSL and access to crates.io. The supervisor uses loopback sockets, Linux peer credentials, procfs, pidfds and child subreaping. Run as an ordinary user.

```sh
git rev-parse HEAD
bash scripts/verify-package.sh --versions
```

The [verifier](../scripts/verify-package.sh) builds six external programs. Each depends directly on just one version of `live-handoff`. The TCP workers use the default features. The TLS workers enable only `tls` in addition. Each version compiles the same [TCP](../tests/versions/tcp.rs) and [TLS](../tests/versions/tls.rs) application sources. The two candidate executables participate in both comparisons.

| Build | Dependency | Required evidence |
| --- | --- | --- |
| A | [Registry 0.6.6](https://crates.io/crates/live-handoff/0.6.6) | Lockfile and archive SHA-256 `9d11d65a4cdd6e87025af8d051c73d37db91bc8647da3c499f181ffc4fd886c7` |
| A | [Registry 0.8.0](https://crates.io/crates/live-handoff/0.8.0) | Lockfile and archive SHA-256 `9922cf722ddc3b1451fb2769320fcc86ec42eb05afe4fd8ed6638ebdab68c921` |
| B | 0.9.0 from this checkout or [crates.io](https://crates.io/crates/live-handoff/0.9.0) | Clean Git revision and SHA-256 printed for the exact archive |

The check requires a clean checkout and matches its Git revision to the candidate’s packaged source metadata. It compares the resolved features, version, origin and source files with each archive. It expects Cargo's normal crates.io cache layout. Keep the source revision, three archive digests, six worker digests and the directional results together. A new build or feature set needs its own check.

The full `bash scripts/verify-package.sh` includes both comparisons and the same-version tests. To use crates.io for all three versions, check out the Git revision recorded in the 0.9.0 archive's `.cargo_vcs_info.json` and run `bash scripts/verify-package.sh --registry --versions`. The verifier compares the registry package with a fresh archive from that exact checkout.

The [rolling worker protocol](supervisor.md) requires supervisor support in both executables. The cross-version check below covers the earlier one-shot TCP and TLS protocols.

## What the peer sees

The [supervisor](../tests/versions/check.py) repeats **A → B → fresh A** three times on one connected peer for each row. Every receiving process is new, including the ones expected to refuse. Before each move the supervisor tries a deliberately incompatible profile and requires a response from the current owner. Each successful move requires a fresh operation, the expected process exit and an answer from the approved executable. The peer checks every sequence number, process ID and build version. No request retries or reconnects are available.

Run each row separately with A at 0.6.6 and 0.8.0. Counts are per release pair.

| Connection and profile | A → 0.9.0 | 0.9.0 → A | Replies on the same peer |
| --- | --- | --- | ---: |
| Accepted TCP, server shape, profile 1 | 3 moves, 3 refusals | 3 moves, 3 refusals | 13 |
| Enrolled TLS 1.3 server, idle | 3 moves, 3 refusals | 3 moves, 3 refusals | 19 |
| Enrolled TLS 1.3 client, idle | 3 moves, 3 refusals | 3 moves, 3 refusals | 19 |

For TCP, the source saves the first byte of a two-byte request. The peer sends the second byte only after the supervisor sees the same socket on the successor and reaps the source. The final worker finishes the stream with a half-close.

For TLS, each peer negotiates once with mutual X.509 authentication, one test ALPN and the [embedded profile](tls.md#enroll-before-the-handshake). A fresh grant binds the enrolled socket, policy, worker identities and original peer. The source answers once more after preflight. The receiver verifies the peer during staging and again after source exit. Both sides finish with `close_notify`. The deliberate hold after commit checks ordering. Use the [traffic runs](tls-measurements.md) to assess per-connection latency.

## Decide whether to move a live connection

- Require a successful check for **each direction and role** you plan to use. Rehearse the actual application state, supervisor, deployment kernel and credentials. Follow the [release checks](provenance.md#reproduce-a-candidate) and [TLS checklist](tls.md#deployment-checklist) for both builds.
- A successful forward check alone gives no assurance of a return. If a required direction fails or has no result, withhold live transfer for that direction. [Drain existing work](policies.md) on its current owner and route new connections to the selected build. Reconnect when draining is impossible or the new policy requires a fresh handshake.
- A refused attempt before commit can leave the current worker serving. After a commit or an uncertain outcome, keep the earlier owner closed and [reconcile ownership](recovery.md) before serving again. Never replay an ambiguous write.
- These results cover only the listed synthetic exchanges. They do not qualify proxy pairs, retained caches, buffered TLS, different policies or other version pairs.
