//! A worker for scripts/verify-tls.py. The supervisor supplies a dormant TCP
//! socket on stdin and a private, bidirectional control socket on stdout.
//! Only the original worker does application I/O before the transfer.
//! All identities in this example are ephemeral loopback test identities.

#![forbid(unsafe_code)]

use live_handoff::tls::{
    self, BufferSizes, Grant, Prepared, Refused, Worker,
    client::{self, Client},
    rustls::{
        self, ClientConfig, RootCertStore, ServerConfig,
        pki_types::{CertificateDer, DnsName, PrivateKeyDer, ServerName},
        server::WebPkiClientVerifier,
    },
    server::{self, Server},
};
use std::cell::Cell;
use std::fs;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(15);
const ALPN: &[u8] = b"echo/1";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn certificate(name: &str) -> io::Result<CertificateDer<'static>> {
    Ok(fs::read(format!("{name}.der"))?.into())
}

fn key(name: &str) -> Result<PrivateKeyDer<'static>> {
    Ok(PrivateKeyDer::try_from(fs::read(format!("{name}.key"))?)?)
}

fn roots(ca: &str) -> Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    roots.add(certificate(ca)?)?;
    Ok(roots)
}

fn server_config(ca: &str, identity: &str) -> Result<ServerConfig> {
    let provider = std::sync::Arc::new(tls::provider());
    let verifier =
        WebPkiClientVerifier::builder_with_provider(roots(ca)?.into(), provider.clone()).build()?;
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![certificate(identity)?], key(identity)?)?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    Ok(config)
}

fn client_config(ca: &str, identity: &str) -> Result<ClientConfig> {
    let mut config = ClientConfig::builder_with_provider(tls::provider().into())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots(ca)?)
        .with_client_auth_cert(vec![certificate(identity)?], key(identity)?)?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    Ok(config)
}

