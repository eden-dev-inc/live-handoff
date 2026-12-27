//! Single-use worker channel. Never put unwrapped application traffic state
//! into a TLS record buffer. Bind the wrapping key to this fresh handshake.

use alloc::{format, vec};
use core::ops::DerefMut;
use core::time::Duration;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::time::Instant;

use aws_lc_rs::aead::{AES_256_GCM, RandomizedNonceKey};
use aws_lc_rs::digest::{Context, SHA256};
use pki_types::ServerName;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::sockopt::{socket_cookie, socket_peercred};
use rustix::process::{PidfdFlags, geteuid, pidfd_open};
use zeroize::Zeroizing;

use super::activation::{Check, Decision, decide};
use super::{Error, Grant, Role, TransferBuffer, Worker, established, state};
use super::{Measurements, Phase};
use crate::tls::rustls::client::Resumption;
use crate::tls::rustls::common_state::Side;
use crate::tls::rustls::server::handoff::restrict;
use crate::tls::rustls::sync::Arc;
use crate::tls::rustls::{
    ClientConfig, ClientConnection, ConnectionCommon, NoKeyLog, ServerConfig, ServerConnection,
    SideData, StreamOwned,
};

impl Role {
    fn protocol(self) -> &'static [u8] {
        match self {
            Self::Server => b"rustls-server-13-aws-lc-aes128gcm-sha256-mtls-v1",
            Self::Client { .. } => b"rustls-client-13-aws-lc-aes128gcm-sha256-mtls-v1",
        }
    }
}

const EXPORTER: &[u8] = b"EXPORTER-rustls-native-handoff-wrapping-v1";
const READY: &[u8; 5] = b"ready";
const COMMIT: &[u8; 6] = b"commit";

pub(crate) fn digest(bytes: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    out.copy_from_slice(aws_lc_rs::digest::digest(&SHA256, bytes).as_ref());
    out
}

pub(crate) fn cookie(socket: &TcpStream) -> Result<u64, Error> {
    socket.peer_addr().map_err(|_| Error::Unauthorized)?;
    let id = socket_cookie(socket).map_err(|_| Error::Unauthorized)?;
    if id == 0 {
        return Err(Error::Unauthorized);
    }
    Ok(id)
}

impl Grant {
    pub(crate) fn remaining(&self) -> Result<Duration, Error> {
        remaining(self.deadline).map_err(Into::into)
    }

    fn binding(&self, role: Role) -> [u8; 32] {
        let mut hash = Context::new(&SHA256);
        hash.update(role.protocol());
        if let Role::Client { server_sha256 } = role {
            hash.update(&server_sha256);
        }
        hash.update(&self.operation);
        hash.update(&self.policy);
        hash.update(&self.socket_cookie.to_be_bytes());
        hash.update(&self.client_sha256);
        for worker in [self.source, self.successor] {
            hash.update(&worker.pid.to_be_bytes());
            hash.update(&worker.executable_sha256);
            hash.update(&worker.certificate_sha256);
        }
        let mut out = [0; 32];
        out.copy_from_slice(hash.finish().as_ref());
        out
    }

    fn identify(&self, stream: &UnixStream, local: Worker, peer: Worker) -> Result<OwnedFd, Error> {
        let cred = socket_peercred(stream).map_err(|_| Error::Unauthorized)?;
        if self.operation == [0; 32]
            || local.pid != std::process::id()
            || peer.pid == local.pid
            || peer.pid != cred.pid.as_raw_pid() as u32
            || geteuid() != cred.uid
            || local.certificate_sha256 == peer.certificate_sha256
            || local.executable_sha256 == peer.executable_sha256
        {
            return Err(Error::Unauthorized);
        }
        let watch = pidfd_open(cred.pid, PidfdFlags::empty()).map_err(|_| Error::Unauthorized)?;
        for worker in [local, peer] {
            let mut file =
                File::open(format!("/proc/{}/exe", worker.pid)).map_err(|_| Error::Unauthorized)?;
            let mut hash = Context::new(&SHA256);
            let mut buf = [0; 16384];
            loop {
                self.remaining()?;
                let len = file.read(&mut buf)?;
                if len == 0 {
                    break;
                }
                hash.update(&buf[..len]);
            }
            if hash.finish().as_ref() != worker.executable_sha256 {
                return Err(Error::Unauthorized);
            }
        }
        require_live(&watch)?;
        Ok(watch)
    }
}

