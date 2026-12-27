# Choosing a connection policy

A is the current process. B is a separately built executable the application has already approved. A owns admission until it sends a commit. A logical connection is a server stream or a full proxy pair.

| Requirement | Policy | Example command | What a client sees |
| --- | --- | --- | --- |
| Keep a streaming session at a proven safe point | `Connections::handoff()` | `cargo run --example proxy` | The original endpoints stay connected. The response can pause briefly. |
| Finish finite requests and close cleanly | `Connections::drain(limit)` | `cargo run --example policies -- drain` | Each client finishes admitted work on A. The next connection reaches B after commit. |
| Preserve long requests if the deadline is too short | The same drain with the default `Timeout::Abort` | `cargo run --example policies -- timeout` | Finished clients stay closed. A continues serving remaining clients. |
| Bound the wait and disconnect only stragglers | `Connections::drain(limit).on_timeout(Timeout::RecycleRemaining)` | `cargo run --example policies -- stragglers` | Completed clients close normally. Remaining clients must reconnect after commit. |
| Invalidate all existing sessions or replace incompatible protocol state | `Connections::recycle_all()` | `cargo run --example policies -- recycle` | Every paused client disconnects. A fresh connection reaches B on the original listener. |

To change request handlers gradually, [select a wave](rollout.md) before applying a connection policy. A keeps full transport ownership while the two handlers coexist.

## 1. Preserve an established connection

Use handoff for one IPv4 TCP client or a two-leg byte proxy when both builds understand exactly where to resume. End-to-end encrypted bytes can be opaque to a relay. An application terminating TLS can use the separate [TLS worker protocol](tls.md) if it enrolled the connection before the handshake. Otherwise, drain or recycle the connection. A raw TCP transfer cannot continue a TLS endpoint.

1. Stop dispatching new work. Stop all reads and writes on this flow and join any outstanding operations. Use the exact same approved application profile on both builds.
2. For each leg save bytes already read but unconsumed, the current outbound buffer and how many bytes the kernel accepted. Mark observed EOF and write shutdown. Each retained buffer is limited to 16 KiB. A server can use `Flow::server(stream)` when its user-space buffers are empty and both halves are open.
3. For a proxy call `Flow::proxy(client, upstream)`. A byte read from the client and queued for the upstream belongs in the upstream's pending buffer. Represent it only once. If progress or application effects are uncertain, refuse the handoff.
4. Use `upgrade.stage(flow)?` for an already paused flow. A worker registered with `track` parks only on `Action::Park`. Have B call `Activation::receive` with `Shape::Server` or `Shape::Proxy`. Commit only after the last application check succeeds.
5. Restore the returned state. Call `flush_pending()` before writing newer bytes and process `take_unread()` before reading more. Propagate a read EOF only once the opposite write tail is empty. Preserve request deadlines yourself.

```rust
use live_handoff::{Halves, Progress};

fn checkpoint() -> std::io::Result<Progress> {
    let old_buffer = b"first second";
    let state = Progress::record(b"next fr", old_buffer, Some(6), Halves::default())?;
    assert_eq!(state.pending(), b"second");
    assert_eq!(state.unread(), b"next fr");
    Ok(state)
}
```

If an asynchronous write was cancelled without an exact count, pass `None`. Recover the source at a known boundary before another attempt. Never infer completion by counting attempted bytes.

## 2. Drain dynamically

Use drain when the next protocol boundary is straightforward, such as a finite HTTP/1.1 response. Stop accepting, signal idle workers and let admitted responses finish in order. Announce connection closure where appropriate and implement the protocol's shutdown sequence before `finish()`. See [HTTP/1.1 teardown](https://www.rfc-editor.org/rfc/rfc9112.html#section-9.6).

```rust
use live_handoff::{Connections, Upgrade};
use std::time::Duration;

fn coordinate(listener: std::net::TcpListener) -> Upgrade {
    Upgrade::new(Connections::drain(Duration::from_secs(30))).with_listener(listener)
}
```

