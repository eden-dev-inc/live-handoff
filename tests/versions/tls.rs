//! An activated endpoint becomes the source of a new transfer on this same socket.

#![forbid(unsafe_code)]

mod exchange;
#[path = "../../examples/common/tls_fixture.rs"]
mod tls_fixture;

use exchange::{answer, read};
use live_handoff::tls::{
    self, Prepared, Refused,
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
use tls_fixture::{Result, TIMEOUT, approved, certificate, client_config, server_config};

fn error(reason: tls::Error) -> io::Error {
    io::Error::other(format!("TLS handoff {reason:?}"))
}

fn serve<T: Read + Write, W>(
    mut host: UnixStream,
    mut owner: T,
    preflight: impl Fn(UnixStream, ServerConfig, client::Grant) -> std::result::Result<W, tls::Error>,
    prepare: fn(T, W) -> std::result::Result<Prepared<T>, Refused<T>>,
    close: fn(&mut T),
) -> Result<()> {
    owner.flush()?;
    host.write_all(b"A")?;
    answer(&mut owner, None)?;
    loop {
        let [command] = read(&mut host)?;
        if command == b'X' {
            assert_eq!(owner.read(&mut [0])?, 0);
            close(&mut owner);
            return Ok(owner.flush()?);
        }
        let grant = approved(&mut host)?;
        let listener = UnixListener::bind("transfer.sock")?;
        host.write_all(b"L")?;
        let setup = preflight(
            listener.accept()?.0,
            server_config("control", "source")?,
            grant,
        );
        if command == b'D' {
            assert!(matches!(
                setup,
                Err(tls::Error::Unauthorized | tls::Error::Channel)
            ));
            host.write_all(b"R")?;
            answer(&mut owner, None)?;
            continue;
        }
        assert_eq!(command, b'U');
        let ready = setup.map_err(error)?;
        // Serve one more request on the current build after authentication.
        host.write_all(b"P")?;
        answer(&mut owner, None)?;
        let staged = prepare(owner, ready).map_err(|refusal| error(refusal.reason))?;
        staged.commit().map_err(error)?;
        host.write_all(b"C")?;
        assert_eq!(read::<1>(&mut host)?, [b'X']);
        return Ok(());
    }
}

fn activated<T>(
    result: std::result::Result<T, tls::Error>,
    case: &str,
    checks: usize,
) -> Result<Option<T>> {
    match (case, result) {
        ("decline", Err(tls::Error::Unauthorized)) if checks == 0 => Ok(None),
        ("initial", Ok(owner)) if checks == 0 => Ok(Some(owner)),
        // A receiver checks the application peer at staging and again after exit.
        ("upgrade", Ok(owner)) if checks == 2 => Ok(Some(owner)),
        (_, Err(reason)) => Err(error(reason).into()),
        _ => Err("unexpected activation or authorization count".into()),
    }
}

fn main() -> Result<()> {
    let [role, side, case]: [String; 3] = std::env::args()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "use the version supervisor")?;
    let socket = TcpStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut host = UnixStream::from(io::stdout().as_fd().try_clone_to_owned()?);
    host.set_read_timeout(Some(TIMEOUT))?;
    host.set_write_timeout(Some(TIMEOUT))?;
    let mut policy = read(&mut host)?;
    let first = side == "source";
    assert_eq!(first, case == "initial");
    if case == "decline" {
        assert!(!first);
        policy[0] ^= 1;
    }
    let peer = certificate(if role == "server" { "client" } else { "server" })?;
    let checks = Cell::new(0);
    let authorize = |chain: &[CertificateDer<'static>]| {
        checks.set(checks.get() + 1);
        chain.first() == Some(&peer)
    };
    let dns = DnsName::try_from("localhost")?;
    let source = ServerName::try_from("localhost")?;
    let receive = |host: &mut UnixStream| -> Result<_> {
        let grant = approved(host)?;
        Ok((
            UnixStream::connect("transfer.sock")?,
            client_config("control", "successor")?,
            grant,
        ))
    };
    if role == "server" {
        let profile =
            server::Profile::new(server_config("app", "server")?, dns, policy).map_err(error)?;
        let result = if first {
            Server::new(profile.clone(), socket)
        } else {
            let (direct, auth, grant) = receive(&mut host)?;
            Server::receive(
                profile.clone(),
                socket,
                direct,
                auth,
                source,
                grant.connection,
                authorize,
            )
        };
        let Some(owner) = activated(result, &case, checks.get())? else {
            return Ok(host.write_all(b"N")?);
        };
        serve(
            host,
            owner,
            |fd, cfg, g| profile.preflight(fd, cfg, g.connection),
            Server::prepare_with,
            Server::send_close_notify,
        )
    } else {
        assert_eq!(role, "client");
        let profile =
            client::Profile::new(client_config("app", "client")?, dns, policy).map_err(error)?;
        let result = if first {
            Client::new(profile.clone(), socket)
        } else {
            let (direct, auth, grant) = receive(&mut host)?;
            Client::receive(
                profile.clone(),
                socket,
                direct,
                auth,
                source,
                grant,
                authorize,
            )
        };
        let Some(owner) = activated(result, &case, checks.get())? else {
            return Ok(host.write_all(b"N")?);
        };
        serve(
            host,
            owner,
            |fd, cfg, g| profile.preflight(fd, cfg, g),
            Client::prepare_with,
            Client::send_close_notify,
        )
    }
}
