# Roll one TCP worker at a time

Use a rolling pool when your Rust service already has independent workers. A stable process accepts new clients and passes each IPv4 TCP socket to a worker. That worker does all application I/O. During an upgrade the supervisor replaces one worker and keeps routing new arrivals to the others. Existing connections stay with their original worker until it reaches a safe point.

Enable the [supervisor API](https://docs.rs/live-handoff/0.9.0/live_handoff/supervisor/) in the host and both worker builds. Add this entry under `[dependencies]` in each application's `Cargo.toml`.

```toml
live-handoff = { version = "=0.9.0", features = ["supervisor"] }
```

## Run it

On Linux x86-64 with Rust 1.93.0 and pidfds, run the [example](../examples/rolling.rs) as an ordinary user from the [Live Handoff checkout](../README.md#try-it-locally). Cargo runs examples from the current package.

```sh
cargo run --locked --example rolling --features supervisor
```

The example uses one executable for all generations and keeps one listener open. The [two-build check](#exercise-failures) uses separate executables.

| Step | What the client sees |
| --- | --- |
| Prepare generation 3 | Generation 1 still answers request 1 on the original connection. |
| Park generation 1 | Generation 2 answers requests 2 and 3 for a neighbor and a new arrival. |
| Release and confirm | Generation 3 answers request 4 on the original connection. |
| Return using a fresh worker | Generation 4 answers request 5 on that same connection. Generation 2 answers requests 6 and 7 on the other two. |

Before release, abort a prepared transfer if the candidate fails its health check. After release, [resolve the pending ticket](#recover-a-single-slot) before starting a return deployment. A return starts a fresh process of the earlier build with a new ID. Never restart I/O on a retired worker.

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
bash scripts/verify-package.sh --rolling-latency --connections 4096 --period-ms 200 --trials 3 --separate-cpus
```

Each JSON line pairs an unchanged service with a rolling service. Clients send 240 numbered exchanges per socket at 100 or 200 ms intervals with at most one request outstanding per connection. The controller replaces the first worker and then the second, then returns each to A. The four changes start 60 request periods apart (6 or 12 seconds). The control uses a status query in place of each supervisor call. In the rolling run, `prepare_ns` times initialization and `apply_ns` times the transfer through confirmation. Both `roll_ns` and `return_ns` include the planned spacing. None measures client downtime.

Compute nearest-rank p99 for each socket and then p99 across sockets. The moving and peer windows use 120 requests per socket, selected by the targeted worker in each quarter of the run. The first-reply columns separately count one RTT per client per change. For a moved connection this is the first response from the new generation. For peers and controls it is the first response received at or after the client driver issues Apply. Sender lag is recorded separately. Compare both tails before changing the number of sockets on a worker.

### Results

Two single-threaded Rust workers, their supervisor and each temporary replacement shared two reserved physical cores. The Python client driver used a separate core. Both builds used the telemetry feature on Linux x86-64 with Rust 1.93.0. Each trial paired the same loopback workload with and without a deployment. At each setting the first and third pairs started with the control. The second started with the upgrade. All 12,165,120 measured requests across nine pairs received one ordered reply on their original socket.

**Client round trips in milliseconds.** Take the median of three runs after computing the per-connection tails above. For the control, label each window by the slot that would have moved. The first-reply columns give the median of the twelve first-reply p99s from the rolling runs. A request can miss a brief pause entirely at these send intervals.

| Clients / interval | Moving slot, control → roll | Peer, control → roll | First on replacement | First on peer |
| --- | ---: | ---: | ---: | ---: |
| 256 / 100 ms | 2.866 → 2.840 | 2.166 → 2.848 | 3.179 | 1.919 |
| 4,096 / 200 ms | 3.638 → 53.033 | 5.059 → 2.859 | 54.274 | 2.928 |
| 4,096 / 100 ms | 47.979 → 65.573 | 47.717 → 58.060 | 65.616 | 35.258 |

**Service CPU as a percentage of one core.** Each sample includes the supervisor, live workers and retired children. The driver is excluded. The two CPU columns are medians. Calculate each difference within its own pair before taking the median. With 100 clock ticks per second and 24 or 48 seconds of traffic, a single tick is about 0.042 or 0.021 percentage points. The difference includes preparation.

| Clients / interval | Control | Rolling | Added percentage points by pair | Median added |
| --- | ---: | ---: | --- | ---: |
| 256 / 100 ms | 5.875% | 6.083% | +0.458, +0.625, +0.041 | +0.458 |
| 4,096 / 200 ms | 41.770% | 40.083% | +0.292, -0.771, -1.687 | -0.771 |
| 4,096 / 100 ms | 71.954% | 72.895% | +0.858, +0.637, +1.545 | +0.858 |

At the 200 ms interval the observed differences crossed zero. Three pairs with this much variation cannot establish a CPU saving.

**Supervisor time in milliseconds.** Prepare and apply are medians over twelve individual changes. The next two columns sum the two apply calls per direction and take the median over three runs. The final two include the intentional wait between workers. Preparation runs alongside live traffic. The grant and acknowledgement can finish before a client receives its next response.

| Clients / interval | Prepare | Apply | Apply A → B | Apply B → A | Elapsed A → B | Elapsed B → A |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 256 / 100 ms | 1.128 | 4.026 | 7.906 | 8.766 | 6006.969 | 6005.011 |
| 4,096 / 200 ms | 1.090 | 50.091 | 103.120 | 99.738 | 12053.319 | 12051.487 |
| 4,096 / 100 ms | 1.143 | 52.269 | 107.305 | 102.855 | 6130.566 | 6086.347 |

**Check the sender before interpreting a tail.** The client clock starts at the actual send. Sender lag measures how late that send was relative to the schedule. These are maxima across the three trials at each setting.

| Clients / interval | Control lag (ms) | Rolling lag (ms) | Largest first-reply p99 on replacement (ms) | Largest first-reply p99 on peer (ms) |
| --- | ---: | ---: | ---: | ---: |
| 256 / 100 ms | 17.049 | 20.734 | 5.807 | 3.391 |
| 4,096 / 200 ms | 22.009 | 31.400 | 59.887 | 4.122 |
| 4,096 / 100 ms | 76.332 | 129.177 | 99.106 | 48.539 |

At 4,096 connections and 100 ms spacing, the driver fell up to 76 ms behind in the control and 129 ms during a roll. The control itself had a moving-slot tail of 48 ms. Treat this as a stress test. It cannot isolate the cost of an upgrade.

At 200 ms spacing the same 4,096 connections sent requests at half the rate. Across three runs the median tail was 53 ms for the worker moving 2,048 sockets and under 3 ms for its peer. Each worker still shares one pause across its sockets. Size workers using the first-reply tail as well as the per-connection p99. Use your actual application and hardware before setting a latency target.

The benchmark used [this source](https://github.com/eden-dev-inc/live-handoff/commit/d7b83061c60f27bc40592916a3ee07c123148a8f) and a local package with SHA-256 `dc4ed8430992bc5a905e5caa4a1d640ed364c9a0dc098477f1f2474915756378`. Each JSON line includes the two executable digests, CPU and wall times, reply counts and individual change timings.

| Trial summaries | SHA-256 |
| --- | --- |
| [100 ms interval](rolling-100.jsonl) | `adf6c3ffe9a01751d2c0ce6a27c19736b3180f71b40647fd809ef514bd0c2ea4` |
| [200 ms interval](rolling-200.jsonl) | `58bef6a01112d05fb922d527d4f2fb95968921084a74f9dd76a5bc1a1f2418ee` |
