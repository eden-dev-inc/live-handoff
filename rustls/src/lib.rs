//! Configuration and connection types from the embedded rustls fork.
//!
//! Start a terminating endpoint through [`crate::tls::server`] or
//! [`crate::tls::client`]. Use [`crate::tls::provider`] for the handoff
//! profile. The fork uses the standard library and AWS-LC with TLS 1.3.
//! Application features select Live Handoff capabilities. Upstream rustls
//! feature switches and upstream provider defaults do not apply here.
//!
//! ```
//! use live_handoff::tls::{provider, rustls};
//!
//! let client = rustls::ClientConfig::builder_with_provider(provider().into())
//!     .with_protocol_versions(&[&rustls::version::TLS13])?;
//! # let _ = client;
//! # Ok::<(), rustls::Error>(())
//! ```
//!
//! Configuration types must come from this module. A separately compiled
//! rustls defines independent types and a separate default provider.
//! See the [worker guide](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/tls.md)
//! and [source notes](https://github.com/eden-dev-inc/live-handoff/blob/main/rustls/README.md).

// Require docs for public APIs, deny unsafe code, etc.
#![forbid(unsafe_code, unused_must_use)]
#![cfg_attr(not(any(read_buf, bench, coverage_nightly)), forbid(unstable_features))]
#![warn(
    clippy::alloc_instead_of_core,
    clippy::manual_let_else,
    clippy::std_instead_of_core,
    clippy::use_self,
    clippy::upper_case_acronyms,
    elided_lifetimes_in_paths,
    missing_docs,
    trivial_casts,
    trivial_numeric_casts,
    unreachable_pub,
    unused_import_braces,
    unused_extern_crates,
    unused_qualifications
)]
// Relax these clippy lints:
// - ptr_arg: this triggers on references to type aliases that are Vec
//   underneath.
// - too_many_arguments: some things just need a lot of state, wrapping it
//   doesn't necessarily make it easier to follow what's going on
// - new_ret_no_self: we sometimes return `Arc<Self>`, which seems fine
// - single_component_path_imports: our top-level `use log` import causes
//   a false positive, https://github.com/rust-lang/rust-clippy/issues/5210
// - new_without_default: for internal constructors, the indirection is not
//   helpful
#![allow(
    clippy::too_many_arguments,
    clippy::new_ret_no_self,
    clippy::ptr_arg,
    clippy::single_component_path_imports,
    clippy::new_without_default
)]
// The parent crate selects a stable, fixed profile. Upstream nightly
// features and test fixtures require the upstream workspace.

#[cfg(doc)]
use crate::tls::rustls::crypto::CryptoProvider;

// Import `test` sysroot crate for `Bencher` definitions.
#[cfg(bench)]
#[allow(unused_extern_crates)]
extern crate test;

// log for logging (optional).
#[cfg(rustls_feature = "logging")]
use log;

#[cfg(not(rustls_feature = "logging"))]
mod log {
    macro_rules! trace    ( ($($tt:tt)*) => {{}} );
    macro_rules! debug    ( ($($tt:tt)*) => {{}} );
    macro_rules! error    ( ($($tt:tt)*) => {{}} );
    macro_rules! _warn    ( ($($tt:tt)*) => {{}} );
    pub(crate) use {_warn as warn, debug, error, trace};
}

#[cfg(rustls_test)]
#[macro_use]
mod test_macros;

/// This internal `sync` module aliases the `Arc` implementation to allow downstream forks
/// of rustls targeting architectures without atomic pointers to replace the implementation
/// with another implementation such as `portable_atomic_util::Arc` in one central location.
mod sync {
    #[allow(clippy::disallowed_types)]
    pub(crate) type Arc<T> = alloc::sync::Arc<T>;
    #[allow(clippy::disallowed_types)]
    pub(crate) type Weak<T> = alloc::sync::Weak<T>;
}

