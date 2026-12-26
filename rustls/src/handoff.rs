//! Shared worker identities and ownership decisions for Linux TLS upgrades.
//!
//! Start with the [inbound server](crate::server::handoff) or
//! [outbound client](crate::client::handoff). Both use the same pre-commit
//! [refusal](Refused) and [prepared owner](Prepared) semantics. Before
//! preparing, finish or separately park application work. [BufferSizes]
//! covers only the queues that rustls owns.
//! The supervisor owns the socket duplicates, process lifetimes and policy.

use alloc::boxed::Box;
use core::fmt;
use core::time::Duration;
use std::io;
use std::time::Instant;

use crate::sync::Arc;

use zeroize::Zeroize;

use crate::common_state::HandshakeKind;
use crate::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256;
use crate::{CommonState, ProtocolVersion, ServerConnection, SupportedCipherSuite};

mod activation;
pub(crate) mod buffers;
mod channel;
pub use buffers::BufferSizes;
pub(crate) mod state;
#[cfg(all(test, not(feature = "fips")))]
pub(crate) mod test;

pub(crate) use channel::{Channel, TransportKey, cookie, digest};

// Fixed-size scratch for traffic state. Buffered application data uses Zeroizing.
// Wipe on every return path, including a failed provider operation.
pub(crate) struct TransferBuffer<const N: usize>(pub(crate) [u8; N]);

impl<const N: usize> Drop for TransferBuffer<N> {
    fn drop(&mut self) {
        self.0.zeroize();
        #[cfg(all(test, not(feature = "fips")))]
        {
            assert!(self.0.iter().all(|byte| *byte == 0));
            CLEARED.with(|count| count.set(count.get() + 1));
        }
    }
}

#[cfg(all(test, not(feature = "fips")))]
std::thread_local! {
    pub(crate) static CLEARED: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

/// The application role is independent of which worker initiates the
/// control connection. Both workers must agree before staging begins.
#[derive(Clone, Copy)]
pub(crate) enum Role {
    Server,
    Client { server_sha256: [u8; 32] },
}

/// Application side of a transfer, independent of the control channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Endpoint {
    /// Inbound connection.
    Server,
    /// Outbound connection.
    Client,
}

/// A measured worker action. A successful commit alone does not establish
/// that the successor can serve.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    /// Source offers an endpoint and waits for readiness.
    Prepare,
    /// Source drops the prepared channel and recovers its endpoint.
    Rollback,
    /// Source relinquishes the endpoint and attempts to signal commit.
    Commit,
    /// Successor stages the endpoint, including its initial authorization.
    Stage,
    /// Successor reports readiness and waits for a commit signal.
    AwaitCommit,
    /// Successor waits for the source process to exit.
    WaitForExit,
    /// Successor rechecks the grant, socket and authorization.
    Reauthorize,
    /// Successor installs the pending state.
    Activate,
}

/// Optional, process-local observations of control operations only.
///
/// Implementations must be nonblocking and must not panic. Do not call a
/// sink or perform I/O here. Observations cannot approve an operation.
pub trait Observer: Send + Sync {
    /// Record one completed attempt using only bounded, non-identifying fields.
    fn observe(&self, endpoint: Endpoint, stage: Phase, success: bool, elapsed: Duration);
}

#[derive(Clone)]
pub(crate) struct Measurements {
    pub(crate) endpoint: Endpoint,
    pub(crate) observer: Option<Arc<dyn Observer>>,
}

impl Measurements {
    pub(crate) fn measure<T>(
        &self,
        stage: Phase,
        action: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.time(stage, action, Result::is_ok)
    }

    fn time<T>(
        &self,
        phase: Phase,
        action: impl FnOnce() -> T,
        succeeded: impl FnOnce(&T) -> bool,
    ) -> T {
        let Some(observer) = &self.observer else {
            return action();
        };
        let start = Instant::now();
        let result = action();
        observer.observe(self.endpoint, phase, succeeded(&result), start.elapsed());
        result
    }
}

