//! A worker for scripts/verify-tls.py. The supervisor supplies a dormant TCP
//! socket on stdin and a private, bidirectional control socket on stdout.
//! Only the original worker does application I/O before the transfer.
//! All identities in this example are ephemeral loopback test identities.

#![forbid(unsafe_code)]

#[cfg(feature = "telemetry")]
#[path = "common/host.rs"]
pub mod host;

#[path = "common/tls_fixture.rs"]
mod tls_fixture;
use live_handoff::tls::{
    self, BufferSizes, Prepared, Refused,
    client::{self, Client},
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, DnsName, ServerName},
    },
    server::{self, Server},
};
use std::cell::Cell;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use tls_fixture::{Result, TIMEOUT, approved, certificate, client_config, read, server_config};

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

type Decision<T> = std::result::Result<Prepared<T>, Refused<T>>;

// The same fixture exercises the one-call and split APIs in both roles.
struct Actions<T, G, W> {
    close: fn(&mut T),
    buffered: fn(&T) -> BufferSizes,
    update: fn(&mut T) -> std::result::Result<(), tls::Error>,
    prepare: fn(T, UnixStream, ServerConfig, G) -> Decision<T>,
    prepare_with: fn(T, W) -> Decision<T>,
}

fn source<T: Read + Write, G: Send, W: Send>(
    host: &mut UnixStream,
    case: &str,
    mut owner: T,
    grant: G,
    actions: Actions<T, G, W>,
    preflight: Option<
        impl FnOnce(UnixStream, ServerConfig, G) -> std::result::Result<W, tls::Error> + Send,
    >,
) -> Result<()> {
    let listener = UnixListener::bind("transfer.sock")?;
    serve(&mut owner, 1)?;
    host.write_all(b"P")?;
    let (direct, _) = listener.accept()?;
    let config = server_config("control", "source")?;
    let boundary = |owner: &mut T| -> Result<()> {
        if case == "update" {
            (actions.update)(owner).map_err(reason)?;
            assert!((actions.buffered)(owner).pending_tls > 0);
        }
        if matches!(case, "buffered" | "over-limit") {
            assert_eq!((actions.buffered)(owner).unread_plaintext, 2);
        }
        Ok(())
    };
    let staged = if let Some(start) = preflight {
        // The supervisor won't let B authenticate until A answers two more
        // requests on this socket. Only the profile goes to the other thread.
        let mut signal = host.try_clone()?;
        let setup = std::thread::scope(|scope| -> Result<_> {
            let task = std::thread::Builder::new().spawn_scoped(scope, move || {
                signal.write_all(b"W")?;
                io::Result::Ok(start(direct, config, grant))
            })?;
            serve(&mut owner, 2)?;
            assert!(!task.is_finished());
            host.write_all(b"F")?;
            Ok(task.join().map_err(|_| "preflight panicked")??)
        })?;
        if case == "declined" {
            // B can close the channel or exit before identity verification.
            assert!(matches!(
                setup,
                Err(tls::Error::Channel | tls::Error::Unauthorized)
            ));
            host.write_all(b"R")?;
            return finish(owner, actions.close);
        }
        let warmed = setup.map_err(reason)?;
        host.write_all(b"H")?;
        // Advance the original connection again *after* authentication.
        serve(&mut owner, 1)?;
        boundary(&mut owner)?;
        host.write_all(b"S")?;
        (actions.prepare_with)(owner, warmed)
    } else {
        boundary(&mut owner)?;
        host.write_all(b"S")?;
        (actions.prepare)(owner, direct, config, grant)
    };
    let original = match staged {
        Err(refusal) if case == "over-limit" && refusal.reason == tls::Error::Busy => {
            refusal.resume()
        }
        Err(refusal) if case == "misbound" && refusal.reason == tls::Error::Unauthorized => {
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
    finish(original, actions.close)
}

fn successor<T: Read + Write>(
    host: &mut UnixStream,
    case: &str,
    result: std::result::Result<T, tls::Error>,
    close: fn(&mut T),
) -> Result<()> {
    let mut active = match result {
        Err(tls::Error::Unauthorized) if matches!(case, "refuse" | "revoked" | "declined") => {
            return Ok(host.write_all(b"N")?);
        }
        Err(tls::Error::Channel) if matches!(case, "rollback" | "over-limit" | "misbound") => {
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
    let live = case.starts_with("live-");
    let case = case.strip_prefix("live-").unwrap_or(&case);
    let socket = TcpStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut host = UnixStream::from(io::stdout().as_fd().try_clone_to_owned()?);
    host.set_read_timeout(Some(TIMEOUT))?;
    host.set_write_timeout(Some(TIMEOUT))?;
    let grant = approved(&mut host)?;
    let name = DnsName::try_from("localhost")?;
    let source_name = ServerName::try_from("localhost")?;
    let is_source = side == "source";
    #[cfg(feature = "telemetry")]
    let observations = host::Host::with_capacity(
        if is_source { "source" } else { "successor" },
        if std::env::var_os("TLS_DEMO_FULL_QUEUE").is_some() {
            0
        } else {
            16
        },
    );
    let mut policy = grant.connection.policy;
    if !is_source && (case == "declined" || (!live && case == "refuse")) {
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
        chain.first() == Some(&peer) && case != "refuse" && (case != "revoked" || checks.get() == 1)
    };
    let mut connect = || -> io::Result<_> {
        let direct = UnixStream::connect("transfer.sock")?;
        if live {
            host.write_all(b"D")?;
            assert_eq!(&read::<1>(&mut host)?, b"G");
        }
        Ok(direct)
    };
    let credentials = || client_config("control", "successor");

    if role == "server" {
        let profile = server::Profile::new(server_config("app", "server")?, name, policy)
            .and_then(|p| match case {
                "buffered" | "over-limit" => p.with_buffer_limits(limits),
                "update" => p.with_key_update_handoff(limits),
                _ => Ok(p),
            })
            .map_err(reason)?;
        #[cfg(feature = "telemetry")]
        let profile = profile.with_observer(std::sync::Arc::new(observations.metrics.clone()));
        if is_source {
            let old = Server::new(profile.clone(), socket).map_err(reason)?;
            source(
                &mut host,
                case,
                old,
                grant.connection,
                Actions {
                    close: Server::send_close_notify,
                    buffered: Server::buffered,
                    update: Server::refresh_traffic_keys,
                    prepare: Server::prepare,
                    prepare_with: Server::prepare_with,
                },
                live.then_some(move |direct, config, grant| {
                    profile.preflight(direct, config, grant)
                }),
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
            successor(&mut host, case, new, Server::send_close_notify)
        }
    } else {
        let profile = client::Profile::new(client_config("app", "client")?, name, policy)
            .and_then(|p| match case {
                "buffered" | "over-limit" => p.with_buffer_limits(limits),
                "update" => p.with_key_update_handoff(limits),
                _ => Ok(p),
            })
            .map_err(reason)?;
        #[cfg(feature = "telemetry")]
        let profile = profile.with_observer(std::sync::Arc::new(observations.metrics.clone()));
        if is_source {
            let old = Client::new(profile.clone(), socket).map_err(reason)?;
            source(
                &mut host,
                case,
                old,
                grant,
                Actions {
                    close: Client::send_close_notify,
                    buffered: Client::buffered,
                    update: Client::refresh_traffic_keys,
                    prepare: Client::prepare,
                    prepare_with: Client::prepare_with,
                },
                live.then_some(move |direct, config, grant| {
                    profile.preflight(direct, config, grant)
                }),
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
            successor(&mut host, case, new, Client::send_close_notify)
        }
    }?;
    #[cfg(feature = "telemetry")]
    {
        // The supervisor times the two notifications on its own monotonic
        // clock. It supplies these observations after the ownership decision.
        use live_handoff::telemetry::TlsOutcome;
        use std::time::Duration;
        let recovered = matches!(
            case,
            "rollback" | "refuse" | "over-limit" | "misbound" | "declined"
        );
        if is_source == recovered {
            let endpoint = if role == "server" {
                tls::Endpoint::Server
            } else {
                tls::Endpoint::Client
            };
            if case != "declined" {
                let outcome = match case {
                    "revoked" => TlsOutcome::Failed,
                    "rollback" => TlsOutcome::RolledBack,
                    _ if recovered => TlsOutcome::Refused,
                    _ => TlsOutcome::Promoted,
                };
                let elapsed = u64::from_be_bytes(read(&mut host)?);
                observations.metrics.record_tls_outcome(
                    endpoint,
                    outcome,
                    Duration::from_nanos(elapsed),
                );
            }
            let elapsed = u64::from_be_bytes(read(&mut host)?);
            observations
                .metrics
                .record_tls_cleanup(endpoint, true, Duration::from_nanos(elapsed));
        }
    }
    Ok(())
}