#[macro_use]
mod msgs;
mod common_state;
pub mod compress;
mod conn;
/// Crypto provider interface.
pub mod crypto;
mod error;
#[cfg(all(rustls_feature = "native-handoff", target_os = "linux"))]
pub mod handoff;
mod hash_hs;
#[cfg(any(rustls_feature = "std", rustls_feature = "hashbrown"))]
mod limited_cache;
mod rand;
mod record_layer;
#[cfg(rustls_feature = "std")]
mod stream;
#[cfg(rustls_feature = "tls12")]
mod tls12;
mod tls13;
mod vecbuf;
mod verify;
#[cfg(rustls_test)]
mod verifybench;
mod x509;
#[macro_use]
mod check;
#[cfg(rustls_feature = "logging")]
mod bs_debug;
mod builder;
mod enums;
mod key_log;
#[cfg(rustls_feature = "std")]
mod key_log_file;
mod suites;
mod versions;
mod webpki;

/// Internal classes that are used in integration tests.
/// The contents of this section DO NOT form part of the stable interface.
#[allow(missing_docs)]
#[doc(hidden)]
pub mod internal {
    /// Low-level TLS message parsing and encoding functions.
    pub mod msgs {
        pub mod base {
            pub use crate::tls::rustls::msgs::base::{Payload, PayloadU16};
        }
        pub mod codec {
            pub use crate::tls::rustls::msgs::codec::{Codec, Reader};
        }
        pub mod enums {
            pub use crate::tls::rustls::msgs::enums::{
                AlertLevel, EchVersion, ExtensionType, HpkeAead, HpkeKdf, HpkeKem,
            };
        }
        pub mod fragmenter {
            pub use crate::tls::rustls::msgs::fragmenter::MessageFragmenter;
        }
        pub mod handshake {
            pub use crate::tls::rustls::msgs::handshake::{
                EchConfigContents, EchConfigPayload, HpkeKeyConfig, HpkeSymmetricCipherSuite,
            };
        }
        pub mod message {
            pub use crate::tls::rustls::msgs::message::{
                Message, MessagePayload, OutboundOpaqueMessage, PlainMessage,
            };
        }
        pub mod persist {
            pub use crate::tls::rustls::msgs::persist::ServerSessionValue;
        }
    }

    pub use crate::tls::rustls::tls13::key_schedule::{derive_traffic_iv, derive_traffic_key};

    pub mod fuzzing {
        pub use crate::tls::rustls::msgs::deframer::fuzz_deframer;
    }
}

/// Unbuffered connection API
///
/// This is an alternative to the [`crate::tls::rustls::ConnectionCommon`] API that does not internally buffer
/// TLS nor plaintext data. Instead those buffers are managed by the API user so they have
/// control over when and how to allocate, resize and dispose of them.
///
/// This API is lower level than the `ConnectionCommon` API and is built around a state machine
/// interface where the API user must handle each state to advance and complete the
/// handshake process.
///
/// Like the `ConnectionCommon` API, no IO happens internally so all IO must be handled by the API
/// user. Unlike the `ConnectionCommon` API, this API does not make use of the [`std::io::Read`] and
/// [`std::io::Write`] traits so it's usable in no-std context.
///
/// The entry points into this API are [`crate::tls::rustls::client::UnbufferedClientConnection::new`],
/// [`crate::tls::rustls::server::UnbufferedServerConnection::new`] and
/// [`unbuffered::UnbufferedConnectionCommon::process_tls_records`]. The state machine API is
/// documented in [`unbuffered::ConnectionState`].
///
/// # Examples
///
/// [`unbuffered-client`] and [`unbuffered-server`] are examples that fully exercise the API in
/// std, non-async context.
///
/// [`unbuffered-client`]: https://github.com/rustls/rustls/blob/main/examples/src/bin/unbuffered-client.rs
/// [`unbuffered-server`]: https://github.com/rustls/rustls/blob/main/examples/src/bin/unbuffered-server.rs
pub mod unbuffered {
    pub use crate::tls::rustls::conn::UnbufferedConnectionCommon;
    pub use crate::tls::rustls::conn::unbuffered::{
        AppDataRecord, ConnectionState, EncodeError, EncodeTlsData, EncryptError,
        InsufficientSizeError, ReadEarlyData, ReadTraffic, TransmitTlsData, UnbufferedStatus,
        WriteTraffic,
    };
}

