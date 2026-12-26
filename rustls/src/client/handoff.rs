//! Supervised upgrades for a single established TLS 1.3 client on Linux.
//!
//! Start the connection with [Client::new]. Keep its supervisor-owned socket
//! duplicate dormant. Once application work is parked the workers can call
//! [Client::prepare] and [Client::receive]. The control stream must be
//! a fresh, dedicated Unix connection with separate mutual TLS identities.
//! See the native handoff guide for the full supervisor contract.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;

use pki_types::{CertificateDer, DnsName, ServerName};

use super::{ClientConfig, ClientConnection, ClientConnectionData, EchStatus, Resumption, tls13};
use crate::common_state::{Protocol, Side};
use crate::conn::ConnectionCore;
use crate::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256;
use crate::handoff::buffers::{self, BufferPolicy, Pending};
use crate::handoff::state::{Context, MAX_STAPLE, Outgoing};
pub use crate::handoff::{BufferSizes, Error, Grant as ConnectionGrant, Worker};
use crate::handoff::{Channel, Role, TransportKey, cookie, digest, established, supported};
use crate::handoff::{Endpoint, Measurements, Observer, Phase, Setup};
use crate::msgs::codec::{Codec, Reader};
use crate::sync::Arc;
use crate::verify::ServerCertVerified;
use crate::{
    CommonState, NoKeyLog, ProtocolVersion, ServerConfig, ServerConnection, SignatureScheme,
    StreamOwned,
};

#[cfg(all(test, not(feature = "fips")))]
mod test;

/// A failed preparation that retains the original upstream connection.
/// Call [resume](crate::handoff::Refused::resume) to keep serving.
pub type Refused = crate::handoff::Refused<Client>;

/// An upstream connection parked until the supervisor commits or rolls back.
/// Choose [commit](crate::handoff::Prepared::commit) or
/// [rollback](crate::handoff::Prepared::rollback) exactly once.
pub type Prepared = crate::handoff::Prepared<Client>;

/// A control connection ready for [Client::prepare_with].
pub type Preflight = crate::handoff::Preflight<Grant>;

/// The supervisor independently supplies both pins and the operation to each worker.
/// Never take these values from the other worker.
pub struct Grant {
    /// The connected socket and workers. The client pin identifies the local
    /// certificate actually used in the original mutual TLS handshake.
    pub connection: ConnectionGrant,
    /// SHA-256 of the original upstream server's DER leaf.
    pub server_sha256: [u8; 32],
}

impl Grant {
    fn role(&self) -> Role {
        Role::Client {
            server_sha256: self.server_sha256,
        }
    }

