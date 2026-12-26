//! Opt-in, local upgrades for an established TLS 1.3 server.
//!
//! A trusted supervisor admits both executables and keeps a duplicate of the
//! accepted TCP socket. It gives the duplicate to the successor without doing
//! I/O on it. Both workers receive the same fresh [Grant] independently.
//! They connect a dedicated Unix stream directly to one another and authenticate
//! with separate control certificates. See the repository's native handoff guide
//! for the ownership contract and exclusions.
//!
//! Ordinary connections cannot be enrolled after the handshake. There is no
//! caller-readable snapshot, persistent ticket or API to replay a transfer.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;

use pki_types::{CertificateDer, DnsName, ServerName};

use super::{NoServerSessionStorage, ServerConfig, ServerConnection, handy};
use crate::common_state::Protocol;
use crate::handoff::buffers::{self, BufferPolicy};
pub use crate::handoff::{BufferSizes, Error, Grant, Worker};
use crate::handoff::{Channel, Role, cookie, digest, established, supported};
use crate::handoff::{Endpoint, Measurements, Observer, Phase, Setup};
use crate::sync::Arc;
use crate::{ClientConfig, NoKeyLog, ProtocolVersion, StreamOwned};

mod state;
#[cfg(all(test, not(feature = "fips")))]
mod test;

// Constructed only after authenticating a continuation of a completed
// handshake. This is distinct from locally verifying a new Finished message.
pub(super) struct Authenticated(());

/// A failed preparation that retains the original server.
/// Call [resume](crate::handoff::Refused::resume) to keep serving.
pub type Refused = crate::handoff::Refused<Server>;

/// A staged server awaiting commit or rollback.
/// Choose [commit](crate::handoff::Prepared::commit) or
/// [rollback](crate::handoff::Prepared::rollback) exactly once.
pub type Prepared = crate::handoff::Prepared<Server>;

/// A control connection ready for [Server::prepare_with].
pub type Preflight = crate::handoff::Preflight<Grant>;

/// The service's explicit TLS and authorization profile.
#[derive(Clone)]
pub struct Profile {
    config: Arc<ServerConfig>,
    name: DnsName<'static>,
    policy: [u8; 32],
    buffers: BufferPolicy,
    measurements: Measurements,
}

impl Profile {
    /// Configure a single SNI, ALPN and AWS-LC TLS 1.3 AES-128-GCM suite.
    ///
    /// The server must require X.509 client authentication. The private copy
    /// disables tickets, resumption and key logging. The policy digest must
    /// cover the tenant, local identity and authorization rules for this service.
    pub fn new(
        mut config: ServerConfig,
        name: DnsName<'static>,
        policy: [u8; 32],
    ) -> Result<Self, Error> {
        restrict(&mut config)?;
        if policy == [0; 32]
            || !matches!(config.alpn_protocols.as_slice(), [alpn] if (1..=255).contains(&alpn.len()))
            || !matches!(config.provider.cipher_suites.as_slice(), [suite] if supported(*suite))
        {
            return Err(Error::Profile);
        }
        Ok(Self {
            config: Arc::new(config),
            name,
            policy,
            buffers: BufferPolicy::default(),
            measurements: Measurements {
                endpoint: Endpoint::Server,
                observer: None,
            },
        })
    }

    /// Attach a process-local observer before enrollment or reception.
    /// The default profile skips control timing. This never instruments
    /// individual TLS reads or writes.
    pub fn with_observer(mut self, observer: Arc<dyn Observer>) -> Self {
        self.measurements.observer = Some(observer);
        self
    }

    /// Authenticate the replacement while the enrolled server keeps serving.
    ///
    /// Run this blocking call on a clone of the enrollment profile while the
    /// replacement runs [Server::receive]. No application state is captured.
    /// The deadline covers setup, the wait for a boundary and the transfer.
    /// On failure keep serving. Use a fresh grant for any retry.
    pub fn preflight(
        &self,
        control: UnixStream,
        authentication: ServerConfig,
        grant: Grant,
    ) -> Result<Preflight, Error> {
        self.measurements
            .setup(Setup::Preflight, || {
                grant.remaining()?;
                if grant.policy != self.policy
                    || grant.socket_cookie == 0
                    || grant.client_sha256 == [0; 32]
                {
                    return Err(Error::Unauthorized);
                }
                let channel = Channel::source(control, authentication, &grant, Role::Server)?;
                Ok(Preflight { grant, channel })
            })
    }

