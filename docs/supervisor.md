# Roll one TCP worker at a time

Use a rolling pool when your Rust service already has independent workers. A stable process accepts new clients and passes each IPv4 TCP socket to a worker. That worker does all application I/O. During an upgrade the supervisor replaces one worker and keeps routing new arrivals to the others. Existing connections stay with their original worker until it reaches a safe point.

The opt-in `supervisor` feature ships in the same crate. Use [a source dependency](provenance.md#install-from-source) before publication. For a released build, enable it in your dependency table.

```toml
live-handoff = { version = "=0.9.0", features = ["supervisor"] }
```

## Run it

On Linux x86-64 with Rust 1.93.0 and pidfds, run the [example](../examples/rolling.rs) as an ordinary user.

```sh
cargo run --locked --example rolling --features supervisor
```

One executable starts two processes. Requests on the first connection report generation 1, then 3, then 4. Both a neighboring client and a newcomer get replies from generation 2 during the pause. The same listener stays open. The [two-build check](#exercise-failures) uses separate executables.

## Wire it into an application

Each executable initializes its serving state, then calls `Worker::join` on the channel inherited as standard input. Use the same nonzero profile for compatible builds. A worker announces readiness after your initialization and waits for an explicit grant. Standby descriptors remain dormant until the previous process exits successfully.

```rust
use live_handoff::{Endpoint, supervisor::Worker};
use std::{io, time::Duration};

fn serve(on_ready: impl FnMut(&mut Endpoint) -> io::Result<bool>) -> io::Result<()> {
    let budget = Duration::from_secs(60);
    let worker = Worker::join(1, budget)?;
    worker.serve(budget, on_ready)
}
```

The built-in loop uses one thread and Linux epoll per worker. The [example callback](../examples/common/rolling_worker.rs) handles short reads and writes. Return `Ok(true)` to keep a socket and `Ok(false)` to close it. Finish or checkpoint each operation before returning. Preserve the unread prefix of a request and the exact unsent tail of a response in [`Progress`](policies.md). Return promptly. A slow callback delays **all connections on its worker**. Treat local client disconnects locally. A fatal callback error terminates the worker.

With your own reactor, poll the worker's `AsFd` descriptor alongside its clients. Call `control` only at a safe boundary. Stop concurrent I/O first, keep the connection vector complete and remove closed sockets. After `Update::Retire`, exit successfully. A control error requires a failed exit. Never issue another socket operation on a retired worker.

The host retains the supervisor and runs the acceptor independently. For example, initialize the pool with two trusted builds of A.

```rust
use live_handoff::supervisor::{Acceptor, Supervisor};
use std::{io, net::TcpListener, path::Path, process::Command, time::Duration};

fn pool(listener: TcpListener, current: &Path) -> io::Result<(Supervisor, Acceptor)> {
    let (mut pool, acceptor) = Supervisor::new(listener, 1)?;
    for id in 1..=2 {
        pool.start(id, Command::new(current), Duration::from_secs(30))?;
    }
    Ok((pool, acceptor))
}

fn replace(pool: &mut Supervisor, next: &Path) -> io::Result<usize> {
    let ticket = pool.prepare(0, 3, Command::new(next), Duration::from_secs(30))?;
    // The source is still serving. Complete application health checks here.
    // To cancel before transfer, call pool.abort(ticket, cleanup_budget).
    pool.apply(ticket)
}
```

Call `acceptor.accept()` in a loop on its own thread. The [local driver](../examples/common/rolling_driver.rs) shows one arrangement. The dispatcher skips full queues using atomic nonblocking sends. If every worker is unavailable, it retains at most one accepted client and returns `WouldBlock`. Retry with bounded backoff even if the listener receives no new event. Budget the kernel backlog, descriptor limits, standby memory and queue space for your peak traffic. The pool does no CPU pinning. Place each process according to your service's CPU policy.

Reserve fresh, strictly increasing IDs externally across attempts and restarts. A failed launch may consume an ID. Repeat with the next slot and ID only after checking the previous result. To return to A, start a **new** process of the approved earlier binary with a fresh ID. For reversible per-request traffic splits before ownership moves, see [rollouts](rollout.md).

## Recover a single slot

Keep the exact ticket and check `pool.pending()` on every error. `apply` combines `park`, `release` and `recover`. The original monotonic budget covers warmup through permission to activate. Choose worker budgets covering the supervisor deadline and cleanup margin. Bound initialization, callbacks and process termination independently.

| Phase | What happened | Allowed next step |
| --- | --- | --- |
| Ready | The replacement warmed up. The original still serves. | Park or abort. Parking requires another accepting worker. |
| Parked | The route is closed and B staged every connection. | Release once, or abort and verify A resumed. |
| Refused | A reached the checkpoint but B failed staging. | Abort to reap B and resume A, or stop both. |
| Released | A was asked to exit. Restoration is forbidden. | Recover within the original activation deadline or stop both. |
| Unconfirmed | A exited cleanly. B was granted service and may already serve existing clients. | Recover the original acknowledgement. New clients still go to peers. |
| Fenced | The exchange cannot safely continue. | Stop both processes for the ticket. |

`recover(ticket, budget)` cannot resend a grant or extend the authority to activate. A mismatched slot, generation, profile or process ID cannot resolve the transfer. If either participant's state is unknown, keep the slot closed. `stop(ticket)` terminates and reaps both participants. The affected clients **disconnect**. Use `start` for fresh clients and handle ambiguous requests in the application. Dropping the supervisor stops its pool. A controller crash requires external fencing of the entire process group before restarting. This is in-memory coordination.

## Deployment boundaries

* Supply trusted, authorized commands and an exclusive child reaper. Keep standard input private and prevent unexpected descriptor inheritance, exec and forks. The [signed single-transfer API](management.md) is separate. This pool never downloads or verifies binaries for you.
* Use independently owned IPv4 server endpoints and a compatible checkpoint format on both sides. The limit is 16 KiB each for unread and unsent bytes per endpoint. Rebuild ordinary heap objects and background tasks. See [memory boundaries](memory.md).
* Keep TLS termination on the [authenticated TLS path](tls.md#supervisor-contract). A raw socket cannot reconstruct TLS state, a proxy pair, a cache or an application transaction. Use [drain or recycle](policies.md) for incompatible state.

## Exercise failures

Use a clean checkout, Python 3.12 and at least 1,024 file descriptors. This runs the packaged worker example with 256 original connections, plain and instrumented controllers and two independently compiled builds.

```sh
bash scripts/verify-package.sh --rolling
```

The test holds initialization, stalls a parked group, accepts new clients on its peer, kills a standby before release and checks ordered replies after abort. It then carries a partial request across replacement, interrupts confirmation, rejects stale tickets and returns both workers to A. A separate destructive case kills the successor after release and checks that cold recovery closes only the affected clients. See the [decision proof](../verification/custody/README.md) for the formal boundary.

Run `cargo test --locked --features supervisor --test supervisor` for the [process tests](../tests/supervisor.rs). One pauses a staged child until confirmation times out, sends a new client to the peer and then resumes the child. Recovery reads the original acknowledgement once. Interrupted control reads retry within their existing deadline. Another test resets one queued TCP client while its neighbor completes the transfer on the same worker.

## Measure a deployment

Use [service CPU windows](telemetry.md#service-cpu-windows) alongside request round trips. Preserve application traffic throughout preparation. Reserve three physical cores and raise the soft file limit for the larger case. Run from a clean checkout.

```sh
ulimit -Sn 65536
bash scripts/verify-package.sh --rolling-latency --connections 256 4096 --trials 3 --separate-cpus
```

Each JSON line pairs an unchanged service with a rolling service. The clients send 240 numbered exchanges per socket at 100 ms intervals, with one request outstanding per connection. The controller replaces the first worker and then the second, and returns each to A. The four changes start six seconds apart to expose each worker's clients separately. `prepare_ns` and `apply_ns` are distinct supervisor calls. `roll_ns` and `return_ns` include the planned spacing. None measures client downtime.

Compute nearest-rank p99 for each socket and then p99 across sockets. The moving and peer windows use 120 requests per socket, selected by the targeted worker in each quarter of the run. The first-reply columns separately count one RTT per client per change. For a moved connection this is the first response from the new generation. For peers and controls it is the first response received at or after the client driver issues Apply. Sender lag is recorded separately. Compare both tails before changing the number of sockets on a worker.
