//! Shared synthetic identities and loopback TCP pair for both roles.

use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

use pki_types::{CertificateDer, PrivatePkcs8KeyDer};

use crate::tls::rustls::crypto::aws_lc_rs::{cipher_suite, default_provider};
use crate::tls::rustls::server::WebPkiClientVerifier;
use crate::tls::rustls::sync::Arc;
use crate::tls::rustls::{ClientConfig, RootCertStore, ServerConfig};

// Use the same short-lived identities as the packaged process tests.
// The application CA, client and server live in memory after setup.
pub(crate) struct Identities {
    ca: CertificateDer<'static>,
    pub(crate) server: CertificateDer<'static>,
    pub(crate) client: CertificateDer<'static>,
    server_key: PrivatePkcs8KeyDer<'static>,
    client_key: PrivatePkcs8KeyDer<'static>,
}

pub(crate) static IDENTITY: LazyLock<Identities> = LazyLock::new(|| {
    struct Directory(PathBuf);

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let mut nonce = [0u8; 16];
    aws_lc_rs::rand::fill(&mut nonce).expect("unique test directory");
    let path = std::env::temp_dir().join(format!("handoff-{:032x}", u128::from_le_bytes(nonce)));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .expect("private test directory");
    let dir = Directory(path);
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/verify-tls.py");
    let status = Command::new("python3")
        .current_dir(&dir.0)
        .args([
            "-IB",
            "-c",
            "import runpy,sys; runpy.run_path(sys.argv[1])['identities']()",
        ])
        .arg(script)
        .status()
        .expect("Python 3 and OpenSSL are required for TLS tests");
    assert!(status.success(), "generate test identities");
    let read = |file: &str| fs::read(dir.0.join(file)).expect("test fixture");
    Identities {
        ca: read("app.der").into(),
        server: read("server.der").into(),
        client: read("client.der").into(),
        server_key: read("server.key").into(),
        client_key: read("client.key").into(),
    }
});

pub(crate) fn configs(staple: Vec<u8>) -> (ClientConfig, ServerConfig) {
    let ids = &*IDENTITY;
    let mut provider = default_provider();
    provider.cipher_suites = vec![cipher_suite::TLS13_AES_128_GCM_SHA256];
    let provider = Arc::new(provider);
    let mut roots = RootCertStore::empty();
    roots.add(ids.ca.clone()).expect("root");
    let verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots.clone()), provider.clone())
            .build()
            .expect("verifier");
    let mut config = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_client_cert_verifier(verifier)
        .with_single_cert_with_ocsp(
            vec![ids.server.clone()],
            ids.server_key.clone_key().into(),
            staple,
        )
        .expect("server identity");
    let mut client = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots)
        .with_client_auth_cert(vec![ids.client.clone()], ids.client_key.clone_key().into())
        .expect("client identity");
    config.alpn_protocols = vec![b"demo".to_vec()];
    client.alpn_protocols = config.alpn_protocols.clone();
    (client, config)
}

pub(crate) fn sockets() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("listener");
    let socket = TcpStream::connect(listener.local_addr().expect("addr")).expect("connect");
    let (tcp, _) = listener.accept().expect("accept");
    let timeout = Some(Duration::from_secs(5));
    for fd in [&socket, &tcp] {
        fd.set_read_timeout(timeout).expect("timeout");
        fd.set_write_timeout(timeout).expect("timeout");
    }
    (socket, tcp)
}