/// A supervisor-approved process with a dedicated mutual TLS identity.
#[derive(Clone, Copy)]
pub struct Worker {
    /// Linux process ID, in the same PID namespace as the other worker.
    pub pid: u32,
    /// SHA-256 of the approved executable file.
    pub executable_sha256: [u8; 32],
    /// SHA-256 of the DER leaf certificate for this worker's control channel.
    pub certificate_sha256: [u8; 32],
}

/// One approved transition, supplied by the trusted supervisor on both sides.
///
/// Never construct a grant from claims made by the other endpoint. The
/// supervisor must pin the process lifetimes and prevent exec, descriptor
/// forwarding and competing writers for the entire operation.
pub struct Grant {
    /// Unique, nonzero operation identifier. Never reuse it, even on retry.
    pub operation: [u8; 32],
    /// Digest of the service, tenant and compatible authorization policy.
    pub policy: [u8; 32],
    /// Linux socket cookie recorded by the supervisor at accept or connect time.
    pub socket_cookie: u64,
    /// SHA-256 of the original, authorized application client's DER leaf.
    pub client_sha256: [u8; 32],
    /// Currently serving worker.
    pub source: Worker,
    /// Authorized replacement.
    pub successor: Worker,
    /// Local monotonic deadline for the entire operation, including exit.
    pub deadline: Instant,
}

/// Non-sensitive reason for declining or terminating an upgrade.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    /// Unsupported profile, negotiation or provider.
    Profile,
    /// Queues, partial protocol work or connection state prevent a safe transfer.
    Busy,
    /// Worker, socket, grant or authorization mismatch.
    Unauthorized,
    /// The protected channel failed, timed out or closed before commit.
    Channel,
    /// Incompatible or damaged transfer.
    Invalid,
}

impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Channel
    }
}

pub(crate) fn supported(suite: SupportedCipherSuite) -> bool {
    matches!(
        (suite, TLS13_AES_128_GCM_SHA256),
        (SupportedCipherSuite::Tls13(actual), SupportedCipherSuite::Tls13(expected))
            if core::ptr::eq(actual, expected)
    )
}

pub(crate) fn established(conn: &CommonState) -> bool {
    conn.protocol_version() == Some(ProtocolVersion::TLSv1_3)
        && conn.handshake_kind() == Some(HandshakeKind::Full)
        && conn
            .negotiated_cipher_suite()
            .is_some_and(supported)
        && !conn.is_handshaking()
}

/// A pre-commit failure. The original connection is still owned here.
pub struct Refused<T> {
    /// Non-sensitive refusal category.
    pub reason: Error,
    original: Box<T>,
}

impl<T> fmt::Debug for Refused<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.reason.fmt(f)
    }
}

impl<T> Refused<T> {
    /// Resume the original connection without retrying any application I/O.
    pub fn resume(self) -> T {
        *self.original
    }
}

/// A parked owner with a staged, inactive successor.
#[must_use = "commit or roll back the prepared connection"]
pub struct Prepared<T> {
    owner: T,
    channel: Channel<ServerConnection>,
    measurements: Measurements,
}

impl<T> Prepared<T> {
    pub(crate) fn new(
        owner: T,
        result: Result<Channel<ServerConnection>, Error>,
        measurements: Measurements,
    ) -> Result<Self, Refused<T>> {
        match result {
            Ok(channel) => Ok(Self {
                owner,
                channel,
                measurements,
            }),
            Err(reason) => Err(Refused {
                reason,
                original: Box::new(owner),
            }),
        }
    }

    /// Close the control connection and return the original owner to service.
    pub fn rollback(self) -> T {
        self.measurements
            .time(Phase::Rollback, || drop(self.channel), |_| true);
        self.owner
    }

    /// Irrevocably give up the original connection, then signal commit.
    ///
    /// Exit the source process immediately after success. On error the commit
    /// may have reached the successor. Fail closed and never restart the source.
    pub fn commit(mut self) -> Result<(), Error> {
        self.measurements
            .measure(Phase::Commit, || {
                drop(self.owner);
                self.channel.commit()
            })
    }
}