// The public interface is:
pub use crate::tls::rustls::builder::{ConfigBuilder, ConfigSide, WantsVerifier, WantsVersions};
pub use crate::tls::rustls::common_state::{CommonState, HandshakeKind, IoState, Side};
#[cfg(rustls_feature = "std")]
pub use crate::tls::rustls::conn::{Connection, Reader, Writer};
pub use crate::tls::rustls::conn::{ConnectionCommon, SideData, kernel};
pub use crate::tls::rustls::enums::{
    AlertDescription, CertificateCompressionAlgorithm, CipherSuite, ContentType, HandshakeType,
    ProtocolVersion, SignatureAlgorithm, SignatureScheme,
};
pub use crate::tls::rustls::error::{
    CertRevocationListError, CertificateError, EncryptedClientHelloError, Error,
    ExtendedKeyPurpose, InconsistentKeys, InvalidMessage, OtherError, PeerIncompatible,
    PeerMisbehaved,
};
pub use crate::tls::rustls::key_log::{KeyLog, NoKeyLog};
#[cfg(rustls_feature = "std")]
pub use crate::tls::rustls::key_log_file::KeyLogFile;
pub use crate::tls::rustls::msgs::enums::NamedGroup;
pub use crate::tls::rustls::msgs::ffdhe_groups;
pub use crate::tls::rustls::msgs::handshake::DistinguishedName;
#[cfg(rustls_feature = "std")]
pub use crate::tls::rustls::stream::{Stream, StreamOwned};
pub use crate::tls::rustls::suites::{
    CipherSuiteCommon, ConnectionTrafficSecrets, ExtractedSecrets, SupportedCipherSuite,
};
#[cfg(rustls_feature = "std")]
pub use crate::tls::rustls::ticketer::TicketRotator;
#[cfg(any(rustls_feature = "std", rustls_feature = "hashbrown"))]
// < XXX: incorrect feature gate
pub use crate::tls::rustls::ticketer::TicketSwitcher;
#[cfg(rustls_feature = "tls12")]
pub use crate::tls::rustls::tls12::Tls12CipherSuite;
pub use crate::tls::rustls::tls13::Tls13CipherSuite;
pub use crate::tls::rustls::verify::DigitallySignedStruct;
pub use crate::tls::rustls::versions::{ALL_VERSIONS, DEFAULT_VERSIONS, SupportedProtocolVersion};
pub use crate::tls::rustls::webpki::RootCertStore;

/// Items for use in a client.
pub mod client {
    pub(super) mod builder;
    mod client_conn;
    mod common;
    mod ech;
    #[cfg(all(rustls_feature = "native-handoff", target_os = "linux"))]
    pub mod handoff;
    pub(super) mod handy;
    mod hs;
    #[cfg(rustls_test)]
    mod test;
    #[cfg(rustls_feature = "tls12")]
    mod tls12;
    mod tls13;

    pub use builder::WantsClientCert;
    pub use client_conn::{
        ClientConfig, ClientConnectionData, ClientSessionStore, EarlyDataError, ResolvesClientCert,
        Resumption, TicketRequest, Tls12Resumption, UnbufferedClientConnection,
    };
    #[cfg(rustls_feature = "std")]
    pub use client_conn::{ClientConnection, WriteEarlyData};
    pub use ech::{EchConfig, EchGreaseConfig, EchMode, EchStatus};
    pub use handy::AlwaysResolvesClientRawPublicKeys;
    #[cfg(any(rustls_feature = "std", rustls_feature = "hashbrown"))]
    pub use handy::ClientSessionMemoryCache;

    /// Dangerous configuration that should be audited and used with extreme care.
    pub mod danger {
        pub use super::builder::danger::DangerousClientConfigBuilder;
        pub use super::client_conn::danger::DangerousClientConfig;
        pub use crate::tls::rustls::verify::{
            HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
        };
    }

