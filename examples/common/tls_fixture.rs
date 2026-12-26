//! Synthetic worker configuration shared by the two TLS demonstrations.
use live_handoff::tls::{
    self, Grant, Worker, client,
    rustls::{
        self, ClientConfig, RootCertStore, ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer},
        server::WebPkiClientVerifier,
    },
};
use std::fs;
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

pub(super) const TIMEOUT: Duration = Duration::from_secs(15);
const ALPN: &[u8] = b"echo/1";
pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn certificate(name: &str) -> io::Result<CertificateDer<'static>> {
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

pub(super) fn server_config(ca: &str, identity: &str) -> Result<ServerConfig> {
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

pub(super) fn client_config(ca: &str, identity: &str) -> Result<ClientConfig> {
    let mut config = ClientConfig::builder_with_provider(tls::provider().into())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots(ca)?)
        .with_client_auth_cert(vec![certificate(identity)?], key(identity)?)?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    Ok(config)
}

pub(super) fn read<const N: usize>(from: &mut impl Read) -> io::Result<[u8; N]> {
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

pub(super) fn approved(host: &mut UnixStream) -> io::Result<client::Grant> {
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
