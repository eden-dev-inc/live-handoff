//! Move an enrolled TLS 1.3 connection between cooperating Linux workers.
//!
//! Start with [`server::Server`] on an accepted socket or [`client::Client`] on
//! an upstream socket. Give the supervisor a dormant duplicate before the
//! handshake. Use the types from [`rustls`] here for all configuration.
//! The supervisor must admit both builds and authorize each transfer. A raw
//! [`crate::Flow`] cannot preserve a terminating endpoint's TLS state.
//!
//! For live setup, run `profile.preflight(...)` on a clone of the enrollment
//! profile while the original endpoint continues handling requests. Hand
//! the result to `owner.prepare_with(...)` at a safe boundary. The receiver
//! runs `receive` in both the one-call and split paths.
//!
//! With the `telemetry` feature, attach a shared handle on each worker via
//! `profile.with_observer(std::sync::Arc::new(metrics.clone()))`. Both roles
//! report control steps through the same metrics and bounded logging queue.
//!
//! See the [worker guide](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls.md)
//! for scheduling, pre-commit rollback and a two-build example.

/// The embedded fork. Use these configuration types for both handoff roles.
#[path = "../rustls/src/lib.rs"]
pub mod rustls;

pub use rustls::client::handoff as client;
pub use rustls::handoff::{
    BufferSizes, Endpoint, Error, Grant, Observer, Phase, Prepared, Refused, Setup, Worker,
};
pub use rustls::server::handoff as server;

/// Build the single-suite provider required by both roles and their control channel.
///
/// Use with `ClientConfig::builder_with_provider` or `ServerConfig::builder_with_provider`
/// and an explicit TLS 1.3 protocol version. This leaves the process default alone.
///
/// ```
/// use live_handoff::tls::{provider, rustls};
///
/// let builder = rustls::ServerConfig::builder_with_provider(provider().into())
///     .with_protocol_versions(&[&rustls::version::TLS13])?;
/// # let _ = builder;
/// # Ok::<(), rustls::Error>(())
/// ```
pub fn provider() -> rustls::crypto::CryptoProvider {
    use rustls::crypto::aws_lc_rs::{cipher_suite, default_provider};
    rustls::crypto::CryptoProvider {
        cipher_suites: vec![cipher_suite::TLS13_AES_128_GCM_SHA256],
        ..default_provider()
    }
}