    pub use crate::tls::rustls::msgs::persist::{Tls12ClientSessionValue, Tls13ClientSessionValue};
    pub use crate::tls::rustls::webpki::{
        ServerCertVerifierBuilder, VerifierBuilderError, WebPkiServerVerifier,
        verify_server_cert_signed_by_trust_anchor, verify_server_name,
    };
}

pub use client::ClientConfig;
#[cfg(rustls_feature = "std")]
pub use client::ClientConnection;

/// Items for use in a server.
pub mod server {
    pub(crate) mod builder;
    mod common;
    #[cfg(all(rustls_feature = "native-handoff", target_os = "linux"))]
    pub mod handoff;
    pub(crate) mod handy;
    mod hs;
    mod server_conn;
    #[cfg(rustls_test)]
    mod test;
    #[cfg(rustls_feature = "tls12")]
    mod tls12;
    mod tls13;

    pub use builder::WantsServerCert;
    #[cfg(any(rustls_feature = "std", rustls_feature = "hashbrown"))]
    pub use handy::ResolvesServerCertUsingSni;
    #[cfg(any(rustls_feature = "std", rustls_feature = "hashbrown"))]
    pub use handy::ServerSessionMemoryCache;
    pub use handy::{AlwaysResolvesServerRawPublicKeys, NoServerSessionStorage};
    pub use server_conn::{
        Accepted, ClientHello, ProducesTickets, ResolvesServerCert, ServerConfig,
        ServerConnectionData, StoresServerSessions, UnbufferedServerConnection,
    };
    #[cfg(rustls_feature = "std")]
    pub use server_conn::{AcceptedAlert, Acceptor, ReadEarlyData, ServerConnection};

    pub use crate::tls::rustls::enums::CertificateType;
    pub use crate::tls::rustls::verify::NoClientAuth;
    pub use crate::tls::rustls::webpki::{
        ClientCertVerifierBuilder, ParsedCertificate, VerifierBuilderError, WebPkiClientVerifier,
    };

    /// Dangerous configuration that should be audited and used with extreme care.
    pub mod danger {
        pub use crate::tls::rustls::verify::{ClientCertVerified, ClientCertVerifier};
    }
}

pub use server::ServerConfig;
#[cfg(rustls_feature = "std")]
pub use server::ServerConnection;

/// All defined protocol versions appear in this module.
///
/// ALL_VERSIONS is a provided as an array of all of these values.
pub mod version {
    #[cfg(rustls_feature = "tls12")]
    pub use crate::tls::rustls::versions::TLS12;
    pub use crate::tls::rustls::versions::TLS13;
}

/// Re-exports the contents of the [rustls-pki-types](https://docs.rs/rustls-pki-types) crate for easy access
pub mod pki_types {
    #[doc(no_inline)]
    pub use pki_types::*;
}

/// Message signing interfaces.
pub mod sign {
    pub use crate::tls::rustls::crypto::signer::{
        CertifiedKey, Signer, SigningKey, SingleCertAndKey, public_key_to_spki,
    };
}

/// APIs for implementing QUIC TLS
pub mod quic;

#[cfg(any(rustls_feature = "std", rustls_feature = "hashbrown"))] // < XXX: incorrect feature gate
/// APIs for implementing TLS tickets
pub mod ticketer;

/// This is the rustls manual.
pub mod manual;

pub mod time_provider;

/// APIs abstracting over locking primitives.
pub mod lock;

/// Polyfills for features that are not yet stabilized or available with current MSRV.
pub(crate) mod polyfill;

#[cfg(any(rustls_feature = "std", rustls_feature = "hashbrown"))]
mod hash_map {
    #[cfg(rustls_feature = "std")]
    pub(crate) use std::collections::HashMap;
    #[cfg(rustls_feature = "std")]
    pub(crate) use std::collections::hash_map::Entry;

    #[cfg(all(not(rustls_feature = "std"), rustls_feature = "hashbrown"))]
    pub(crate) use hashbrown::HashMap;
    #[cfg(all(not(rustls_feature = "std"), rustls_feature = "hashbrown"))]
    pub(crate) use hashbrown::hash_map::Entry;
}