Move a guard from `upgrade.track(flow)?` into each worker. Check `action()` **between requests** or use `wait_for_change(Action::Serve, budget)` in an idle worker. Finishing the last guard wakes the coordinator immediately. There is no fixed grace-period sleep. The example completes two requests within a three-second budget and verifies that the client can reconnect to B.

The drain interval starts after B signals readiness. The separate total prepare budget includes launch, quiescence, staging and the decision. Allow enough margin beyond the drain interval. Zero or overflowing durations are refused. The default timeout aborts. Signal workers to continue on A and use `resume()` for parked flows. A previously closed connection stays closed.

## 3. Recycle only the stragglers

Choose this policy for a finite request mix with occasional idle keep-alives or long streams. Clients must tolerate disconnects.

```rust
use live_handoff::{Connections, Timeout, Upgrade};
use std::time::Duration;

fn coordinate(listener: std::net::TcpListener) -> Upgrade {
    let policy = Connections::drain(Duration::from_secs(30))
        .on_timeout(Timeout::RecycleRemaining);
    Upgrade::new(policy).with_listener(listener)
}
```

A worker that can finish normally calls `finish()`. At the deadline the coordinator changes its instruction to `Action::Park`. Cancel or settle outstanding I/O safely and call `park()`. If it returns the guard, the coordinator is no longer requesting a pause. Continue serving on A. No thread is killed and no stream is closed by the timer. If a writer cannot return by the overall deadline, preparation fails. Only the unresolved, parked connections are closed by an actual commit.

## 4. Recycle the entire set

Use this for incompatible state or planned invalidation. With `Upgrade::new(Connections::recycle_all()).with_listener(listener)`, workers get `Action::Park` immediately after B is ready. No drain interval is added. Pause every writer and park every tracked flow. B must expect `Shape::Listener`. On commit the source shuts down every remaining connection, drops its copy of the listener and cannot resume. The host must route future admission to B.

The `recycle` example also holds one accepted socket in the dispatch queue. When A tries to register it after B takes ownership, `track` returns `WouldBlock` and closes that socket. It contributes one admission error and no extra recycling. The next new connection reaches B.

An unregistered socket, another process or a retained duplicate handle is outside this guarantee. A forced disconnect can interrupt an operation that already had an effect upstream. Log operation IDs and reconcile the result using the application's durable records. The library never retries a request. See [HTTP retry rules](https://www.rfc-editor.org/rfc/rfc9110.html#section-9.2.2).

## Combine a policy with a retained cache

Apply the same policy to `Upgrade` and use [`prepare_cached`](cache.md) for the service decision. The selected cache survives every successful mode. Finish or park the workers first and drop their typed views. The single remaining handle moves only after that safe point.

| Policy | Existing connections on B | Before commit |
| --- | --- | --- |
| Handoff | One original stream or proxy pair, saved byte progress and any supplied listener | Park both directions at a known boundary. |
| Drain | The original listener after all admitted work finishes | Proceed as soon as the last job ends. By default a timeout aborts and the remaining clients stay on A. |
| Drain then recycle | The listener. Unfinished clients reconnect. | Stop the remaining writers at the deadline. Close only those connections on commit. |
| Recycle all | The listener. Every tracked client reconnects. | Stop every writer. Close the parked streams only on commit. |

A cancelled attempt preserves the cache and every still-open flow. A completed request stays completed. The policy cannot turn a protocol session, worker heap or an ambiguous write into transferable state.

## Measure what matters

Use the [timing guide](latency.md) to compare your TCP policies. The [continuous TLS trials](tls-measurements.md#results) show how long clients waited while a worker changed under load.

`cargo run --release --example measure` runs a local echo exchange directly, then with worker tracking on A and B. Each window warms up, measures 4,096 acknowledged one-byte round trips and reports median and p99. The example prints time from closing the gate through sending commit and the separate total from launch through confirmation. The caller can pause acceptance earlier. Neither interval proves uninterrupted acceptance or a customer latency bound. Run your own workload under representative load and record timeouts and application effects separately.
