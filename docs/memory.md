# What survives a process change

TCP-only upgrades leave ordinary caches cold. With the optional `shardmap` feature, one retained Format 5 cache can move with the service. Only the mapped data and its storage metadata survive. The process-local view and ownership graph have to be built again.

## Inventory before choosing a policy

| Resource on A | What B gets | Application work |
| --- | --- | --- |
| Original TCP socket and its kernel queues | The same connected socket under handoff. A proxy moves both legs together. | Stop every old reader and writer. Resume only after commit. |
| Bytes A read ahead or has yet to write | Only the exact bounded bytes supplied in `Progress`, the accepted offset and declared half-close state | Restore framing, finish the pending tail and consume the unread bytes before taking new input. |
| Listener moved with `with_listener` | The same listener and its pending accept queue | Start accepting once. Check that arrivals can tolerate the pause. |
| `Arc<T>`, `Weak<T>`, `Box<T>`, references, raw pointers and shared ownership counts | No inherited objects, aliases or reference counts | Encode logical values or stable identifiers and rebuild any object graph in B. |
| Stack locals, globals, `String`, `Vec`, ordinary `HashMap`, private heap caches | Only data explicitly reconstructed by the application | Decide what to persist, reload, recompute or discard. |
| Enrolled TLS connections | Only with the [TLS feature](tls.md) | The fork transfers supported TLS state through its authenticated protocol. A cache never holds this state. |
| Tasks, threads, locks, timers, channels, runtime registrations, other TLS state, pending work | No automatic recreation | Rebuild workers and timers. Drain connections with unsupported protocol state. Resolve unfinished effects independently. |
| Eligible ShardMap backing under `prepare_cached` | Live encoded keys and values, native table and slot state, original expiry deadlines and format-specific accounting | Qualify both builds and the mapping. Reopen compatible typed views. |

An `Arc` shares ownership of an allocation within a process. Another process cannot recover that allocation by learning its address or strong count. Even a new `Arc` containing the same bytes has a different lifetime. See [Rust shared ownership](https://doc.rust-lang.org/std/sync/struct.Arc.html).

## Example with the same value in two places

A stores `visits = 41` in a local `Arc<AtomicU64>` and encodes the number 41 under the key `visits` in a retained cache. The cache row expires at 12:05 UTC. The cutover finishes at 12:03 UTC.

* With TCP alone, B starts with its own initialized counter and no transferred cache row.
* With a compatible cached upgrade, B's local counter still starts at its initializer, for example 0. A read of the retained row yields 41 until 12:05 UTC, unless another write, deletion or eviction intervenes. The upgrade adds no extra lifetime.
* B can use 41 to construct a **new** counter. Any previous references to the old one ended with A. A concurrent update to a local counter never automatically updates its encoded copy.

Run [the counter example](cache.md) to check this boundary with separate processes, a 60-second TTL and an original connection.

## ShardMap limits to plan for

These constraints apply to [the reviewed upstream revision](https://github.com/d-tietjen/shard-kv/blob/ab90b6972be1411d12abae14579d4fb41be6e567/crates/shardmap/README.md#same-host-service-succession-opt-in). Check the actual release you use before relying on them.

1. **Choose retained storage before warming it.** On supported 64-bit Linux, create `succession::Cache` with the appropriate format. A normal heap-backed map cannot be converted in place. Encode logical data, never live pointers, borrowed values or a process-local serializer object.
2. **Size each shard.** Format 4 uses fixed key and value slots. Entry, key and value bounds reserve at most 1 GiB, with index and other overhead to account for separately. A full routed shard rejects inserts even if another has room. It has no automatic growth or eviction. Format 5 divides the logical encoded-byte budget and physical payload capacity across shards. Namespaces share pressure. Successful writes refresh recency, reads do not. Expiry reclamation and eviction of the oldest writes address logical pressure. Exhausted slots or fragmented payload space can still reject an insertion below budget.
3. **Qualify the exact pair.** Match the native format, layout, allocator, compiler and engine inputs, profile, namespaces and codecs. Both processes need the same free virtual address range. There is no relocation fallback. Same-build admission and a separately authorized cross-build pair are distinct. Qualify formats 4 and 5 separately. The documented cross-build path allows one A → B transition. Backing inherited across different engine builds cannot be prepared again. Plan a rebuild before another such upgrade.
4. **Return every borrower.** Close application admission, stop mutations and release borrowed views, worker handles and other references before preparation. Use the upstream custody and peer checks. Recreate typed views over the activated backing. A refused preparation needs the original owner's cache handle for recovery.
5. **Coordinate all participants.** If a connection requires matching cache state, use one application decision covering both. Two independent commits can leave split ownership. Use `Upgrade::prepare_cached` for retained Format 5. Release all worker views before the remaining cache handle is prepared. Format 4 is outside this adapter. Memory retention alone offers no durability across a machine failure.
