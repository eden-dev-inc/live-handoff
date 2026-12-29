# Live Handoff and Shellflip

**Cloudflare’s Shellflip coordinates graceful process restarts. Live Handoff can move established TCP connections to a replacement process and roll out new handlers on those connections.**

A client connects before an upgrade and sends its next request an hour later. **Which process answers?** In Shellflip’s example, the old process still serves that client. With Live Handoff, the replacement can answer on the same socket after the old process exits.

## Feature comparison

This table compares [Shellflip 2.1.3](https://github.com/cloudflare/shellflip/blob/216b6eeff119b8891ddca812e61890cecda201c3/Cargo.toml) with [Live Handoff in this checkout](../Cargo.toml). ✅ means the library provides support. ❌ means the application would need to supply it. Shellflip’s [lifecycle hooks](https://github.com/cloudflare/shellflip/blob/216b6eeff119b8891ddca812e61890cecda201c3/src/lifecycle.rs) give applications a place to add their own behavior.

| Capability | [Shellflip](https://github.com/cloudflare/shellflip) | [Live Handoff](../README.md) |
| --- | --- | --- |
| Graceful process restart | ✅ | ✅ |
| Replacement readiness checks | ✅ | ✅ |
| Graceful connection draining | ✅ Application tasks coordinate shutdown | ✅ [Drain with a deadline](policies.md) |
| Transfer an established TCP connection | ❌ | ✅ One server connection per handoff |
| Transfer both sides of a TCP proxy | ❌ | ✅ One pair of client and upstream sockets |
| Preserve partial reads and writes during transfer | ❌ | ✅ Bounded buffers and exact I/O progress |
| Transfer an active TLS session | ❌ | ✅ Optional [TLS 1.3 worker transfer](tls.md) |
| Canary deployments | ❌ | ✅ Select a percentage, specific connections or groups |
| Blue-green deployments | ❌ | ✅ Switch at the next request boundary |
| Change handlers on an existing connection | ❌ | ✅ [Per-request selection](rollout.md) |
| Roll back traffic before promotion | ❌ | ✅ Return future requests to the original handler |
| Retain a shared-memory cache | ❌ | ✅ Optional [ShardMap cache](cache.md) |
| Manage signed upgrades | ❌ | ✅ Optional [management API](management.md) |
| Built-in systemd integration | ✅ Readiness and main process ID notifications | Host-managed |
| Application state transfer | Application-defined data over a pipe | TCP progress, optional retained cache and application-defined recovery |
| Platform | Unix APIs and Tokio | Linux x86-64, IPv4 TCP on the same host |
| License | [BSD-3-Clause](https://github.com/cloudflare/shellflip/blob/216b6eeff119b8891ddca812e61890cecda201c3/LICENSE) | [Apache-2.0](../LICENSE) |

## 1. How Shellflip works

Call the running process **A** and its replacement **B**. A signal or a command over a Unix socket triggers Shellflip’s [restart task](https://github.com/cloudflare/shellflip/blob/216b6eeff119b8891ddca812e61890cecda201c3/src/lib.rs). A starts B and waits for B to signal readiness. The application can then use `ShutdownCoordinator` to ask A’s tasks to finish and wait for them to exit.

Suppose two clients are already connected and the service directs new connections to B once it is ready.

```text
Before the upgrade

Client 1 ──────► A (v1)
Client 2 ──────► A (v1)

After B is ready

Client 1 ──────► A (v1)    existing connection
Client 2 ──────► A (v1)    existing connection
Client 3 ──────► B (v2)    new connection
```

Shellflip’s [TCP example](https://github.com/cloudflare/shellflip/blob/216b6eeff119b8891ddca812e61890cecda201c3/examples/restarter.rs#L1-L9) keeps answering clients 1 and 2 on A until they disconnect. B listens on another socket. Your application decides how to bind or inherit the service listener and direct new connections to B. Even if B inherits the listener, sockets that A already accepted remain with A.

A can send serialized state to B through a pipe before B signals readiness. If B fails to signal readiness, the [failure hook](https://github.com/cloudflare/shellflip/blob/216b6eeff119b8891ddca812e61890cecda201c3/src/lib.rs#L30-L43) lets A undo preparation. Switching requests between two healthy builds would require application routing.

This works well when requests finish quickly and clients can reconnect. With the example’s shutdown policy, **one three-day connection can keep the old process running for three days.**

## 2. How Live Handoff works

With [TCP handoff](policies.md), A pauses a connection at a point where both builds know how to continue. It passes the socket descriptor and the application’s record of I/O progress to B over a private channel. B stages the socket and waits for A to commit before application code can use it.

```text
Before the upgrade

Client 1 ──────► A (v1)    serves the connection

During preparation

                 A (v1)    pauses reads and writes
                    │
                    │  TCP socket descriptor
                    │  unread bytes and pending writes
                    │  write progress and half-close state
                    ▼
                 B (v2)    stages the connection

After commit

Client 1 ──────► B (v2)    serves the same connection
                 A (v1)    confirms the transfer and can retire
```

The client may see a pause in replies. It keeps the original TCP connection and does not need to reconnect. Once A confirms that B is serving and finishes its other work, A can exit.

### What happens to a partially written request?

A TCP proxy needs to preserve both the client socket and the upstream socket. In the [proxy example](../examples/proxy.rs), A reads a four-byte request and writes part of it upstream. The client has already closed its write half and is waiting for a reply.

A transfers both sockets together with the exact number of bytes the upstream socket accepted. B sends only the remaining bytes, closes the upstream write half and forwards the reply to the client. Sending all four bytes again would duplicate the prefix. Discarding the buffer would truncate the request.

If the application cannot establish exactly how much it wrote, it should refuse the transfer. When clients can reconnect, Live Handoff also supports [draining with a deadline](policies.md). The default timeout cancels the upgrade. An alternative policy disconnects only the remaining clients at commit.

## 3. Progressive deployments on existing connections

Suppose a service has thousands of persistent connections. You want a small group of clients to try the new handler without asking anyone to reconnect. The [rollout controller](rollout.md) selects a handler at each request boundary while A keeps the sockets, sends replies and controls writes to storage.

| Deployment stage | Handler A | Handler B | Socket owner |
| --- | ---: | ---: | --- |
| Initial | 100% | 0% | A |
| Canary | 95% | 5% | A |
| Expansion | 75% | 25% | A |
| Full rollout | 0% | 100% | A |
| Rollback if needed before promotion | 100% | 0% | A |

The controller assigns each connection to one of 100 buckets. A 5% canary selects five buckets. Those connections may account for more or less than 5% of requests, especially if a few clients are busy. For a blue-green deployment, select B for every connection at its next request boundary.

**Rollback affects future requests.** Suppose A handles request 41, then routes request 42 to B. If an operator rolls back while B is working, B finishes request 42 and A handles request 43 on the same socket. The [two-client walkthrough](deploy.md) shows a slow request finishing on its original handler while another client tries B.

**Routing 100% of requests to B still leaves A in charge of the sockets.** To retire A, stop admitting work, let outstanding requests finish and complete a separate ownership transfer. You can also transfer a connection directly without running a canary.

## 4. Integration requirements and limits

When a connection stays with A, its buffers and session state stay there too. To move it safely, B needs to know which bytes to read, which bytes to send and which operations have already taken effect.

- **Protocol boundaries.** Stop all reads and writes on a flow before transferring it. Account for unread data, partial sends and half-closed streams. Each leg can retain up to 16 KiB of unread data and 16 KiB of pending output.
- **Compatible state.** Both builds must agree on framing and how to resume. The application rebuilds [process-local state](memory.md). Transferring a socket does not recreate a database session on another server, recover a transaction or copy arbitrary heap objects. The [cache example](cache.md) shows how a retained counter survives while an ordinary in-memory counter starts over.
- **Transfer size.** A raw TCP handoff moves one server connection or one proxy pair. A rollout can select many connections, with one request in flight per connection. [Worker groups](groups.md) can limit concurrent transfers.
- **TLS termination.** A byte proxy can forward encrypted traffic without decrypting it. To transfer a connection that terminates TLS, enroll a mutually authenticated TLS 1.3 endpoint before the handshake using the [integrated rustls implementation](tls.md). An existing session from another TLS stack must drain or reconnect.
- **Recovery.** Before a TCP-only commit, A can abort preparation and resume parked sockets. After commit, only B can serve them. If the acknowledgement is missing, [check ownership](recovery.md) and keep A off the sockets. Returning to the previous build requires [another deployment](versions.md).

## 5. Which approach fits your workload?

| Workload | Shellflip | Live Handoff |
| --- | --- | --- |
| Short-lived HTTP requests | Let A finish responses and exit as connections close. | Use a bounded drain when you need an explicit deadline. |
| Persistent Redis clients | Keep serving established clients on A or arrange a reconnect. | Move a proxy pair at a safe command boundary after accounting for pipelined replies. |
| PostgreSQL connection pools | Let the pool retire old connections so A can exit. | Keep both proxy sockets open only if the proxy can restore protocol state and account for outstanding work. |
| Long-running TCP streams | A may need to stay alive for the lifetime of the stream. | Transfer both legs of a relay with the exact buffered data and write progress. |
| Trying a new handler on live traffic | Supply your own routing and rollback logic. | Use a canary or blue-green rollout while A retains ownership. |

**Choose Shellflip** when existing clients can finish on the old process and waiting for them is acceptable. **Choose Live Handoff** when the old process must exit while clients stay connected, or when you want to try a new handler on existing connections before transferring ownership.
