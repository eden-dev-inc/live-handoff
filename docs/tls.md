# Keep an enrolled TLS connection open during a worker upgrade

Use this path when your service terminates a mutually authenticated TLS 1.3 connection and the same peer must stay connected while you replace the process. The new worker picks up the original TCP socket and continues the TLS exchange. The peer can see a pause. The application remains responsible for request boundaries and for avoiding duplicate effects.

| What you run | What to use |
| --- | --- |
| A byte relay that never decrypts the stream | Use [TCP handoff](policies.md). The two TLS endpoints stay where they are. |
| A service accepting TLS clients | Start each eligible socket with `tls::server::Server`. |
| A service connecting to a TLS upstream | Use `tls::client::Client` and bind the upstream server identity as well. |
| An existing session started through another TLS stack, an unsupported profile or an untrusted replacement | [Drain or recycle](policies.md) and start a fresh handshake on the new build. |

## Enable TLS

One dependency supplies the host API, the TLS implementation and the worker protocol.

```toml
[dependencies]
live-handoff = { version = "=0.7.0", features = ["tls"] }
```

Use `live_handoff::tls::rustls` for the matching configuration and certificate types. The [fork](../rustls/README.md) compiles as a module in this crate. When migrating from a two-package build, remove the separate dependency and any Cargo patch. Import the configuration through this module in both workers, then rebuild and qualify the pair before deploying. Types from a separately compiled rustls have a different identity. See [local installation](provenance.md#install-from-source) to try a checkout or a verified archive.

## Deployment checklist

Use these checks for each pair of service builds. Keep the old build available for new connections and for a tested rollback before commit.

- [ ] Match both builds to the reviewed crate digest, feature set and [embedded TLS profile](../rustls/README.md). Require the [full release verification](../verification/README.md) for that digest. Rebuild both workers when changing the profile.
- [ ] Exercise each role you use on the deployment kernel and supervisor. Require the [supervisor contract](#supervisor-contract), authenticated control peers, a fresh operation and a dormant socket until activation. Drain or recycle any unsupported connection.
- [ ] Check a real application boundary. Set queue caps and one monotonic deadline for the entire attempt. Bound host callbacks and exit time. Confirm that no other task can drive the same socket.
- [ ] Exercise preflight under traffic, rollback before commit, revocation, a missing reply, worker loss and late exit. Verify the serving build and the order of replies at the peer. Treat uncertainty after commit as a reason to fence the source. Test fresh connection recovery and reconcile outstanding application writes.
- [ ] Run a small canary before increasing traffic. Measure the [per-connection pause](tls-measurements.md) separately from preparation, time to first reply, errors and reconnects. Check slow requests and unaffected groups at the intended concurrency. Stop if ownership is unclear, work is lost or duplicated, or the service exceeds its limits.
- [ ] Keep operational logs free of connection state, credentials and certificate data. Confirm that the supervisor can reap both workers and release all descriptors on every recovery path.

Passing the packaged checks qualifies the documented loopback scenarios. A deployment also depends on its own authorization, deadlines, workload and recovery procedure.

## Try both roles

On Linux x86-64 use Rust 1.93 or newer, a C toolchain, CMake, Bash, Python 3.12 with OpenSSL support, and the OpenSSL CLI. Run from a clean Git checkout.

```sh
bash scripts/verify-package.sh --tls
```

The [supervisor](../scripts/verify-tls.py) creates temporary test identities and launches two distinct builds of [the worker](../examples/tls.rs). For each scenario it accepts one loopback connection and closes the listener. The peer authenticates once. In the original one-call path, six scenarios per role check the build that answers each of nine requests and require an orderly TLS shutdown. A seventh revokes permission after commit and checks that neither worker keeps serving.

| Case | Expected result |
| --- | --- |
| `idle` | A answers the first request. B cannot activate during a deliberate hold after commit. B answers the next eight after A exits. |
| `buffered` | A reads one of three requests in a single TLS record. B answers the two unread requests in order and the next six. |
| `over-limit` | Two unread bytes exceed a one-byte cap. A gets `Busy`, resumes and answers the unread requests exactly once. |
| `update` | A queues a TLS 1.3 KeyUpdate. B flushes the retained output and continues the conversation. |
| `rollback` | A cancels after B has prepared. B never gains the socket and A answers all nine requests. |
| `refuse` | B requires a different policy. Preparation fails and A keeps the original connection. |
| `revoked` | B passes initial verification, then loses authorization. A has committed and exited. B refuses to activate, so the connection closes after one reply. |

The `live-` cases run those seven scenarios again with split preparation. The supervisor holds B before control authentication until A has sent two more numbered replies on the same socket. A answers a fourth request after authentication and before capture. In `live-refuse`, B rejects the peer at staging. In `live-revoked`, the connection closes after the fourth reply.

Two more cases exercise the limits of early setup. In `live-misbound` the grant and B's dormant socket agree with each other but differ from A's live endpoint. A rejects the switch at the boundary and resumes. In `live-declined` B rejects the policy before authentication completes. A never parks and keeps serving.

The deliberate hold tests ownership. Its duration is artificial. Use the [timing guide](latency.md) to measure a real pause.

Run [the continuous traffic comparison](tls-measurements.md) to measure pauses separately. The packaged checks repeat all 16 scenarios per role with [metrics](telemetry.md#tls-worker-steps), [logging](logging.md) and a saturated log queue. Each run checks the same socket, reply order and owner. The logging check reconciles each measured duration and result with the corresponding record.

For an upgrade across library releases, [exercise both directions](versions.md). After commit a return needs a fresh grant and a new process of the earlier build.

## Interrupted workers

Run `bash scripts/verify-package.sh --tls` to exercise the [recovery cases](../tests/tls_recovery.py) from the crate. Each case uses a new loopback peer, an independently compiled A and B, and one authenticated TLS 1.3 connection. The listener closes before negotiation. The supervisor verifies the peer identity, reply sequence and answering build. There is no reconnect path or request retry in the test.

The supervisor waits for observed boundaries before stopping one of its own workers. In particular, the replacement reports when it reads commit and when it observes exit. The [test observer](../examples/common/tls_recovery.rs) queues these events without performing I/O in the callback. They are evidence for the test only. An event cannot grant socket ownership.

| Case | Interruption | Required outcome |
| --- | --- | --- |
| `cancel-setup` | A drops the authenticated channel before parking | A stays active |
| `peer-loss` | B exits before A tries to park | A refuses preparation and resumes |
| `boundary-expiry` | The original deadline passes before A parks | A refuses preparation and resumes |
| `cancel-ready` | B exits after staging and A explicitly rolls back | A resumes |
| `source-loss` | A exits after staging without committing | B refuses and the peer must reconnect |
| `signal-error` | B exits after staging and A calls commit anyway | Commit returns an error and consumes A. Recover cold |
| `missing-report` | A sends commit and exits without notifying the supervisor | Only B can confirm activation and serve |
| `exit-delay` | A stays alive after B reads commit | Queued requests get no reply until A exits. B then answers each once |
| `exit-expiry` | A is still alive when B's wait expires | B refuses without reauthorization. Recover cold |
| `post-commit` | B exits after reading commit, before A exits | Neither worker resumes. Recover cold |
| `post-activation` | B exits just after activation | A remains retired. Recover cold |

A answers the first four requests in every case. A surviving owner answers eight more on the original connection and exchanges `close_notify`. **Recover cold** means the peer observes closure after the four replies. The host must start a fresh authenticated session if service is still needed. Resolve ambiguous application writes separately. The tests do not replay them. A failed commit call and a missing supervisor report are different observations. Neither authorizes restarting A.

Both roles run with plain workers and with [metrics and logging](logging.md). The checks reconcile the steps and errors reported by workers that exit normally. A forcibly stopped worker cannot flush a final report. The supervisor verifies child exit status, closes its descriptors, removes the local listener and checks the descriptor count after every case. The two deadline tests use four-second local grants. A 30-second watchdog bounds each test before teardown. These deliberate waits do not measure customer latency.

The full package check also runs eight active connections in two groups of four. One request stays open for at least 250 ms. During promotion, its neighbors keep serving on A until the slow reply. During rollback, neighbors can resume on A before that reply. Traffic on the other group must continue. One worker's exit still applies to all its sockets. See [measured worker sizes](tls-measurements.md#one-slow-request) for larger loads.

## Enroll before the handshake

Both peers must use a full TLS 1.3 handshake with X.509 client authentication. Configure one expected DNS name, one ALPN, and the AWS-LC TLS_AES_128_GCM_SHA256 suite. Use the explicit provider in this example so other TLS users in the process keep their own defaults.

```rust
use live_handoff::tls::{self, rustls, server};
use rustls::pki_types::DnsName;
use std::net::TcpStream;

fn enroll(
    socket: TcpStream,
    config: rustls::ServerConfig,
    name: DnsName<'static>,
    policy: [u8; 32],
) -> Result<server::Server, tls::Error> {
    let profile = server::Profile::new(config, name, policy)?;
    server::Server::new(profile, socket)
}

let builder = rustls::ServerConfig::builder_with_provider(tls::provider().into())
    .with_protocol_versions(&[&rustls::version::TLS13])?;
# let _ = builder;
# Ok::<(), rustls::Error>(())
```

Finish the builder with a mandatory client verifier, the service certificate and its key. Set one ALPN protocol. For outbound use, supply trusted server roots, a client certificate and the expected server name to the corresponding client profile. See `server_config` and `client_config` in the worker. Read and write through the enrolled owner. An ordinary rustls connection cannot be converted after the fact.

The profiles disable session resumption and key logging. Early data, half-RTT writes, secret extraction, raw public keys and FIPS configurations are outside this profile. Use a fresh handshake when the peer or service needs a different policy.

## Authenticate while serving

On A, keep a clone of the profile used at enrollment. Give the clone, a fresh direct control connection and the approved grant to a setup task. Start B's `receive` at the same time. B authenticates A, then waits for an offer without touching application traffic. Only A handles requests. Setup uses neither the live socket nor a copy of its TLS state.

```rust
use live_handoff::tls::{self, rustls, server};
use std::{io, os::unix::net::UnixStream, thread::{self, JoinHandle}};

fn start(
    profile: &server::Profile,
    control: UnixStream,
    identity: rustls::ServerConfig,
    grant: tls::Grant,
) -> io::Result<JoinHandle<Result<server::Preflight, tls::Error>>> {
    let setup = profile.clone();
    thread::Builder::new().spawn(move || setup.preflight(control, identity, grant))
}

fn at_boundary(
    active: server::Server,
    ready: server::Preflight,
) -> Result<server::Prepared, server::Refused> {
    active.prepare_with(ready)
}
```

1. Continue dispatching on the active owner. Collect the task result on a control thread or after `is_finished()`. A blocking join in the request loop would put setup back on the critical path. If setup fails, keep serving on A.
2. When setup succeeds, finish the current exchange and account for application buffers. If you cannot reach a safe boundary within the original deadline, drop the single-use preflight and keep A active. A retry requires a new operation, grant and channel.
3. Stop dispatching that socket, start the [pause timer](telemetry.md#tls-worker-steps) and call `prepare_with`. The source checks the worker, deadline, socket, policy and **current** connection state. Only now can B verify the offered state and initial authorization.
4. [Resolve ownership](#commit-and-recovery). Register a recovered A immediately, independently of its neighbors. On promotion B also needs source exit, fresh authorization, activation and any required flush. Stop the timer when the selected owner can actually handle work.

For an outbound connection use `client::Profile`, `client::Grant`, `client::Preflight` and `client::Client` in the same sequence. The [worker example](../examples/tls.rs) runs both paths. The original `prepare` call still works when a longer pause is acceptable. It performs control authentication while the endpoint is parked.

A process serving multiple endpoints has a shared exit condition. A [bounded supervisor](groups.md) can start other groups while a busy worker continues serving. Plan its exit before committing any of them. Keep serving neighbors while a slow request finishes, or use smaller worker groups for independent exit. Set a policy for partial failure before starting. Rolling back one endpoint cannot undo a commit on another. For a canary that must remain reversible, keep the TLS owner on A and [route individual requests](rollout.md) until the commit decision.

## Choose a stopping point

Stop new work on the selected connection at an application boundary. Account for outstanding application buffers and side effects before transferring. Kernel input stays with the socket. Both workers must use matching profiles.

- **Idle** is the default. Flush writes and finish reading the current record. Preparation refuses if rustls has queued bytes.
- **Buffered** uses `profile.with_buffer_limits(limits)`. Cap partial input records, unread plaintext and unsent TLS output separately. A zero limit refuses any bytes in that queue. `owner.buffered()` reports lengths only.
- **Pending key update** uses `profile.with_key_update_handoff(limits)` in place of the buffered option. Reserve enough output for one trailing KeyUpdate including any earlier bytes. Flush retained output on activation, even when there are no new requests.

Each [queue limit](../verification/limits/README.md) is inclusive. If the source has written 13 bytes of a 27-byte update request and no other output is pending, an output cap of 14 admits the remaining suffix. A cap of 13 refuses it without advancing the source. A deferred reply must still include the entire update, and [its write position](../verification/progress/README.md) must be zero in the new generation. If progress is ambiguous, finish the write on the current owner before trying another handoff.

These bounds apply to rustls queues. They never transfer an application heap, running tasks, parser state, request effects or cache references. The [TCP rollout controller](rollout.md) can keep the host terminating TLS while routing application requests to different handlers. Moving a TLS owner is a separate operation.

## Supervisor contract

1. Run the two approved workers under the same isolated service UID, PID namespace and network namespace. Require trusted executable and library mounts, procfs, Linux peer credentials, socket cookies and pidfds. Control process lifetime, loaded libraries and launch environment. Prevent unexpected exec, descriptor forwarding or concurrent I/O.
2. Record the socket cookie at accept or connect. Keep a dormant duplicate for the replacement. B must never register or drive that socket before `receive` succeeds.
3. Supply each worker with the same fresh `tls::Grant` independently. Bind a unique nonzero operation, the policy covering the service, tenant and authorization rules, both process IDs, distinct approved executable digests, distinct control certificate pins, the socket cookie and the original client's leaf pin. For an outbound endpoint use `client::Grant` with the upstream server pin too. Use a bounded monotonic deadline. Check identities against your own authority.
4. Use separate control identities and a fresh Unix connection directly from B to a listener created by A. A socket pair created by the supervisor cannot establish these worker identities. Keep the channel exclusive and impose a setup deadline.
5. A calls `preflight` and then `prepare_with`, or uses `prepare`, while B calls `receive` with its fresh profile, expected control DNS name and application authorization callback. B rechecks the peer and current policy before readiness and after A exits. Make the callback safe to call twice. Keep the handoff state and certificates out of logs.

### Budget the whole attempt

Use a single monotonic deadline for setup, the wait for a safe boundary, preparation, commit, source exit and activation. Hand each worker the remaining budget. Do not restart it after preflight. Give application reads, writes, authorization callbacks and shutdown their own bounded waits. A grant cannot interrupt a blocking host callback. Keep a supervisor deadline for reaping a failed worker and confirming the final owner. If activation expires after commit, fence the old worker and require a fresh connection.

## Commit and recovery

The [TLS ownership proof](../verification/tls/README.md) checks the shared Rust actions for setup, refusal, rollback, release and signal delivery outcomes, as well as the replacement's checks for commit, exit and final authorization. The source releases its endpoint before attempting to send. Even a send error cannot restore that endpoint. Both roles still have to install their pending state successfully before returning an active endpoint. If a check fails after commit, the application must open a new connection and resolve any outstanding work separately.

| Observation | Action |
| --- | --- |
| Setup fails or is cancelled | Keep dispatching on A. Discard the attempt and use a fresh grant on retry. |
| A receives `Refused` before commit | `refusal.resume()` returns the original owner. Resolve the cause or drain. |
| A has a `Prepared` owner and elects to cancel | Call `prepared.rollback()` and continue on A. B cannot activate. |
| A calls `prepared.commit()` | Relinquish ownership permanently and exit promptly. A successful commit still requires A to exit before B can activate. |
| B receives an active owner | Flush the owner, register it once and acknowledge activation to the supervisor. |
| Commit outcome or activation is uncertain | Keep A closed. Reconcile B with the supervisor. If ownership cannot be established, recover cold. Never replay an ambiguous write. |

One transfer covers one TLS endpoint. A proxy needs an application decision for both directions. Two independent commits do not provide atomic proxy or cache handoff. A process hosting many connections must account for all of them before exiting. Validate the exact pair of builds, including rollback, before a deployment.
