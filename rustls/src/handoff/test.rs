//! Shared synthetic identities and loopback TCP pair for both roles.

use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;
use std::net::{TcpListener, TcpStream};

use rustls_test::KeyType;

use crate::tls::rustls::crypto::aws_lc_rs::{cipher_suite, default_provider};
use crate::tls::rustls::server::WebPkiClientVerifier;
use crate::tls::rustls::sync::Arc;
use crate::tls::rustls::{ClientConfig, RootCertStore, ServerConfig};

pub(crate) const IDENTITY: KeyType = KeyType::EcdsaP256;

pub(crate) fn configs(staple: Vec<u8>) -> (ClientConfig, ServerConfig) {
    let kt = IDENTITY;
    let mut provider = default_provider();
    provider.cipher_suites = vec![cipher_suite::TLS13_AES_128_GCM_SHA256];
    let provider = Arc::new(provider);
    let mut roots = RootCertStore::empty();
    roots.add(kt.ca_cert().into_owned()).expect("root");
    let verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots.clone()), provider.clone())
            .build()
            .expect("verifier");
    let mut config = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_client_cert_verifier(verifier)
        .with_single_cert_with_ocsp(kt.get_chain(), kt.get_key(), staple)
        .expect("server identity");
    let mut client = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots)
        .with_client_auth_cert(kt.get_client_chain(), kt.get_client_key())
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
