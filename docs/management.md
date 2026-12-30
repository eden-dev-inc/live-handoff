# Coordinate a signed upgrade from Rust

Enable `management` when a running Linux service should accept a signed build and control its rollout through ordinary Rust calls. One coordinator owns one staging slot and one transfer. A stays responsible for client sockets and effects during the rollout. B warms up once, handles selected work on a private channel and receives the actual TCP resources only after commitment.

Keep your existing authenticated management transport. This feature ships no HTTP listener, credential store or background installer. The [management API](https://docs.rs/live-handoff/0.9.0/live_handoff/management/) coordinates one signed upgrade. For a pool of trusted TCP workers behind a stable listener, see the separate [rolling supervisor](supervisor.md).

```toml
[dependencies]
live-handoff = { version = "=0.9.0", features = ["management"] }
```

## Run two builds

From a clean checkout on Linux x86-64 with procfs, the [build prerequisites](../README.md#try-it-locally), OpenSSL 3 and room for both ends of 256 loopback connections (a limit of 1,024 file descriptors works), run

```sh
bash scripts/verify-package.sh --managed
```

The verifier builds [two applications](../examples/managed.rs) from the packaged crate. An independent OpenSSL process signs the message for B with a throwaway key. The script removes the private key before running the service. Each of the first two runs uses one loopback TCP connection.

| Request | Reply | What the coordinator checks |
| --- | --- | --- |
| 1 | A | An independent acceptor registers the peer and serves it during preparation. |
| 2 | B, deliberate failure | A 50% canary selects this peer. A failed observation pauses expansion. |
| 3 | B | The request started before rollback and completes exactly once on B. |
| 4 | A | The source keeps working while the coordinator reaps the old B. A stale advance cannot fence A. |
| 5 | Fresh B | A new operation selects this connection by its new registration. |
| 6 | B | After a healthy window the dispatcher enables blue-green. |
| 7 | B or A | In the first run the same B process answers directly after confirmation. In the second, the host revokes approval just before commitment and A answers after recovering its parked flow. |

The first run also forces a failed confirmation query with a zero budget. The source stays closed and rollback fails. A second query reads the matching acknowledgement. This exercises the retry boundary without alleging a lost network packet.

### Roll back with 256 connections open

The [third run](../examples/common/managed_peers.rs) selects every eighth connection by ID. It starts one request on each of 256 sockets before issuing rollback. The 32 already assigned to B finish on that same process. A handles the other 224. Once the last B request finishes, the host collects B while seven A requests are still open. All 256 clients send a second request to A on their original sockets.

The verifier checks 512 ordered replies in each of three modes, with instrumentation off, metrics enabled and structured logs enabled. Dispatch over the example's private channel is serialized. This tests routing and retirement under overlap. It measures neither throughput nor simultaneous transfer of 256 sockets.

## Connect your admin API

The route names below are suggestions for your service. Put the coordinator on a serialized management task. Use your existing authenticated principal and authorize the exact `Plan` and `Action` on every call. Derive selectors and deadlines from trusted policy. Reject requests for other tenants or services before looking up deployment IDs. A valid signature establishes which build the signer approved. It grants no deployment privileges.

| Example host route | Native operation | Response to expose |
| --- | --- | --- |
| `POST /upgrades` | `upload(actor, plan, &signature, body)` | Accepted attempt ID, release, digest and expiry |
| `POST /upgrades/{id}/prepare` | `prepare(actor, id, budget)` | Readiness after installing the returned local dispatch stream |
| `GET /upgrades/{id}` | `status(actor, id)` and `assignments(actor, id, None)` | Owner, readiness, phase, wave, in-flight counts, results and latency windows |
| `POST /upgrades/{id}/advance` | `advance(actor, id, expected_wave, &wave)` | New status or a stale selection or health refusal |
| `POST /upgrades/{id}/pause` | `pause(actor, id)` | Frozen assignments |
| `POST /upgrades/{id}/rollback` | `rollback(actor, id)` | Future work on eligible A, outstanding results still pinned |
| `POST /upgrades/{id}/promote` | `promote(actor, id, &mut gate, budget)` then `confirm(actor, id, budget)` | Keep the operation pending until the exact successor is confirmed |
| `GET /upgrades` | `history(actor)` | Last 64 accepted management transitions, filtered by current read authority |

Use a bounded queue and a deadline on the entire upload, including reads. Limit simultaneous bodies before allocating buffers. Never accept an executable path, command line, environment, trust key, staging directory or operator role from the request. Avoid exposing raw I/O errors. An HTTP timeout tells you to inspect the current operation before deciding how to proceed.

## 1. Admit a release

In the build system, call `Release::describe(service, profile, version, binary)` and sign `release.signing_bytes()` with Ed25519. The message is the exact byte string `live-handoff/release/v1\0` (one terminal NUL), followed by service ID, profile, release number and byte length as four unsigned 64-bit big-endian integers, then the raw 32-byte SHA-256 digest. Deliver the metadata, 64-byte signature and executable. Keep the signing key off the service. Pin the raw 32-byte verification key locally.

Run as an unprivileged service account with a dedicated empty directory, mode `0700`, on a local filesystem that supports execution and exclusive file locks. Keep its ancestors, contents and the service account under exclusive trusted control. The coordinator locks that directory, creates one file without overwriting stale data, checks the exact body length and digest, and verifies the opened file again before launching through its pinned procfs descriptor. The file is removed on successful startup or cancellation. Retain the approved build in your own release store for restarts.

Choose a release number greater than the serving release. Reserve two increasing operation IDs in your supervisor before admission. For rollout 101, the coordinator reserves 102 for the handoff. The next rollout needs at least 103. Persist the high-water mark and ownership record independently. A new process must restore them before it can accept work. Set the approval deadline from the host's monotonic clock without extending an external grant.

```rust
use live_handoff::management::{Action, Coordinator, Plan, Policy, Result};
use live_handoff::rollout::Limits;
use std::{io::Read, path::Path, time::Duration};

// Derive these capabilities from an authenticated session and current policy.
struct Principal { service: u64, deploy: bool, promote: bool }

fn start(
    dir: &Path, key: [u8; 32], actor: &Principal, plan: Plan,
    signature: &[u8; 64], body: impl Read,
) -> Result<Coordinator<Principal>> {
    let policy = Policy {
        service: 17, profile: 1, serving: 1, last_id: 100, public_key: key,
        max_bytes: 64 << 20,
        limits: Limits {
            window: Duration::from_secs(60), min_samples: 100,
            max_error_bps: 100, max_latency: Duration::from_millis(250),
        },
    };
    let mut control = Coordinator::new(policy, dir, |user: &Principal, plan, action| {
        user.service == plan.release.service && match action {
            Action::Inspect => true,
            Action::Promote => user.promote,
            _ => user.deploy,
        }
    })?;
    control.upload(actor, plan, signature, body)?;
    Ok(control)
}
```

At admission, the time remaining until `plan.expires` must exceed `limits.window`. A 30-second grant with the 60-second window above returns `Error::Rollout(Refusal::Configuration)` before reading the executable. Budget time for upload, startup, a full observation window per wave and the transfer. If time runs short, obtain fresh approval for another attempt.

The example uses fixed starting numbers for a single attempt. Supply actual current values and recheck revocation in the callback. The callback may run multiple times during upload, preparation or promotion. Keep it fast and free of side effects.

## 2. Warm B while A serves

Pass `control.acceptor(id)?` to the accept loop before calling `prepare`. Register each eligible peer once and keep its `Member` for the whole attempt. Registration and `Member::begin` proceed independently of the management task. Run blocking startup off the application's async executor.

The coordinator starts the verified native executable with the sole argument `--live-handoff` and a cleared environment. Use a trusted local configuration source. Reserve stdin for handoff and stdout for a duplex Unix stream. Send diagnostics to stderr. In B, obtain `candidate_channel()?`, initialize the handler and start bounded dispatch. Then call `Activation::receive(profile, Shape::Server, timeout)` on a separate thread from dispatch. This sends readiness and waits for staging and commit. Its timeout covers the remaining rollout, including observation windows. A receives the other end of the stream from `prepare`. Use deadlines on both ends and an application-defined, bounded framing contract.

A calls `member.begin()?` once per exchange. Follow `request.handler()`, invoke exactly one handler, apply effects once, write the response and finish with the real outcome. Keep the guard across the entire operation. On an ambiguous write close the connection and reconcile it. The sample serializes tiny frames for clarity. Bound and multiplex dispatch or use independently supervised groups for a concurrent workload.

## 3. Move traffic and decide

Preview with `assignments(actor, id, Some(&wave))`. Start with a narrow group or `Wave::Canary(5)`. Pass the wave number from status to every advance. The initial number is zero. A stale retry cannot reset the current observation window. See [selection and health](rollout.md#choose-a-wave) for precise behavior.

* **Pause** freezes actual assignments on a breach or an operator request. Existing B clients can keep producing observations. A healthy window permits an explicit advance. It never moves more traffic by itself.
* **Rollback** sends future work back to an independently eligible A. Keep the dispatch stream open for outstanding B requests. Once they finish, close its write half, poll status to reap the worker and release the members and acceptors before the next upload. Register the same sockets again at safe boundaries. Effects already performed remain committed.
* **Promote** requires `Wave::BlueGreen` or 100% and another healthy window. Stop accepting and collect the right [transport resources](policies.md) in `control.upgrade(policy)`. Finish dispatch before closing its write half. One server stream or proxy pair can move per handoff. Draining or recycling a set requires a listener. B must declare the matching shape. A sealed in-flight refusal allows only completion of pinned work followed by another promotion attempt or a safe rollback.

The coordinator stages the resources, rechecks authorization and health, and sends one commit to the warm child. On a staging failure inspect both owners. Resume parked workers only when the source owns all resources and local policy still allows it. After a successful send, use only `confirm` to read the decision. A timeout, lost reply or child exit keeps the source closed. Use `child(id)` for local supervision and `take_child(id)` to assume reaping after confirmation. Preserve the service's independent ownership record and [recovery procedure](recovery.md).

## Operational limits

Poll status regularly, including on idle services. Call `fence()` immediately if serving authority becomes uncertain. Keep the coordinator alive until all guards and process supervision are settled. A process crash clears its RAM history. Reconcile a leftover file and the last ownership decision before restarting. A return after commitment takes a new authorized release and fresh process. To redeploy earlier compatible code under this policy, have the build authority issue a higher release number for that approved build.

The managed path covers ordinary TCP. Use the dedicated [TLS supervisor](tls.md) and [retained cache](cache.md) contracts for those resources. Enabling their Cargo features does not add them to this transfer. Review [memory limits](memory.md), [management metrics](telemetry.md#managed-upgrades) and the [admission proof](../verification/admission/README.md) before production use.
