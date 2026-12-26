# Keep an enrolled TLS connection open during a worker upgrade

Use this path when your service terminates a mutually authenticated TLS 1.3 connection and the same peer must stay connected while you replace the process. The new worker picks up the original TCP socket and continues the TLS exchange. The peer can see a pause. The application remains responsible for request boundaries and for avoiding duplicate effects.

| What you run | What to use |
| --- | --- |
| A byte relay that never decrypts the stream | Use [TCP handoff](policies.md). The two TLS endpoints stay where they are. |
| A service accepting TLS clients | Start each eligible socket with `tls::server::Server`. |
| A service connecting to a TLS upstream | Use `tls::client::Client` and bind the upstream server identity as well. |
| An existing session started through another TLS stack, an unsupported profile or an untrusted replacement | [Drain or recycle](policies.md) and start a fresh handshake on the new build. |

## Install from the checkout

The `0.5.0` source candidate has an optional `tls` feature. The published 0.4.4 release predates it. Put this repository next to your application and add one dependency.

```toml
[dependencies]
live-handoff = { version = "=0.5.0", path = "../live-handoff", features = ["tls"] }
```

Use `live_handoff::tls::rustls` for the matching configuration and certificate types. The versioned dependency in the root manifest resolves the [library fork](../rustls/README.md) under `rustls/`. A separate dependency on upstream rustls creates a distinct set of types. No application-wide patch is needed for the checkout.

## Try both roles

On Linux x86-64 use Rust 1.93 or newer, a C toolchain, CMake, Bash, Python 3.12 with OpenSSL support, and the OpenSSL CLI. Run from a clean Git checkout.

```sh
bash scripts/verify-package.sh --tls
```

The [supervisor](../scripts/verify-tls.py) creates temporary test identities and launches two distinct builds of [the worker](../examples/tls.rs). For each scenario it accepts one loopback connection and closes the listener. The peer authenticates once. Six scenarios per role check the build that answers each of nine requests and require an orderly TLS shutdown. A seventh revokes permission after commit and checks that neither worker keeps serving.

| Case | Expected result |
| --- | --- |
| `idle` | A answers the first request. B cannot activate during a deliberate hold after commit. B answers the next eight after A exits. |
| `buffered` | A reads one of three requests in a single TLS record. B answers the two unread requests in order and the next six. |
| `over-limit` | Two unread bytes exceed a one-byte cap. A gets `Busy`, resumes and answers the unread requests exactly once. |
| `update` | A queues a TLS 1.3 KeyUpdate. B flushes the retained output and continues the conversation. |
| `rollback` | A cancels after B has prepared. B never gains the socket and A answers all nine requests. |
| `refuse` | B requires a different policy. Preparation fails and A keeps the original connection. |
| `revoked` | B passes initial verification, then loses authorization. A has committed and exited. B refuses to activate, so the connection closes after one reply. |

The deliberate hold tests ownership. Do not use this example as a downtime benchmark. Its local test authority and fixed workload are only for demonstration. The [existing measurements](latency.md) identify the separate workloads they cover.

Run [the continuous traffic comparison](tls-measurements.md) to measure pauses separately. The packaged checks repeat the seven scenarios per role with [metrics](telemetry.md#tls-worker-steps), [logging](logging.md) and a saturated log queue. Each run checks the same socket, reply order and owner. The logging check reconciles each measured duration and result with the corresponding record.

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

## Choose a stopping point

Stop new work on the selected connection at an application boundary. Account for outstanding application buffers and side effects before transferring. Kernel input stays with the socket. Both workers must use matching profiles.

- **Idle** is the default. Flush writes and finish reading the current record. Preparation refuses if rustls has queued bytes.
- **Buffered** uses `profile.with_buffer_limits(limits)`. Cap partial input records, unread plaintext and unsent TLS output separately. A zero limit refuses any bytes in that queue. `owner.buffered()` reports lengths only.
- **Pending key update** uses `profile.with_key_update_handoff(limits)` in place of the buffered option. Reserve enough output for one trailing KeyUpdate including any earlier bytes. Flush retained output on activation, even when there are no new requests.

These bounds apply to rustls queues. They never transfer an application heap, running tasks, parser state, request effects or cache references. The [TCP rollout controller](rollout.md) can keep the host terminating TLS while routing application requests to different handlers. Moving a TLS owner is a separate operation.

## Supervisor contract

1. Run the two approved workers under the same isolated service UID, PID namespace and network namespace. Require trusted executable and library mounts, procfs, Linux peer credentials, socket cookies and pidfds. Control process lifetime, loaded libraries and launch environment. Prevent unexpected exec, descriptor forwarding or concurrent I/O.
2. Record the socket cookie at accept or connect. Keep a dormant duplicate for the replacement. B must never register or drive that socket before `receive` succeeds.
3. Supply each worker with the same fresh `tls::Grant` independently. Bind a unique nonzero operation, the policy covering the service, tenant and authorization rules, both process IDs, distinct approved executable digests, distinct control certificate pins, the socket cookie and the original client's leaf pin. For an outbound endpoint use `client::Grant` with the upstream server pin too. Use a bounded monotonic deadline. Check identities against your own authority.
4. Use separate control identities and a fresh Unix connection directly from B to a listener created by A. A socket pair created by the supervisor cannot establish these worker identities. Keep the channel exclusive and impose a setup deadline.
5. A calls `prepare` while B calls `receive` with its fresh profile, expected control DNS name and application authorization callback. B rechecks the peer and current policy before readiness and after A exits. Make the callback safe to call twice. Keep the handoff state and certificates out of logs.

## Commit and recovery

The [TLS ownership proof](../verification/tls/README.md) checks the shared Rust decision that orders commit, exit and final authorization. Both roles still have to install their pending state successfully before returning an active endpoint. If a check fails after commit, the application must open a new connection and resolve any outstanding work separately.

| Observation | Action |
| --- | --- |
| A receives `Refused` before commit | `refusal.resume()` returns the original owner. Resolve the cause or drain. |
| A has a `Prepared` owner and elects to cancel | Call `prepared.rollback()` and continue on A. B cannot activate. |
| A calls `prepared.commit()` | Relinquish ownership permanently and exit promptly. A successful commit still requires A to exit before B can activate. |
| B receives an active owner | Flush the owner, register it once and acknowledge activation to the supervisor. |
| Commit outcome or activation is uncertain | Keep A closed. Reconcile B with the supervisor. If ownership cannot be established, recover cold. Never replay an ambiguous write. |

One transfer covers one TLS endpoint. A proxy needs an application decision for both directions. Two independent commits do not provide atomic proxy or cache handoff. A process hosting many connections must account for all of them before exiting. Validate the exact pair of builds, including rollback, before a deployment.
