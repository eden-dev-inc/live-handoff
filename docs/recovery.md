# Operation and recovery

For a [rolling pool](supervisor.md#recover-a-single-slot), first check `Supervisor::pending()` and keep the original ticket. A missing confirmation can mean that the new worker already serves existing clients. Keep that slot closed to new arrivals while you recover. The sequence below covers a single handoff.

## Contract

The host selects a compatible, trusted successor on the same Linux machine. Both applications cooperate. Use an absolute, verified executable path with fixed startup arguments, select the application's listener and state scope and validate its local peer policy before beginning. Give each attempt a fresh increasing nonzero 64-bit ID and a nonzero profile shared by the builds. A profile is a compatibility assertion by the host. It supplies no peer authentication, binary verification or authorization.

A starts B with a private, unnamed Unix sequenced-packet socket on stdin. Reserve stdin for this purpose in B. Keep stdin out of application logging and terminal input. Only pass descriptors the application exclusively owns. A process manager must allow the new child to survive A's exit. Avoid unit settings that terminate both generations together when A stops.

Live Handoff supports IPv4 TCP on Linux x86-64. The host supplies startup, service management, socket registration, protocol safe points and reconciliation. Test the actual pair of builds. Prepare a cold restart plan before use. Use the separate [TLS recovery rules](tls.md#commit-and-recovery) for an enrolled TLS endpoint. There is no arbitrary-process adoption, database session transfer, listener reselection, HTTP parsing, application transaction recovery or heap migration.

## TCP-only decision sequence

An optional [progressive rollout](rollout.md) runs before this sequence. Seal new work for final transfer, account for every exchange and check the final promotion gate immediately before committing. A completed wave alone never transfers ownership.

1. Stop accepting on A. Keep the listener in the coordinator if it should move. Do this before calling `prepare`. Register every service flow exactly once. Use `stage` for an already paused flow or `track` to dispatch a worker. Multiple untracked clones defeat exclusive ownership.
2. B must complete initialization before `Activation::receive`. A waits for a compatible profile. A then asks workers to finish or park. Keep an application-specific way to wake idle workers. The library cannot interrupt a blocked protocol read safely.
3. Call `finish()` for clean completion or `park()` after `Action::Park`. A worker that returns after cancellation gets its original guard back from `park()` and must continue on A. Coordinate all workers from the previous attempt before retrying. The coordinator uses a monotonic budget. Old I/O must be stopped before a transfer or forced closure. Sockets in the kernel carry their original state. Always re-register them with B's runtime.
4. B stages a validated listener or flow and confirms preparation. Neither the staged sockets nor buffered data are available to application code yet. Use `Prepared::status()` for final checks. Drop it or call `abort()` to cancel.
5. A commits with one complete local packet bound to the operation. That decision is irreversible. B can now obtain its sockets. A drops the old descriptors and has no path to restart on them. A forced recycle closes the old clients. A handoff never shuts down the shared stream.
6. Call `Committed::confirm` and publish the operation ID and outcome in ordinary service status. Verify the child is serving before retiring A. Supervise and reap B. Preserve any end-to-end deadlines separately.

The handoff control budget includes child launch and staging. A caller can delay a decision while holding `Prepared`. An expired attempt refuses commit. Allow a longer peer budget on B, including time for the application to reach its safe point. Process startup and application work are controlled by the host. A timeout cannot interrupt an arbitrary blocking application call.

## If a TCP-only attempt fails

| Observation | Who can serve | Next action |
| --- | --- | --- |
| Invalid checkpoint, failed launch, refusal, cancelled preparation or commit send error | A | Inspect the error. Recover parked guards with `upgrade.resume()` and resume normal admission. Use a fresh operation ID if retrying. |
| Default drain timeout | A, for clients still open | Let the outstanding requests continue. Previously finished clients reconnect. |
| Worker lost or unable to stop | A retains the decision | Check `active` and `unresolved`. Restore or reconcile the affected work. Never count a vanished worker as a clean drain. |
| `Owner::Unconfirmed` after commit | Only B can serve the transferred resources | Call `confirm` again on the same handle. If no reply is available, inspect B's own operation ID and service state through the trusted host. Keep old admission closed. |
| Command response lost after confirmation | B | `upgrade.status()` and repeated `committed.confirm(...)` report the same decision. No second transfer occurs. |
| `Owner::Successor`, then B exits | B owned the decision | Run the application's cold recovery procedure. Reconcile writes from durable evidence. Never resurrect A's old handles. |
| A exits during preparation or either process crashes around commit | Depends on whether B received the exact commit | Check B's reported operation and host custody. Quiesce ambiguous ownership. If it cannot be established, stop the generation safely and recover cold. |

The final activation packet remains readable on the one-shot channel if the first readback is lost. The report exists only in the live coordinator. There is no durable journal. Persist application decisions separately if the supervisor must recover after process loss. Clients may need to reconnect after a crash, even if the transport transfer completed.

## Recover TCP and a retained cache

With [the cache feature](cache.md), A reserves `<id>.decision` exclusively and syncs the directory before staging the participants. The temporary `<id>.sock` carries the cache offer. A writes one decision and syncs it. Before starting a commit write it closes off source recovery. B needs both a matching live commit notification and the exact COMMIT record for the staged operation, profile, recipient, store identity and generation. A file alone cannot revive a socket or mapping.

| Observation | Safe action |
| --- | --- |
| Refusal, explicit abort, abandoned preparation or expired budget before commit | Check for `Owner::Source` and a cache returned by `slot.into_cache()`. Only then reopen typed views and call `upgrade.resume()`. Treat any failure to restore as unresolved. |
| ABORT | Verify A still owns both resources. Reconcile any unfinished work. Retry with a fresh increasing ID. |
| Failed decision write, sync, abort restoration or commit notification | Inspect the owner. With `Owner::Unconfirmed`, keep A closed even when the commit call returned an error. A missing, partial or stale file grants no permission to serve. |
| COMMIT with activation interrupted | Continue the same live `Pending` on B. Only `activate()` releases both resources. Rebuild local views before serving. Do not issue another commit. |
| Lost ACTIVE reply | Recheck the same committed handle and B's operation and readiness. B may already be active. Never reopen A or repeat an acknowledged write. |
| B lost after COMMIT, or neither generation can prove custody | Fence both generations and recover cold from durable application state. The decision file contains no cache payload or client data. |

Keep decision files in trusted storage through reconciliation. Preserve the operation high-water mark across restarts. Never replace a record or reuse its ID. Remove an abandoned socket path only after confirming both processes have stopped using it. The example uses a new private directory for each synthetic run and deletes it at the end.

## Workload checklist

* One authoritative listener and connection inventory. No duplicated socket owners, outstanding asynchronous sends, unaccounted read buffers or hidden TLS state.
* Explicit policy, a bounded time budget, a user-visible reconnect strategy and a decision on how to handle ambiguous writes.
* Known half-close handling and exact byte progress. Never interpret a TCP acknowledgement as a durable application commit.
* A startup check for each build pair, a refused-upgrade rehearsal and a full exercise after the original process exits.
* Per-attempt reporting of owner, active, handed-off, drained, recycled and unresolved counts. Record pause separately from application latency. Keep payloads and identifiers that could expose customer data out of diagnostics.