    /// Opt into bounded TLS queues. Both workers must set identical limits.
    ///
    /// Each field must be at most [BufferSizes::MAX]. The all-zero default
    /// admits only idle connections. Give the caller's own buffers and any
    /// accepted application work a separate, coordinated owner.
    pub fn with_buffer_limits(mut self, limits: BufferSizes) -> Result<Self, Error> {
        self.buffers = BufferPolicy::new(limits, false)?;
        Ok(self)
    }

    /// Select bounded queues and allow one trailing TLS 1.3 KeyUpdate.
    ///
    /// Use this instead of [Self::with_buffer_limits] on both workers.
    /// Each must supply the same limits, including a nonzero output
    /// budget. A pending reply also counts against that budget. Drain
    /// mixed or overlapping control work before preparing.
    pub fn with_key_update_handoff(mut self, limits: BufferSizes) -> Result<Self, Error> {
        self.buffers = BufferPolicy::new(limits, true)?;
        Ok(self)
    }
}

pub(crate) fn restrict(config: &mut ServerConfig) -> Result<(), Error> {
    if !config.supports_version(ProtocolVersion::TLSv1_3, Protocol::Tcp)
        || !config.verifier.offer_client_auth()
        || !config.verifier.client_auth_mandatory()
        || config
            .verifier
            .requires_raw_public_keys()
        || config
            .cert_resolver
            .only_raw_public_keys()
        || config.max_early_data_size != 0
        || config.enable_secret_extraction
        || config.send_half_rtt_data
        || config.fips()
    {
        return Err(Error::Profile);
    }
    config.key_log = Arc::new(NoKeyLog);
    config.send_tls13_tickets = 0;
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.ticketer = Arc::new(handy::NeverProducesTickets {});
    Ok(())
}

/// A server bound to its TCP socket from the beginning of the handshake.
///
/// Only this owner can drive TLS. Keep all other copies of the file descriptor
/// idle. Park application work before [Self::prepare]. Flush writes unless
/// both profiles opt into bounded queues or KeyUpdate handoff.
pub struct Server {
    stream: StreamOwned<ServerConnection, TcpStream>,
    profile: Profile,
    cookie: u64,
}

impl Server {
    /// Start a fresh server handshake on an accepted TCP connection.
    pub fn new(profile: Profile, socket: TcpStream) -> Result<Self, Error> {
        let cookie = cookie(&socket)?;
        let conn = ServerConnection::new(profile.config.clone()).map_err(|_| Error::Profile)?;
        Ok(Self {
            stream: StreamOwned::new(conn, socket),
            profile,
            cookie,
        })
    }

    /// Inspect the negotiation without granting separate access to TLS I/O.
    pub fn connection(&self) -> &ServerConnection {
        &self.stream.conn
    }

    /// Kernel identity of this accepted socket.
    pub fn socket_cookie(&self) -> u64 {
        self.cookie
    }

    /// Inspect TLS queue lengths without advancing the stream.
    ///
    /// This count includes any pending control output. Preparation separately
    /// checks eligibility and rejects ambiguous control work.
    pub fn buffered(&self) -> BufferSizes {
        BufferSizes::measure(self.connection())
    }

    /// Queue a TLS 1.3 KeyUpdate request without driving socket I/O.
    ///
    /// Flush to send it. To park this request before flushing, select
    /// [Profile::with_key_update_handoff]. A second pending transition
    /// or a closing connection returns [Error::Busy].
    pub fn refresh_traffic_keys(&mut self) -> Result<(), Error> {
        buffers::request_update(&mut self.stream.conn)
    }

    /// Finish the pending handshake or process one round of I/O on this socket.
    pub fn complete_io(&mut self) -> io::Result<(usize, usize)> {
        let result = self
            .stream
            .conn
            .complete_io(&mut self.stream.sock)?;
        self.check_negotiation()?;
        Ok(result)
    }

