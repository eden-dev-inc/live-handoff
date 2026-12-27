//! Shared worker identities and ownership decisions for Linux TLS upgrades.
//!
//! Start with the [inbound server](crate::tls::rustls::server::handoff) or
//! [outbound client](crate::tls::rustls::client::handoff). Both use the same pre-commit
//! [refusal](Refused) and [prepared owner](Prepared) semantics. Before
//! preparing, finish or separately park application work. [BufferSizes]
//! covers only the queues that rustls owns.
//! The supervisor owns the socket duplicates, process lifetimes and policy.

use alloc::boxed::Box;
use core::fmt;
use core::time::Duration;
use std::io;
use std::time::Instant;

use crate::tls::rustls::sync::Arc;

use zeroize::Zeroize;

use crate::tls::rustls::common_state::HandshakeKind;
use crate::tls::rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256;
use crate::tls::rustls::{CommonState, ProtocolVersion, ServerConnection, SupportedCipherSuite};

mod activation;
use activation::{Check, Decision, decide};
pub(crate) mod buffers;
mod channel;
pub use buffers::BufferSizes;
pub(crate) mod state;
#[cfg(all(rustls_test, not(rustls_feature = "fips")))]
pub(crate) mod test;

pub(crate) use channel::{Channel, TransportKey, cookie, digest};

// Fixed-size scratch for traffic state. Buffered application data uses Zeroizing.
// Wipe on every return path, including a failed provider operation.
pub(crate) struct TransferBuffer<const N: usize>(pub(crate) [u8; N]);

impl<const N: usize> Drop for TransferBuffer<N> {
    fn drop(&mut self) {
        self.0.zeroize();
        #[cfg(all(rustls_test, not(rustls_feature = "fips")))]
        {
            assert!(self.0.iter().all(|byte| *byte == 0));
            CLEARED.with(|count| count.set(count.get() + 1));
        }
    }
}

#[cfg(all(rustls_test, not(rustls_feature = "fips")))]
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

/// Work on the dedicated control connection, separate from application I/O.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Setup {
    /// Source authenticates the replacement without parking an endpoint.
    Preflight,
    /// Receiver authenticates the source. Included in [Phase::Stage].
    Accept,
}