fn read<const N: usize>(from: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    from.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn worker(host: &mut UnixStream) -> io::Result<Worker> {
    Ok(Worker {
        pid: u32::from_be_bytes(read(host)?),
        executable_sha256: read(host)?,
        certificate_sha256: read(host)?,
    })
}

fn approved(host: &mut UnixStream) -> io::Result<client::Grant> {
    let connection = Grant {
        operation: read(host)?,
        policy: read(host)?,
        socket_cookie: u64::from_be_bytes(read(host)?),
        client_sha256: read(host)?,
        source: worker(host)?,
        successor: worker(host)?,
        deadline: Instant::now() + TIMEOUT,
    };
    Ok(client::Grant {
        connection,
        server_sha256: read(host)?,
    })
}

// The two builds add their version to each byte so the peer can verify
// exactly which worker processed a request and detect gaps or duplicates.
fn serve(stream: &mut (impl Read + Write), count: u8) -> Result<()> {
    let build: u8 = env!("CARGO_PKG_VERSION_MAJOR").parse()?;
    for _ in 0..count {
        let [request] = read(stream)?;
        stream.write_all(&[request + build])?;
        stream.flush()?;
    }
    Ok(())
}

// Read the peer's authenticated close after the final reply. This also lets
// it finish any outstanding KeyUpdate response before we drop the socket.
fn finish<T: Read + Write>(mut owner: T, close: fn(&mut T)) -> Result<()> {
    serve(&mut owner, 8)?;
    if owner.read(&mut [0])? != 0 {
        return Err("unexpected extra request".into());
    }
    close(&mut owner);
    owner.flush()?;
    Ok(())
}

fn source<T: Read + Write>(
    host: &mut UnixStream,
    case: &str,
    mut owner: T,
    close: fn(&mut T),
    buffered: fn(&T) -> BufferSizes,
    update: fn(&mut T) -> std::result::Result<(), tls::Error>,
    prepare: impl FnOnce(T, UnixStream, ServerConfig) -> std::result::Result<Prepared<T>, Refused<T>>,
) -> Result<()> {
    let listener = UnixListener::bind("transfer.sock")?;
    serve(&mut owner, 1)?;
    if case == "update" {
        update(&mut owner).map_err(reason)?;
        assert!(buffered(&owner).pending_tls > 0);
    }
    if matches!(case, "buffered" | "over-limit") {
        assert_eq!(buffered(&owner).unread_plaintext, 2);
    }
    host.write_all(b"P")?;
    let (direct, _) = listener.accept()?;
    let original = match prepare(owner, direct, server_config("control", "source")?) {
        Err(refusal) if case == "over-limit" && refusal.reason == tls::Error::Busy => {
            refusal.resume()
        }
        Err(refusal) if case == "refuse" => refusal.resume(),
        Err(refusal) => return Err(reason(refusal.reason).into()),
        Ok(ready) if case == "rollback" => ready.rollback(),
        Ok(ready) => {
            // No recovery to A is safe from this point, even on error.
            ready.commit().map_err(reason)?;
            host.write_all(b"C")?;
            // The test supervisor holds A alive briefly to check B cannot serve.
            assert_eq!(&read::<1>(host)?, b"X");
            return Ok(());
        }
    };
    host.write_all(b"R")?;
    finish(original, close)
}

fn successor<T: Read + Write>(
    host: &mut UnixStream,
    case: &str,
    result: std::result::Result<T, tls::Error>,
    close: fn(&mut T),
) -> Result<()> {
    let mut active = match result {
        Err(tls::Error::Unauthorized) if matches!(case, "refuse" | "revoked") => {
            return Ok(host.write_all(b"N")?);
        }
        Err(tls::Error::Channel) if matches!(case, "rollback" | "over-limit") => {
            return Ok(host.write_all(b"N")?);
        }
        Err(error) => return Err(reason(error).into()),
        Ok(owner) => owner,
    };
    active.flush()?;
    host.write_all(b"A")?;
    finish(active, close)
}

fn reason(error: tls::Error) -> io::Error {
    io::Error::other(format!("TLS handoff {error:?}"))
}

fn main() -> Result<()> {
    let [role, side, case]: [String; 3] =
        std::env::args()
            .skip(1)
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| "run this worker through the TLS supervisor")?;
    let socket = TcpStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut host = UnixStream::from(io::stdout().as_fd().try_clone_to_owned()?);
    host.set_read_timeout(Some(TIMEOUT))?;
    host.set_write_timeout(Some(TIMEOUT))?;
    let grant = approved(&mut host)?;
    let name = DnsName::try_from("localhost")?;
    let source_name = ServerName::try_from("localhost")?;
    let is_source = side == "source";
    let mut policy = grant.connection.policy;
    if !is_source && case == "refuse" {
        policy[0] ^= 1; // The replacement requires a different service policy.
    }
    let limits = BufferSizes {
        unread_plaintext: if case == "over-limit" { 1 } else { 2 },
        pending_tls: 256,
        partial_record: 0,
    };
    let peer = certificate(if role == "server" { "client" } else { "server" })?;
    // Simulate a policy change between staging and the final check.
    let checks = Cell::new(0);
    let authorize = |chain: &[CertificateDer<'static>]| {
        checks.set(checks.get() + 1);
        chain.first() == Some(&peer) && (case != "revoked" || checks.get() == 1)
    };
    let connect = || UnixStream::connect("transfer.sock");
    let credentials = || client_config("control", "successor");

    if role == "server" {
        let profile = server::Profile::new(server_config("app", "server")?, name, policy)
            .and_then(|p| match case.as_str() {
                "buffered" | "over-limit" => p.with_buffer_limits(limits),
                "update" => p.with_key_update_handoff(limits),
                _ => Ok(p),
            })
            .map_err(reason)?;
        if is_source {
            let old = Server::new(profile, socket).map_err(reason)?;
            source(
                &mut host,
                &case,
                old,
                Server::send_close_notify,
                Server::buffered,
                Server::refresh_traffic_keys,
                |s, direct, config| s.prepare(direct, config, grant.connection),
            )
        } else {
            let new = Server::receive(
                profile,
                socket,
                connect()?,
                credentials()?,
                source_name,
                grant.connection,
                authorize,
            );
            if case == "revoked" {
                assert_eq!(checks.get(), 2);
            }
            successor(&mut host, &case, new, Server::send_close_notify)
        }
    } else {
        let profile = client::Profile::new(client_config("app", "client")?, name, policy)
            .and_then(|p| match case.as_str() {
                "buffered" | "over-limit" => p.with_buffer_limits(limits),
                "update" => p.with_key_update_handoff(limits),
                _ => Ok(p),
            })
            .map_err(reason)?;
        if is_source {
            let old = Client::new(profile, socket).map_err(reason)?;
            source(
                &mut host,
                &case,
                old,
                Client::send_close_notify,
                Client::buffered,
                Client::refresh_traffic_keys,
                |s, direct, config| s.prepare(direct, config, grant),
            )
        } else {
            let new = Client::receive(
                profile,
                socket,
                connect()?,
                credentials()?,
                source_name,
                grant,
                authorize,
            );
            if case == "revoked" {
                assert_eq!(checks.get(), 2);
            }
            successor(&mut host, &case, new, Client::send_close_notify)
        }
    }
}