fn require_live(watch: &OwnedFd) -> Result<(), Error> {
    let mut fds = [PollFd::new(watch, PollFlags::IN)];
    match poll(&mut fds, Some(&Timespec::default())) {
        Ok(0) => Ok(()),
        _ => Err(Error::Unauthorized),
    }
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| io::ErrorKind::TimedOut.into())
}

// Recompute the remaining budget before each syscall, including short reads.
struct Timed {
    stream: UnixStream,
    deadline: Instant,
}

impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream
            .set_read_timeout(Some(remaining(self.deadline)?))?;
        self.stream.read(buf)
    }
}

impl Write for Timed {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream
            .set_write_timeout(Some(remaining(self.deadline)?))?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Only a mutually authenticated worker channel can construct this capability.
pub(crate) struct TransportKey(RandomizedNonceKey);

impl TransportKey {
    #[cfg(all(rustls_test, not(rustls_feature = "fips")))]
    pub(crate) fn for_test() -> Self {
        let mut key = TransferBuffer([0u8; 32]);
        aws_lc_rs::rand::fill(&mut key.0).expect("random");
        Self(RandomizedNonceKey::new(&AES_256_GCM, &key.0).expect("test key"))
    }

    pub(crate) fn key(&self) -> &RandomizedNonceKey {
        &self.0
    }
}

pub(crate) struct Channel<C> {
    tls: StreamOwned<C, Timed>,
    peer: OwnedFd,
    key: Option<TransportKey>,
    side: Side,
}

impl<C, D> Channel<C>
where
    C: DerefMut<Target = ConnectionCommon<D>>,
    D: SideData,
{
    fn connect(
        mut conn: C,
        stream: UnixStream,
        grant: &Grant,
        role: Role,
        local: Worker,
        peer: Worker,
    ) -> Result<Self, Error> {
        let watch = grant.identify(&stream, local, peer)?;
        stream.set_nonblocking(false)?;
        let mut timed = Timed {
            stream,
            deadline: grant.deadline,
        };
        conn.complete_io(&mut timed)?;
        if !established(&conn)
            || conn.alpn_protocol() != Some(role.protocol())
            || conn
                .peer_certificates()
                .and_then(|chain| chain.first())
                .map(|leaf| digest(leaf.as_ref()))
                != Some(peer.certificate_sha256)
        {
            return Err(Error::Unauthorized);
        }
        let binding = grant.binding(role);
        let mut tls = StreamOwned::new(conn, timed);
        tls.write_all(&binding)?;
        tls.flush()?;
        let mut confirmation = [0; 32];
        tls.read_exact(&mut confirmation)?;
        if confirmation != binding {
            return Err(Error::Unauthorized);
        }
        grant.remaining()?;
        require_live(&watch)?;
        let mut material = TransferBuffer([0u8; 32]);
        tls.conn
            .export_keying_material(&mut material.0[..], EXPORTER, Some(&binding))
            .map_err(|_| Error::Channel)?;
        let key = RandomizedNonceKey::new(&AES_256_GCM, &material.0).map_err(|_| Error::Channel)?;
        Ok(Self {
            tls,
            peer: watch,
            key: Some(TransportKey(key)),
            side: match role {
                Role::Server => Side::Server,
                Role::Client { .. } => Side::Client,
            },
        })
    }
}

impl Channel<ServerConnection> {
    pub(crate) fn source(
        stream: UnixStream,
        mut config: ServerConfig,
        grant: &Grant,
        role: Role,
    ) -> Result<Self, Error> {
        restrict(&mut config)?;
        config.alpn_protocols = vec![role.protocol().to_vec()];
        let conn = ServerConnection::new(Arc::new(config)).map_err(|_| Error::Profile)?;
        Self::connect(conn, stream, grant, role, grant.source, grant.successor)
    }

    // Setup can finish well before the application chooses a boundary.
    // Check the original process binding and budget again before capture.
    pub(crate) fn recheck(&self, grant: &Grant) -> Result<(), Error> {
        grant.remaining()?;
        if grant.source.pid != std::process::id() {
            return Err(Error::Unauthorized);
        }
        require_live(&self.peer)
    }