    fn check_negotiation(&self) -> io::Result<()> {
        let conn = self.connection();
        if !established(conn)
            || conn.server_name() != Some(self.profile.name.as_ref())
            || conn.alpn_protocol() != Some(self.profile.config.alpn_protocols[0].as_slice())
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    fn start_io(&mut self) -> io::Result<()> {
        if self.connection().is_handshaking() {
            self.complete_io()?;
        }
        self.check_negotiation()
    }

    /// Queue an orderly end to this connection. Flush to send the alert.
    pub fn send_close_notify(&mut self) {
        self.stream.conn.send_close_notify();
    }

    /// Park the original server while its authorized replacement stages.
    ///
    /// On failure the caller retains the only usable connection. Once prepared,
    /// either roll back or commit and promptly exit the original process.
    pub fn prepare(
        self,
        control: UnixStream,
        authentication: ServerConfig,
        grant: Grant,
    ) -> Result<Prepared, Refused> {
        let measurements = self.profile.measurements.clone();
        let result = measurements.measure(Phase::Prepare, || {
            self.offer(control, authentication, &grant)
        });
        Prepared::new(self, result, measurements)
    }

    /// At an application boundary, park this server and offer its current state.
    ///
    /// Consume the result of [Profile::preflight] only once. The socket,
    /// policy, worker and deadline must still match. On [Refused], resume
    /// the original owner. Only a [Prepared] owner can commit or roll back.
    pub fn prepare_with(self, preflight: Preflight) -> Result<Prepared, Refused> {
        let measurements = self.profile.measurements.clone();
        let result = measurements.measure(Phase::Prepare, || {
            let Preflight { grant, mut channel } = preflight;
            channel.recheck(&grant)?;
            self.check_socket(&grant)?;
            channel.send(state::capture(&self, &grant)?)?;
            Ok(channel)
        });
        Prepared::new(self, result, measurements)
    }

    fn offer(
        &self,
        control: UnixStream,
        authentication: ServerConfig,
        grant: &Grant,
    ) -> Result<Channel<ServerConnection>, Error> {
        self.check_socket(grant)?;
        let state = state::capture(self, grant)?;
        let mut channel = Channel::source(control, authentication, grant, Role::Server)?;
        channel.send(state)?;
        Ok(channel)
    }

    /// Stage a replacement and wait for explicit commit and original process exit.
    ///
    /// The socket must duplicate the one held by the source. This method performs
    /// no I/O on it. Supply a fresh control client identity and the source's
    /// authenticated DNS name. The current client verifier and the authorization
    /// callback must both accept the original chain before readiness and again
    /// at activation. Flush retained output and the subsequent TLS 1.3
    /// KeyUpdate even when the application is idle.
    /// An error never authorizes retry after an ambiguous commit.
    pub fn receive(
        profile: Profile,
        socket: TcpStream,
        control: UnixStream,
        authentication: ClientConfig,
        source_name: ServerName<'static>,
        grant: Grant,
        authorize: impl Fn(&[CertificateDer<'static>]) -> bool,
    ) -> Result<Self, Error> {
        let measurements = profile.measurements.clone();
        let (mut server, mut channel, pending) = measurements.measure(Phase::Stage, || {
            let mut server = Self::new(profile, socket)?;
            server.check_socket(&grant)?;
            let mut channel = measurements.setup(Setup::Accept, || {
                Channel::successor(control, authentication, source_name, &grant, Role::Server)
            })?;
            let pending = channel.stage(server.profile.buffers, |key, frame| {
                state::restore(&mut server, &grant, key, frame)
            })?;
            server.authorize(&grant, &authorize)?;
            Ok((server, channel, pending))
        })?;
        channel.await_activation(&measurements, || {
            server.check_socket(&grant)?;
            server.authorize(&grant, &authorize)
        })?;
        measurements.measure(Phase::Activate, || {
            pending.activate(&mut server.stream.conn, &grant)
        })?;
        Ok(server)
    }

    fn check_socket(&self, grant: &Grant) -> Result<(), Error> {
        grant.remaining()?;
        if self.cookie != grant.socket_cookie
            || self.cookie != cookie(&self.stream.sock)?
            || self.profile.policy != grant.policy
        {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }

    fn authorize(
        &self,
        grant: &Grant,
        authorize: &impl Fn(&[CertificateDer<'static>]) -> bool,
    ) -> Result<(), Error> {
        let config = &self.profile.config;
        let chain = self
            .connection()
            .peer_certificates()
            .ok_or(Error::Unauthorized)?;
        let (leaf, intermediates) = chain
            .split_first()
            .ok_or(Error::Unauthorized)?;
        if digest(leaf.as_ref()) != grant.client_sha256 {
            return Err(Error::Unauthorized);
        }
        config
            .verifier
            .verify_client_cert(
                leaf,
                intermediates,
                config
                    .current_time()
                    .map_err(|_| Error::Unauthorized)?,
            )
            .map_err(|_| Error::Unauthorized)?;
        if !authorize(chain) {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }
}

impl Read for Server {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // A capacity probe must not wait for or consume the next TLS record.
        if buf.is_empty() {
            return Ok(0);
        }
        self.start_io()?;
        self.stream.read(buf)
    }
}

impl Write for Server {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.start_io()?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