/// A measured worker action. A successful commit alone does not establish
/// that the successor can serve.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    /// Source offers current state and waits for readiness. The original
    /// one-call API also establishes the control channel in this phase.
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

    /// Measure setup separately without changing the original phase sequence.
    fn observe_setup(&self, _: Endpoint, _: Setup, _: bool, _: Duration) {}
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
        self.time(action, |sink, result, elapsed| {
            sink.observe(self.endpoint, stage, result.is_ok(), elapsed)
        })
    }

    pub(crate) fn setup<T>(
        &self,
        stage: Setup,
        action: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.time(action, |sink, result, elapsed| {
            sink.observe_setup(self.endpoint, stage, result.is_ok(), elapsed)
        })
    }

    fn time<T>(
        &self,
        action: impl FnOnce() -> T,
        report: impl FnOnce(&dyn Observer, &T, Duration),
    ) -> T {
        let Some(observer) = &self.observer else {
            return action();
        };
        let start = Instant::now();
        let result = action();
        report(observer.as_ref(), &result, start.elapsed());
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

/// An authenticated, single-use worker channel bound to a supervisor grant.
///
/// This owns no application socket or snapshot. Drop it to cancel setup and
/// keep serving. A new attempt needs a new grant and channel.
#[must_use = "consume at a safe boundary or drop to cancel setup"]
pub struct Preflight<G> {
    pub(crate) grant: G,
    pub(crate) channel: Channel<ServerConnection>,
}

impl<G> Preflight<G> {
    /// Setup can return a single-use channel but never takes the application owner.
    pub(crate) fn begin(
        measurements: &Measurements,
        grant: G,
        setup: impl FnOnce(&G) -> Result<Channel<ServerConnection>, Error>,
    ) -> Result<Self, Error> {
        measurements.setup(Setup::Preflight, || {
            let result = setup(&grant);
            match (decide(Check::Preflight, result.is_ok()), result) {
                (Decision::Ready, Ok(channel)) => Ok(Self { grant, channel }),
                (Decision::KeepServing, Err(reason)) => Err(reason),
                _ => Err(Error::Invalid),
            }
        })
    }
}

/// A parked owner with a staged, inactive successor.
#[must_use = "commit or roll back the prepared connection"]
pub struct Prepared<T> {
    owner: T,
    channel: Channel<ServerConnection>,
    measurements: Measurements,
}

// No release outcome can carry the old endpoint, even on an I/O error.
enum Resolution<T> {
    Resumed(T),
    Released(Result<(), Error>),
}

impl<T> Prepared<T> {
    pub(crate) fn new(
        owner: T,
        result: Result<Channel<ServerConnection>, Error>,
        measurements: Measurements,
    ) -> Result<Self, Refused<T>> {
        match (decide(Check::Stage, result.is_ok()), result) {
            (Decision::Park, Ok(channel)) => Ok(Self {
                owner,
                channel,
                measurements,
            }),
            (decision, result) => Err(Refused {
                reason: match (decision, result) {
                    (Decision::Resume, Err(reason)) => reason,
                    _ => Error::Invalid,
                },
                original: Box::new(owner),
            }),
        }
    }

    fn resolve(mut self, commit: bool) -> Resolution<T> {
        match decide(Check::Resolve, commit) {
            Decision::Resume => {
                self.measurements.time(
                    || drop(self.channel),
                    |sink, _, elapsed| {
                        sink.observe(self.measurements.endpoint, Phase::Rollback, true, elapsed)
                    },
                );
                Resolution::Resumed(self.owner)
            }
            Decision::Relinquish => Resolution::Released(self.measurements.measure(
                Phase::Commit,
                || {
                    drop(self.owner);
                    let result = self.channel.commit();
                    match (decide(Check::Signal, result.is_ok()), result) {
                        (Decision::Complete, Ok(())) => Ok(()),
                        (Decision::Unconfirmed, Err(reason)) => Err(reason),
                        _ => Err(Error::Invalid),
                    }
                },
            )),
            _ => Resolution::Released(Err(Error::Invalid)),
        }
    }

    /// Close the control connection and return the original owner to service.
    pub fn rollback(self) -> T {
        match self.resolve(false) {
            Resolution::Resumed(owner) => owner,
            Resolution::Released(_) => unreachable!("rollback always resumes a prepared owner"),
        }
    }

    /// Irrevocably give up the original connection, then signal commit.
    ///
    /// Exit the source process immediately after success. On error the commit
    /// may have reached the successor. Fail closed and never restart the source.
    pub fn commit(self) -> Result<(), Error> {
        match self.resolve(true) {
            Resolution::Released(result) => result,
            Resolution::Resumed(_) => Err(Error::Invalid),
        }
    }
}

#[cfg(test)]
mod ownership_tests {
    use super::{
        Check, Decision, Endpoint, Error, Measurements, Preflight as SetupHandle, Prepared, decide,
    };
    use alloc::boxed::Box;

    // Tie the names used by both drivers to the ordinals in the Lean capture.
    #[test]
    fn worker_actions_match_the_captured_variant_order() {
        use Check::*;
        use Decision::*;
        let checks = [
            Commit,
            SourceExit,
            Authorization,
            Preflight,
            Stage,
            Resolve,
            Signal,
        ];
        let actions = [
            Refuse,
            WaitForExit,
            Reauthorize,
            Install,
            KeepServing,
            Ready,
            Park,
            Resume,
            Relinquish,
            Unconfirmed,
            Complete,
        ];
        assert_eq!(checks.map(|check| check as usize), [0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(
            actions.map(|action| action as usize),
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
        );
        let cases = [
            (Commit, Refuse, WaitForExit),
            (SourceExit, Refuse, Reauthorize),
            (Authorization, Refuse, Install),
            (Preflight, KeepServing, Ready),
            (Stage, Resume, Park),
            (Resolve, Resume, Relinquish),
            (Signal, Unconfirmed, Complete),
        ];
        for (check, failed, passed) in cases {
            assert_eq!(decide(check, false) as usize, failed as usize);
            assert_eq!(decide(check, true) as usize, passed as usize);
        }
    }

    #[test]
    fn refusal_preserves_reason_and_returns_the_same_owner() {
        for endpoint in [Endpoint::Client, Endpoint::Server] {
            let observations = Measurements {
                endpoint,
                observer: None,
            };
            let owner = Box::new(123);
            let original = core::ptr::from_ref(&*owner);
            let setup = SetupHandle::begin(&observations, (), |_| Err(Error::Unauthorized));
            assert!(matches!(setup, Err(Error::Unauthorized)));
            let Err(refusal) = Prepared::new(owner, Err(Error::Busy), observations) else {
                panic!("a failed offer cannot produce a prepared handle");
            };
            assert_eq!(refusal.reason, Error::Busy);
            let resumed = refusal.resume();
            assert_eq!(core::ptr::from_ref(&*resumed), original);
        }
    }
}