    pub(crate) fn send(&mut self, state: state::Outgoing<'_>) -> Result<(), Error> {
        // Retire the one-use wrapping key before waiting for readiness.
        let frame = Zeroizing::new(state.seal(&self.key.take().ok_or(Error::Invalid)?)?);
        self.tls.write_all(&(frame.len() as u32).to_be_bytes())?;
        self.tls.write_all(&frame)?;
        self.tls.flush()?;
        let mut response = [0; READY.len()];
        self.tls.read_exact(&mut response)?;
        if &response != READY {
            return Err(Error::Invalid);
        }
        remaining(self.tls.sock.deadline)?;
        require_live(&self.peer)
    }

    pub(crate) fn commit(&mut self) -> Result<(), Error> {
        remaining(self.tls.sock.deadline)?;
        require_live(&self.peer)?;
        self.tls.write_all(COMMIT)?;
        self.tls.flush()?;
        Ok(())
    }
}

impl Channel<ClientConnection> {
    pub(crate) fn successor(
        stream: UnixStream,
        mut config: ClientConfig,
        name: ServerName<'static>,
        grant: &Grant,
        role: Role,
    ) -> Result<Self, Error> {
        if config.enable_early_data || config.enable_secret_extraction || config.fips() {
            return Err(Error::Profile);
        }
        config.key_log = Arc::new(NoKeyLog);
        config.resumption = Resumption::disabled();
        config.alpn_protocols = vec![role.protocol().to_vec()];
        let conn = ClientConnection::new(Arc::new(config), name).map_err(|_| Error::Profile)?;
        Self::connect(conn, stream, grant, role, grant.successor, grant.source)
    }

    pub(crate) fn stage<T>(
        &mut self,
        buffers: super::buffers::BufferPolicy,
        restore: impl FnOnce(&TransportKey, &[u8]) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut size = [0; 4];
        self.tls.read_exact(&mut size)?;
        let size = u32::from_be_bytes(size) as usize;
        if size > state::frame_limit(self.side, buffers) {
            return Err(Error::Invalid);
        }
        let mut frame = Zeroizing::new(vec![0; size]);
        self.tls.read_exact(&mut frame)?;
        restore(&self.key.take().ok_or(Error::Invalid)?, &frame)
    }

    /// Require an explicit commit, observed source exit and a fresh policy
    /// check in that order. Preserve the error from the first failed check.
    pub(crate) fn await_activation(
        &mut self,
        measurements: &Measurements,
        reauthorize: impl Fn() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut check = Check::Commit;
        loop {
            let result = match check {
                Check::Commit => measurements.measure(Phase::AwaitCommit, || {
                    require_live(&self.peer)?;
                    self.tls.write_all(READY)?;
                    self.tls.flush()?;
                    self.read_commit()
                }),
                Check::SourceExit => {
                    measurements.measure(Phase::WaitForExit, || self.wait_for_exit())
                }
                Check::Authorization => measurements.measure(Phase::Reauthorize, &reauthorize),
                _ => return Err(Error::Invalid),
            };
            check = match decide(check, result.is_ok()) {
                Decision::Refuse => return Err(result.err().unwrap_or(Error::Invalid)),
                Decision::WaitForExit => Check::SourceExit,
                Decision::Reauthorize => Check::Authorization,
                Decision::Install => return result,
                _ => return Err(Error::Invalid),
            };
        }
    }

    fn read_commit(&mut self) -> Result<(), Error> {
        let mut decision = [0; COMMIT.len()];
        self.tls.read_exact(&mut decision)?;
        if &decision != COMMIT {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    fn wait_for_exit(&self) -> Result<(), Error> {
        let mut fds = [PollFd::new(&self.peer, PollFlags::IN)];
        let timeout =
            Timespec::try_from(remaining(self.tls.sock.deadline)?).map_err(|_| Error::Channel)?;
        if poll(&mut fds, Some(&timeout)) != Ok(1) || !fds[0].revents().contains(PollFlags::IN) {
            return Err(Error::Channel);
        }
        Ok(())
    }
}
