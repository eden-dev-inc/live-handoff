# Live Handoff and Shellflip

A client opens a TCP connection to build **A**. You deploy build **B**. An hour later, the client sends another request on the same connection. **Which build handles it? Can A exit?**

With [Shellflip’s example server](https://github.com/cloudflare/shellflip/blob/216b6eeff119b8891ddca812e61890cecda201c3/examples/restarter.rs#L1-L9), A still answers. With Live Handoff, A can ask B to handle the request while A keeps the socket, or A can transfer the socket so B answers directly.

## Follow one connection through an upgrade

Suppose a client sends one request at a time. A finishes request 41 just as B becomes ready. Here are three ways to handle request 42.

| Upgrade strategy | Who handles request 42? | When can A retire? |
| --- | --- | --- |
| Graceful restart in the Shellflip example | A continues reading and replying on the original socket. | After the client disconnects and all other tasks finish. |
| [Live Handoff canary](rollout.md) | If selected, B computes the result. A sends the reply and controls any writes to storage. | A stays while it owns the connection, even at 100% candidate traffic. |
| [Live Handoff TCP transfer](policies.md) | After commit, B reads and replies on the original socket. The client may see a pause. | Once A confirms the transfer and finishes its other work. |

For a TCP proxy, passing a **listener** to B lets it accept new connections. To pick up an existing conversation, B needs both the accepted client socket and the open upstream socket. The [proxy example](../examples/proxy.rs) moves the pair together after A has sent only part of a request upstream. B sends the remaining bytes and forwards the reply to the same client.

## When a graceful restart is enough

Choose Shellflip when existing clients can finish on A and you can wait for them to leave. In a Tokio service, a signal or a command over a Unix socket triggers the [restart task](https://github.com/cloudflare/shellflip/blob/216b6eeff119b8891ddca812e61890cecda201c3/src/lib.rs). Shellflip starts B, waits for readiness and can notify systemd of the new process ID. The application can use `ShutdownCoordinator` to signal tasks and wait for them to finish. If a client stays connected for days, A may run for days.

Shellflip’s [lifecycle hooks](https://github.com/cloudflare/shellflip/blob/216b6eeff119b8891ddca812e61890cecda201c3/src/lifecycle.rs) let A send application data through a pipe and handle a failed startup. The application supplies its own strategy for binding or inheriting the service listener. Moving established client sockets would also require application code.

## When the same client needs the new build

Use a [canary or blue-green rollout](deploy.md) to try B on selected connections. Live Handoff chooses a handler at each request boundary. Your application dispatches the work and allows one request at a time per connection. If request 42 is already running on B when you roll back, it finishes there. A can handle request 43 on the same socket.

Use [TCP handoff](policies.md) when A must exit while the client stays connected. You can skip the canary. Before commit, A can abort preparation and resume parked connections. **After commit, only B can use the transferred sockets.** If confirmation is missing, [check ownership](recovery.md) before taking further action. Returning to the previous build requires [another deployment](versions.md).

Live Handoff also supports [draining with a deadline](policies.md) when clients can reconnect. By default, a timeout cancels the upgrade. You can instead choose to disconnect the remaining clients at commit.

## What a live transfer requires

- **A safe stopping point.** Stop I/O and account for unread bytes, partial writes and half-closed streams. Both builds must agree on how to resume. Your application must restore any [protocol or session state](memory.md) B needs.
- **Compatible endpoints.** The supported TCP profile is IPv4 on the same Linux x86-64 host. One handoff moves one server connection or one proxy pair.
- **TLS state when terminating encryption.** A TCP socket alone cannot continue a TLS session. The optional [TLS worker protocol](tls.md) requires a compatible, mutually authenticated TLS 1.3 endpoint enrolled before the handshake. A proxy that only forwards encrypted bytes can use ordinary TCP handoff.
