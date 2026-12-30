# Live Handoff

**A/B deploy Rust services on live TCP connections.** Route selected requests to a second build, observe what happens, then promote or roll back. A slow client can finish on the original build while another client tries the new one.

Linux x86-64 · IPv4 TCP · Rust 1.93.0 or newer · [Apache-2.0](https://github.com/eden-dev-inc/live-handoff/blob/main/LICENSE) · [crates.io 0.9.0](https://crates.io/crates/live-handoff/0.9.0) · [Rust API](https://docs.rs/live-handoff/0.9.0/live_handoff/)

[Deploy and roll back](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/deploy.md) · [Measured latency](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/latency.md) · [TCP policies](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/policies.md) · [Memory limits](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/memory.md) · [Recovery](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/recovery.md)

Use **[rollouts](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/rollout.md)** to change handlers at request boundaries. The original process keeps the sockets and controls application effects. Use **[TCP handoff](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/policies.md)** to move one server connection or one proxy pair to a cooperating replacement process. Your application defines safe stopping points and rebuilds process-local state.

**TLS termination** is opt-in. Version `0.9.0` includes the [rustls fork](https://github.com/eden-dev-inc/live-handoff/blob/main/rustls/README.md) inside the same crate. Enable `tls` to move an enrolled TLS 1.3 server or client connection between workers. Follow [the TLS guide](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls.md) for mutual authentication, compatible builds and supervisor requirements.

With [live preparation](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls.md#authenticate-while-serving), A keeps answering requests while it authenticates B. [Telemetry](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/telemetry.md#tls-worker-steps) measures each socket's pause from parking until its owner can serve again. Promotion includes the wait for A to exit.

Use [worker groups](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/groups.md) to limit concurrent transfers. Independent source processes can promote in any order. Connections on the same source still share its exit requirement.

**[Roll a TCP worker](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/supervisor.md)** with the optional `supervisor` feature. Prepare a fresh process under traffic and move its predecessor's server sockets. Connections on the moving worker pause together while neighboring workers keep serving existing and new clients. Review the [CPU and client timings](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/supervisor.md#results) before choosing a worker size.

## Add it to a service

For the [rolling supervisor](https://docs.rs/live-handoff/0.9.0/live_handoff/supervisor/), run this command in each worker and supervisor application.

```sh
cargo add live-handoff@=0.9.0 --features supervisor
```

For basic TCP handoff, add this dependency to your application's `Cargo.toml`. If you already have a `[dependencies]` table, add just the second line.

```toml
[dependencies]
live-handoff = { version = "=0.9.0" }
```

Run `cargo check` and import the crate as `live_handoff`. Keep your application's `Cargo.lock` with the build. To try a local change, follow [Install from source](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/provenance.md#install-from-source).

| To add | Cargo feature | What the host provides |
| --- | --- | --- |
| [Rolling TCP workers](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/supervisor.md) | `supervisor` | A stable listener, trusted child builds and independent server sockets |
| [Signed upgrades from Rust](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/management.md) | `management` | An authenticated operator, a pinned verification key and a private staging directory |
| [TLS 1.3 handoff](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls.md) | `tls` | Mutual authentication, approved workers and a supervisor |
| [Retained cache](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/cache.md) | `shardmap` | Compatible mapped state and a recovery plan |
| [Metrics](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/telemetry.md) | `telemetry` | A fast-telemetry runtime and exporter |
| [Structured events](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/logging.md) | `logging` | An Eden Logger writer and a bounded queue. Includes metrics. |

TCP works with no features. To add TLS, run `cargo add live-handoff@=0.9.0 --features tls`. Construct the client and server configurations with `live_handoff::tls::rustls`. Applications upgrading from the earlier two-package layout should remove the separate fork dependency and any Cargo override, then rebuild both workers. A configuration from a separately compiled rustls has a different Rust type. For telemetry, logs and retained state, add `features = ["logging", "shardmap"]` to the dependency. Include `"tls"` in that list if the same application also terminates TLS.

## Try it locally

Run the two-build canary on Linux x86-64 with Rust and Cargo, Git, Bash, GNU coreutils, Python 3.12, a C toolchain and CMake. Cargo downloads dependencies from crates.io. The example uses loopback TCP. You can run it as an ordinary user without a running service.

```sh
git clone https://github.com/eden-dev-inc/live-handoff.git
cd live-handoff
git rev-parse HEAD
cargo run --locked --example rolling --features supervisor
bash scripts/verify-package.sh --canary
```

The rolling example replaces one worker and returns to the original build on a fresh process. The same client sees generations 1, 3 and 4. A second worker answers both its original client and a new arrival during the transfer. See [how to recover an interrupted replacement](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/supervisor.md#recover-a-single-slot).

To run an upgrade through the Rust API, install OpenSSL 3 and run `bash scripts/verify-package.sh --managed`. The [managed example](https://github.com/eden-dev-inc/live-handoff/blob/main/examples/managed.rs) signs a build outside the service, pauses a failed canary and rolls back. A fresh attempt promotes the same process that handled the successful canary. A second scenario withdraws permission after staging. See [the management guide](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/management.md) to connect your existing admin API.

The TLS tests generate fresh identities using Python and OpenSSL. For the two-build TLS example, install OpenSSL and run `bash scripts/verify-package.sh --tls`. The example checks both roles against a local peer. The [interruption tests](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls.md#interrupted-workers) show when the original connection survives a worker failure and when the peer must reconnect.

Run `bash scripts/verify-package.sh --versions` to [check both directions](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/versions.md) between this checkout and the earlier releases 0.6.6 and 0.8.0. The test repeats an upgrade and return on the same connection for TCP and both TLS roles. Every return uses a fresh worker. The rolling pool requires supervisor support on both sides.

The canary check packages this source and builds [two independent applications](https://github.com/eden-dev-inc/live-handoff/blob/main/examples/rollout.rs).

The example opens two connections to build A. One client starts a request and waits before sending its last byte. The operator selects a 50% canary, previews the two assignments, then starts the rollout. The demo verifies which executable answers each request.

| Step | Fast client | Slow client |
| --- | --- | --- |
| Start on A | Request 1 finishes on A | Request 2 starts on A |
| Enable B for the selected client | Request 3 finishes on B | Request 2 is still open |
| Continue on the same sockets | Request 5 stays on B | Requests 2 and 4 finish on A |
| Roll back | Request 6 returns to A | Request 7 stays on A |

Look for `phase=RolledBack requests=7` on standard output. The `canary_ns` line on standard error reports startup, routing changes and the first replies. The demo checks every result and rejects duplicate replies. Both original connections stay open through rollback. This example picks one of two clients using a fixed operation ID. In a real deployment a percentage selects buckets, so small cohorts can be uneven.

The [rollout controller](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/rollout.md) also supports blue-green deployment, named connections and trusted groups. A owns the sockets and application effects until final promotion. Routing new requests to B and transferring ownership to B are separate decisions.

## Plan a deployment

Read the [operator walkthrough](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/deploy.md) for a 5% → 25% → 100% rollout, a rollback with a request in flight and the point where recovery requires a new deployment. The [controller guide](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/rollout.md) shows how to choose a build for each request. The host owns dispatch, authorization and timeouts.

In [200 loopback trials with TLS](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls-measurements.md#results), all 60,490,286 replies arrived in order on the original connections. At 256 connections with eight sockets per worker and one active group, the median p99 pause was **4.580 ms inbound** and **5.158 ms outbound**. For request latency we took the p99 on each socket, then the p99 across sockets. The corresponding medians were **29.137 ms** and **32.758 ms**. See the [4,096-connection results](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls-measurements.md#worker-timing) and compare [client RTT, socket pause and rollout time](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/latency.md) before choosing a limit.

## Choose a connection policy

Compare [Live Handoff and Shellflip](docs/shellflip.md) to see which process answers the next request on an open connection. See the [policy guide](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/policies.md) for complete examples.

| Situation | Selection |
| --- | --- |
| Keep a mutually authenticated TLS endpoint enrolled before the handshake | [`tls` feature](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls.md) |
| Keep one server stream or both legs of one byte proxy | `Connections::handoff()` |
| Let finite requests finish, abort on timeout | `Connections::drain(Duration::from_secs(30))` |
| Force only the connections left at the deadline | `Connections::drain(limit).on_timeout(Timeout::RecycleRemaining)` |
| Disconnect all tracked clients after the new service is ready | `Connections::recycle_all()` |

### A prepares and commits TCP

At a safe protocol boundary with empty buffers, stage the paused connection. The host selects a trusted executable and an application compatibility profile shared by both builds.

```rust
use live_handoff::{Committed, Connections, Flow, Operation, Upgrade};
use std::{io, net::TcpStream, process::Command, time::Duration};

fn replace(upgrade: &mut Upgrade, socket: TcpStream, next: Command)
    -> io::Result<Committed>
{
    upgrade.stage(Flow::server(socket))?;
    let operation = Operation { id: 101, profile: 1 };
    let ready = upgrade.prepare(next, operation, Duration::from_secs(10))?;
    ready.commit()
}

let mut upgrade = Upgrade::new(Connections::handoff());
```

Keep `upgrade` in the supervisor. On a preparation or commit error, recover the original parked flows with `upgrade.resume()`. After a successful commit, call `committed.confirm(timeout)`. A missing reply requires a status check. The source cannot resume. Retain the child handle for supervision and reaping.

### B accepts TCP once

Run this only in the successor entry point after initializing its application state. It receives a private control channel on stdin. No TCP descriptor is exposed to application code before commitment.

```rust
use live_handoff::{Activation, Shape};
use std::time::Duration;

fn start_replacement() -> std::io::Result<Activation> {
    Activation::receive(1, Shape::Server, Duration::from_secs(15))
}
```

Use `Shape::Proxy` for a pair. For drain and recycle, give A the listener with `with_listener`, account for every connection and have B receive `Shape::Listener`. The application decides when requests end and owns all peer and build admission.

## Run the other examples

Run these commands from the source checkout. Each uses the same executable for both roles. The full verification script builds two applications from the packaged library.

```sh
cargo run --locked --example rollout -- promote
cargo run --locked --example rollout -- rollback
cargo run --locked --example rollout -- expire
cargo run --locked --example server
cargo run --locked --example proxy
cargo run --locked --example policies
cargo run --locked --features shardmap --example cache
bash scripts/verify-package.sh
```

* **Server and proxy.** The client completes a partial request after A exits. The proxy retains both legs, finishes a partial send and preserves a half-close. Try `server -- refuse` or `proxy -- abort` to keep A serving.
* **Cache.** After A exits, the client reads 41 on its original connection. The retained value keeps its expiry. B's local `Arc<AtomicU64>` starts at zero. See the [cache walkthrough](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/cache.md).
* **Timing.** Run `cargo run --locked --release --example measure` to compare steady-state round trips with the time spent preparing and committing a replacement. A connection can survive a pause in replies. Measure that pause under your workload before setting a latency target.

## Compatibility

| Component | Supported in 0.9.0 | Plan for other cases |
| --- | --- | --- |
| Rolling pool | One replacement at a time, at least two workers and IPv4 server sockets | Retain host authorization and supervision. Use the separate TLS protocol for enrolled endpoints. |
| Management | One signed TCP candidate per coordinator on Linux with procfs | Supply authenticated control and restart supervision. Use the separate TLS and cache handoff APIs for those resources. |
| Platform | Same-host Linux x86-64, Rust 1.93.0, IPv4 TCP | Qualify a separate pair before expanding the profile |
| Application builds | Independently built A and B with a common profile, wire version and agreed safe point | Refuse incompatible handoff or drain into a new connection |
| Handoff | One server flow or proxy pair, an optional listener and up to 16 KiB each of unread and pending bytes per leg | Drain or recycle if the state cannot be represented |
| TLS feature | One enrolled TLS 1.3 client or server per handoff, including bounded queues | Use an opaque relay or drain unenrolled connections |
| Drain and recycle | A tracked set and one listener moved to B | Coordinate every worker before proceeding |
| Progressive rollout | One request at a time per connection, multiple connections, two compatible handlers and A as sole owner until promotion | Supply trusted groups, dispatch, deadlines and final ownership confirmation in the host |
| Cache feature | ShardMap 0.12.1, retained Format 5, matching limits and available virtual address range. The example uses one exact engine across two application builds. | Refuse a different profile before commit. Qualify any engine pair separately. |
| Application state | Explicit TCP progress, kernel state and optional encoded cache entries | Rebuild heap objects, tasks and protocol state separately |

## What the ownership proofs cover

The [release admission proof](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/admission/README.md) checks that the attempt ID and candidate release strictly increase against the supplied baselines. The supervisor maintains those baselines across restarts.

Use the [release verification guide](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/README.md) to check every decision against one archive. Review the [deployment checklist](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls.md#deployment-checklist) before enabling TLS in a service.

The [rolling worker proof](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/custody/README.md) checks which owner can reopen a sealed route before and after release. Its model excludes restoring an old owner after release.

The [worker admission proof](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/capacity/README.md) checks that starting a group fits both the roster and the configured concurrency limit for the supplied counts.

The [routing proof](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/routing/README.md) checks the admission decision for each connection. Under the controller model, a slow request keeps its original handler while another connection moves to the candidate. Health pauses, expiry and rollback affect future admissions.

The [promotion gate](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/promotion/README.md) checks the full wave, deadline and health before transfer, and requires all admitted work to finish. A [separate proof](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/identity/README.md) checks that the ID increases on promotion, matches exactly on confirmation and always uses the same profile.

When the host loses a transfer reply, a late cancellation must never reopen the old worker. The [Anneal and Lean guide](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/confirmation/README.md) shows how to reproduce the proof for all 12 inputs to the pending-transfer decision and how a deliberately unsafe rollback fails it. Lean models the resulting states, including repeated reports and fencing. The host must authenticate reports, implement the effects and establish exclusive ownership.

The [TLS ownership proof](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/tls/README.md) checks all 14 inputs to a decision shared by the client and server. The source can keep serving during preflight, resume after refusal or rollback, and must release the endpoint before signaling commit. A replacement needs an explicit commit, evidence of source exit and a fresh authorization check before installing connection state. The model explains why a failed commit attempt cannot authorize the old worker to resume. Separate proofs check the [queue byte limits](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/limits/README.md) and [output progress](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/progress/README.md) for buffered connections. The archive contains all proofs and the Rust source they check. Building or running the service requires neither Anneal nor Lean.

## Limits and recovery

* Explicitly save read-ahead, partial sends and half-close state. A successful transport write cannot establish that an application operation committed. Never replay an ambiguous write.
* A process change discards ordinary heap state. Read [what survives](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/memory.md) before choosing a cache strategy.
* See [recovery and supported use](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/recovery.md), [package provenance](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/provenance.md), [contributing](https://github.com/eden-dev-inc/live-handoff/blob/main/CONTRIBUTING.md), [private reporting](https://github.com/eden-dev-inc/live-handoff/blob/main/SECURITY.md), [changes](https://github.com/eden-dev-inc/live-handoff/blob/main/CHANGELOG.md) and the [license](https://github.com/eden-dev-inc/live-handoff/blob/main/LICENSE).