    fn check(&self, socket: &TcpStream, policy: [u8; 32]) -> Result<(), Error> {
        self.connection.remaining()?;
        if self.connection.policy != policy
            || self.connection.socket_cookie != cookie(socket)?
            || self.connection.client_sha256 == [0; 32]
            || self.server_sha256 == [0; 32]
        {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }
}

/// The upstream service's current trust, name and authorization policy.
#[derive(Clone)]
pub struct Profile {
    config: Arc<ClientConfig>,
    name: DnsName<'static>,
    policy: [u8; 32],
    buffers: BufferPolicy,
    measurements: Measurements,
}

impl Profile {
    /// Select one DNS name, one ALPN, X.509 client authentication and the
    /// built-in AWS-LC TLS 1.3 AES-128-GCM suite. Use a fixed client identity.
    /// The policy digest must bind the service, tenant and trust configuration.
    /// The private configuration disables resumption and key logging.
    pub fn new(
        mut config: ClientConfig,
        name: DnsName<'static>,
        policy: [u8; 32],
    ) -> Result<Self, Error> {
        if policy == [0; 32]
            || !config.supports_version(ProtocolVersion::TLSv1_3, Protocol::Tcp)
            || !matches!(config.provider.cipher_suites.as_slice(), [suite] if supported(*suite))
            || !matches!(config.alpn_protocols.as_slice(), [alpn] if (1..=255).contains(&alpn.len()))
            || !config.check_selected_alpn
            || !config.enable_sni
            || config.ech_mode.is_some()
            || config.enable_early_data
            || config.enable_secret_extraction
            || config.fips()
            || config
                .verifier
                .requires_raw_public_keys()
            || config
                .client_auth_cert_resolver
                .only_raw_public_keys()
            || !config
                .client_auth_cert_resolver
                .has_certs()
        {
            return Err(Error::Profile);
        }
        config.key_log = Arc::new(NoKeyLog);
        config.resumption = Resumption::disabled();
        config.send_ticket_request = None;
        Ok(Self {
            config: Arc::new(config),
            name,
            policy,
            buffers: BufferPolicy::default(),
            measurements: Measurements {
                endpoint: Endpoint::Client,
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

    /// Authenticate the replacement while the enrolled client keeps serving.
    ///
    /// Run this blocking call on a clone of the enrollment profile while the
    /// replacement runs [Client::receive]. No application state is captured.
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
                grant.connection.remaining()?;
                if grant.connection.policy != self.policy
                    || grant.connection.socket_cookie == 0
                    || grant.connection.client_sha256 == [0; 32]
                    || grant.server_sha256 == [0; 32]
                {
                    return Err(Error::Unauthorized);
                }
                let channel =
                    Channel::source(control, authentication, &grant.connection, grant.role())?;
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

    fn server_name(&self) -> ServerName<'static> {
        ServerName::DnsName(self.name.clone())
    }

    fn context(&self, grant: &Grant) -> Context<'_> {
        Context {
            name: &self.name,
            alpn: &self.config.alpn_protocols[0],
            max_fragment_size: self.config.max_fragment_size,
            provider: &self.config.provider,
            peer_sha256: grant.server_sha256,
            buffers: self.buffers,
        }
    }

    fn authorize(
        &self,
        common: &CommonState,
        auth: &Authentication,
        grant: &Grant,
        authorize: &impl Fn(&[CertificateDer<'static>]) -> bool,
    ) -> Result<Authenticated, Error> {
        let (scheme, local_pin) = auth.client.ok_or(Error::Unauthorized)?;
        let identity = self
            .config
            .client_auth_cert_resolver
            .resolve(&[], &[scheme])
            .ok_or(Error::Unauthorized)?;
        let local = identity
            .end_entity_cert()
            .map_err(|_| Error::Unauthorized)?;
        if local_pin != grant.connection.client_sha256
            || digest(local.as_ref()) != local_pin
            || identity.keys_match().is_err()
            || identity
                .key
                .choose_scheme(&[scheme])
                .is_none()
        {
            return Err(Error::Unauthorized);
        }
        let chain = common
            .peer_certificates()
            .ok_or(Error::Unauthorized)?;
        let (leaf, intermediates) = chain
            .split_first()
            .ok_or(Error::Unauthorized)?;
        let verifier = &self.config.verifier;
        let server_scheme = auth
            .server_scheme
            .ok_or(Error::Unauthorized)?;
        if digest(leaf.as_ref()) != grant.server_sha256
            || !verifier
                .supported_verify_schemes()
                .contains(&server_scheme)
        {
            return Err(Error::Unauthorized);
        }
        let verified = verifier
            .verify_server_cert(
                leaf,
                intermediates,
                &self.server_name(),
                &auth.ocsp,
                self.config
                    .current_time()
                    .map_err(|_| Error::Unauthorized)?,
            )
            .map_err(|_| Error::Unauthorized)?;
        if !authorize(chain) {
            return Err(Error::Unauthorized);
        }
        Ok(Authenticated {
            _verified: verified,
        })
    }
}

// The authenticated predecessor verified CertificateVerify and Finished.
// A continuation carries fresh certificate verification without inventing
// a new handshake proof.
pub(super) struct Authenticated {
    _verified: ServerCertVerified,
}

// Only enrolled clients retain these inputs. Neither a private key nor a
// resumption ticket is part of the client-specific format.
#[derive(Default)]
pub(super) struct Authentication {
    pub(super) server_scheme: Option<SignatureScheme>,
    pub(super) client: Option<(SignatureScheme, [u8; 32])>,
    pub(super) ocsp: Vec<u8>,
}

impl fmt::Debug for Authentication {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Authentication")
    }
}

impl Authentication {
    fn read(input: &mut Reader<'_>) -> Result<(Self, u32), Error> {
        let server_scheme = SignatureScheme::read(input).map_err(|_| Error::Invalid)?;
        let client_scheme = SignatureScheme::read(input).map_err(|_| Error::Invalid)?;
        let client_pin = input
            .take(32)
            .ok_or(Error::Invalid)?
            .try_into()
            .map_err(|_| Error::Invalid)?;
        let tickets = u32::read(input).map_err(|_| Error::Invalid)?;
        let len = u16::read(input).map_err(|_| Error::Invalid)? as usize;
        if len > MAX_STAPLE {
            return Err(Error::Invalid);
        }
        let ocsp = input
            .take(len)
            .ok_or(Error::Invalid)?
            .to_vec();
        Ok((
            Self {
                server_scheme: Some(server_scheme),
                client: Some((client_scheme, client_pin)),
                ocsp,
            },
            tickets,
        ))
    }
}

/// An upstream client bound to a single connected socket from its handshake.
pub struct Client {
    stream: StreamOwned<ClientConnection, TcpStream>,
    profile: Profile,
    cookie: u64,
}

impl Client {
    /// Start a fresh outbound handshake. Establishing mutual TLS is mandatory.
    pub fn new(profile: Profile, socket: TcpStream) -> Result<Self, Error> {
        let cookie = cookie(&socket)?;
        let mut conn = ClientConnection::new(profile.config.clone(), profile.server_name())
            .map_err(|_| Error::Profile)?;
        conn.core.data.handoff = Some(Box::default());
        Ok(Self {
            stream: StreamOwned::new(conn, socket),
            profile,
            cookie,
        })
    }

    /// Inspect the original negotiation without driving separate I/O.
    pub fn connection(&self) -> &ClientConnection {
        &self.stream.conn
    }

    /// Kernel identity recorded when this client acquired the socket.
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

    /// Finish the handshake or perform a round of TLS I/O.
    pub fn complete_io(&mut self) -> io::Result<(usize, usize)> {
        let result = self
            .stream
            .conn
            .complete_io(&mut self.stream.sock)?;
        self.checked_auth()
            .map_err(|_| io::ErrorKind::PermissionDenied)?;
        Ok(result)
    }

    fn checked_auth(&self) -> Result<&Authentication, Error> {
        let conn = self.connection();
        if conn.is_handshaking() {
            return Err(Error::Busy);
        }
        let auth = conn
            .core
            .data
            .handoff
            .as_deref()
            .ok_or(Error::Profile)?;
        if !established(conn)
            || conn.ech_status() != EchStatus::NotOffered
            || conn.is_early_data_accepted()
            || conn.alpn_protocol() != Some(self.profile.config.alpn_protocols[0].as_slice())
            || auth.client.is_none()
            || auth.server_scheme.is_none()
        {
            return Err(Error::Profile);
        }
        Ok(auth)
    }

    fn start_io(&mut self) -> io::Result<()> {
        if self.connection().is_handshaking() {
            self.complete_io()?;
        }
        self.checked_auth()
            .map_err(|_| io::ErrorKind::PermissionDenied)?;
        Ok(())
    }

    /// Queue the close alert. Flush to send it.
    pub fn send_close_notify(&mut self) {
        self.stream.conn.send_close_notify();
    }

    /// Park the original client after stopping application work and I/O.
    /// Flush first unless both profiles opt into bounded queues or KeyUpdate handoff.
    /// On [Refused], call `resume()` to recover the original client.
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

    /// At an application boundary, park this client and offer its current state.
    ///
    /// Consume the result of [Profile::preflight] only once. The socket,
    /// policy, worker and deadline must still match. On [Refused], resume
    /// the original owner. Only a [Prepared] owner can commit or roll back.
    pub fn prepare_with(self, preflight: Preflight) -> Result<Prepared, Refused> {
        let measurements = self.profile.measurements.clone();
        let result = measurements.measure(Phase::Prepare, || {
            let Preflight { grant, mut channel } = preflight;
            channel.recheck(&grant.connection)?;
            grant.check(&self.stream.sock, self.profile.policy)?;
            channel.send(self.capture(&grant)?)?;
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
        grant.check(&self.stream.sock, self.profile.policy)?;
        let state = self.capture(grant)?;
        let mut channel =
            Channel::source(control, authentication, &grant.connection, grant.role())?;
        channel.send(state)?;
        Ok(channel)
    }

    fn capture(&self, grant: &Grant) -> Result<Outgoing<'_>, Error> {
        let auth = self.checked_auth()?;
        let server_scheme = auth
            .server_scheme
            .ok_or(Error::Profile)?;
        let (client_scheme, pin) = auth.client.ok_or(Error::Profile)?;
        if pin != grant.connection.client_sha256 {
            return Err(Error::Unauthorized);
        }
        if auth.ocsp.len() > MAX_STAPLE {
            return Err(Error::Profile);
        }
        let conn = self.connection();
        self.profile
            .context(grant)
            .capture(conn, |metadata| {
                server_scheme.encode(metadata);
                client_scheme.encode(metadata);
                metadata.extend_from_slice(&pin);
                conn.tls13_tickets_received()
                    .encode(metadata);
                (auth.ocsp.len() as u16).encode(metadata);
                metadata.extend_from_slice(&auth.ocsp);
            })
    }

    /// Stage on the same socket without sending a ClientHello or doing any
    /// application I/O. Supply a new control identity and the source worker's
    /// DNS name. The original upstream name comes from the application profile.
    ///
    /// The verifier and authorization callback must accept the original server
    /// before readiness and again after commit and confirmed source exit.
    /// On success, flush any retained output and the following TLS 1.3
    /// KeyUpdate, even when idle.
    /// On an ambiguous commit, close the connection and reconcile externally.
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
        let (mut client, mut channel, pending) = measurements.measure(Phase::Stage, || {
            grant.check(&socket, profile.policy)?;
            let mut channel = measurements.setup(Setup::Accept, || {
                Channel::successor(
                    control,
                    authentication,
                    source_name,
                    &grant.connection,
                    grant.role(),
                )
            })?;
            let (conn, pending) = channel.stage(profile.buffers, |key, frame| {
                Self::restore(&profile, &grant, key, frame, &authorize)
            })?;
            let client = Self {
                stream: StreamOwned::new(conn, socket),
                profile,
                cookie: grant.connection.socket_cookie,
            };
            client.checked_auth()?;
            Ok((client, channel, pending))
        })?;
        channel.await_activation(&measurements, || {
            grant.check(&client.stream.sock, client.profile.policy)?;
            client.profile.authorize(
                client.connection(),
                client.checked_auth()?,
                &grant,
                &authorize,
            )?;
            Ok(())
        })?;
        measurements.measure(Phase::Activate, || {
            pending.activate(&mut client.stream.conn, &grant.connection)
        })?;
        Ok(client)
    }

    fn restore(
        profile: &Profile,
        grant: &Grant,
        key: &TransportKey,
        frame: &[u8],
        authorize: &impl Fn(&[CertificateDer<'static>]) -> bool,
    ) -> Result<(ClientConnection, Pending), Error> {
        let mut common = CommonState::new(Side::Client);
        common
            .set_max_fragment_size(profile.config.max_fragment_size)
            .map_err(|_| Error::Profile)?;
        let (traffic, (auth, tickets), pending) =
            profile
                .context(grant)
                .restore(&mut common, key, frame, Authentication::read)?;
        let verified = profile.authorize(&common, &auth, grant, authorize)?;
        let mut data = ClientConnectionData::new();
        data.handoff = Some(Box::new(auth));
        common.tls13_tickets_received = tickets;
        let state = tls13::resume(
            profile.config.clone(),
            profile.server_name(),
            TLS13_AES_128_GCM_SHA256
                .tls13()
                .ok_or(Error::Profile)?,
            traffic,
            verified,
        );
        let conn = ClientConnection::from_handoff(ConnectionCore::new(state, data, common));
        Ok((conn, pending))
    }
}

impl Read for Client {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.start_io()?;
        self.stream.read(buf)
    }
}

impl Write for Client {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.start_io()?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
