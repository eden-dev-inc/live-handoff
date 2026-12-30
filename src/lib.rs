//! # Live Handoff
//!
//! A/B deploy a compatible handler on live TCP connections with [`rollout`].
//! To upgrade a cooperating Linux service in place, choose how to treat
//! existing connections, start a compatible build and commit once it is ready.
//!
//! A [`Connection`] guard owns an application flow. Ordinary reads and writes
//! go directly to the application's sockets. Workers observe [`Action`] between
//! requests and return paused flows with exact [`Progress`]. The coordinator
//! waits on a condition variable and sends descriptors only on a private channel
//! to its own child. Only the new process can use the transferred sockets after
//! commit. The service supplies its own protocol boundaries and peer admission.
//!
//! ```
//! use live_handoff::{Connections, Timeout, Upgrade};
//! use std::time::Duration;
//!
//! let policy = Connections::drain(Duration::from_secs(30))
//!     .on_timeout(Timeout::RecycleRemaining);
//! let upgrade = Upgrade::new(policy);
//! assert_eq!(upgrade.status().active, 0);
//! ```
//!
//! TCP is included by default. An ordinary [`Upgrade`] moves one IPv4 server
//! connection or proxy pair. With the opt-in `supervisor` feature, replace one
//! worker's set of server connections while other workers serve new clients.
//! A drain or recycle applies to the whole tracked
//! set. The optional `shardmap` feature coordinates TCP and a retained cache
//! with one recorded decision. On error resume only with [`Owner::Source`]
//! and all original resources. Reconcile missing replies with [`Committed::confirm`].
//! Never replay an ambiguous application operation.
//!
//! For an endpoint terminating TLS, enable `tls` and enroll a client or
//! server through `live_handoff::tls` before the handshake. Its authenticated
//! worker transfer has a separate ownership protocol and supervisor contract.
//! A supervisor can use [`groups::Schedule`] to let independent worker pairs
//! progress concurrently under a fixed limit, even when one request is slow.
//!
//! To move handlers before transferring ownership, opt into [`rollout`].
//! It selects a build at each request boundary while the original host keeps
//! the connections and stores. An ordinary [`Upgrade`] uses no rollout state.
//! With the opt-in `management` feature, use `management::Coordinator` to verify
//! a signed release, warm the candidate, manage waves and transfer TCP to
//! the same process. Your service supplies authenticated management calls.
//! Enable the optional `telemetry` feature and construct controllers through
//! `telemetry::Telemetry` to record metrics in an application-owned runtime.
//! The `logging` feature includes those metrics and exposes a bounded queue
//! for structured Eden Logger events. Attach it with `Telemetry::with_logging`
//! and call `LogDrain::flush` outside the transfer path.

#![forbid(unsafe_code)]

#[cfg(feature = "tls")]
extern crate alloc;

#[cfg(not(target_os = "linux"))]
compile_error!("live-handoff requires Linux");

#[cfg(feature = "shardmap")]
pub use upgrade::cache;
mod flow;
mod gate;
pub mod groups;
#[cfg(feature = "management")]
pub mod management;
mod observe;
pub mod rollout;
#[cfg(feature = "supervisor")]
pub mod supervisor;
#[cfg(feature = "telemetry")]
pub mod telemetry;
#[cfg(feature = "tls")]
pub mod tls;
mod upgrade;
mod wire;

pub use flow::{Endpoint, Flow, Halves, MAX_BUFFER, Progress};
pub use gate::{Action, Connection, Connections, Drain, Owner, Report, Timeout, Upgrade};
pub use upgrade::{Activation, Committed, Operation, Prepared, Shape};
