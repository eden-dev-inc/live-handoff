//! A single accepted socket, with a partial request carried into every successor.

#![forbid(unsafe_code)]

mod exchange;

use exchange::{answer, read};
use live_handoff::{
    Action, Activation, Connections, Endpoint, Flow, Halves, Operation, Owner, Progress, Shape,
    Upgrade,
};
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::process::Command;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(15);
const PROFILE: u64 = 1;

fn endpoint(flow: &mut Flow) -> io::Result<&mut Endpoint> {
    let Flow::Server(client) = flow else {
        return Err(io::Error::other("expected a server connection"));
    };
    Ok(client)
}

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let other = args.next().ok_or(io::ErrorKind::InvalidInput)?;
    let mut host = UnixStream::connect("supervisor.sock")?;
    host.set_read_timeout(Some(LIMIT))?;
    host.set_write_timeout(Some(LIMIT))?;
    // Only the supervisor can admit this executable and assign this attempt.
    let [action] = read(&mut host)?;
    let id = u64::from_be_bytes(read(&mut host)?);
    let mut flow = if action == b'I' {
        assert_eq!(id, 0);
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        host.write_all(&listener.local_addr()?.port().to_be_bytes())?;
        Flow::server(listener.accept()?.0)
    } else {
        let profile = match action {
            b'D' => PROFILE + 1,
            b'U' => PROFILE,
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        let result = Activation::receive(profile, Shape::Server, LIMIT);
        if action == b'D' {
            let err = result
                .err()
                .ok_or_else(|| io::Error::other("accepted wrong profile"))?;
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(err.to_string(), "application profile mismatch");
            return host.write_all(b"N");
        }
        let active = result?;
        assert_eq!(active.operation, Operation { id, profile });
        assert!(active.listener.is_none() && active.reply_sent);
        active.flow.ok_or(io::ErrorKind::InvalidData)?
    };
    let client = endpoint(&mut flow)?;
    let socket = &mut client.stream;
    socket.set_read_timeout(Some(LIMIT))?;
    socket.set_write_timeout(Some(LIMIT))?;
    let inode = fs::metadata(format!("/proc/self/fd/{}", socket.as_raw_fd()))?.ino();
    host.write_all(&inode.to_be_bytes())?;
    // The supervisor verifies retirement before releasing the second byte.
    let prefix = client.progress.take_unread();
    assert_eq!(prefix.len(), usize::from(action != b'I'));
    answer(socket, prefix.first().copied())?;
    match read::<1>(&mut host)? {
        [b'X'] => {
            assert_eq!(socket.read(&mut [0])?, 0);
            return socket.shutdown(Shutdown::Write);
        }
        [b'D'] => {}
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    }

    let child = || -> io::Result<Command> {
        let mut cmd = Command::new(&other);
        cmd.arg(env::current_exe()?);
        Ok(cmd)
    };
    let mut upgrade = Upgrade::new(Connections::handoff());
    upgrade.stage(flow)?;
    let denied = Operation {
        id: u64::from_be_bytes(read(&mut host)?),
        profile: PROFILE,
    };
    assert!(denied.id > id);
    assert!(upgrade.prepare(child()?, denied, LIMIT).is_err());
    assert_eq!(upgrade.status().owner, Owner::Source);
    let [mut worker]: [_; 1] = upgrade
        .resume()
        .try_into()
        .map_err(|_| io::Error::other("missing owner"))?;
    host.write_all(b"R")?;
    let restored = endpoint(worker.flow())?;
    answer(&mut restored.stream, None)?;

    assert_eq!(read::<1>(&mut host)?, [b'U']);
    let operation = Operation {
        id: u64::from_be_bytes(read(&mut host)?),
        profile: PROFILE,
    };
    assert!(operation.id > denied.id);
    let first = read::<1>(&mut restored.stream)?;
    restored.progress = Progress::record(&first, &[], Some(0), Halves::default())?;
    let mut committed = std::thread::scope(|scope| -> io::Result<_> {
        scope.spawn(move || {
            assert_eq!(worker.wait_for_change(Action::Serve, LIMIT), Action::Park);
            assert!(worker.park().is_ok());
        });
        upgrade.prepare(child()?, operation, LIMIT)?.commit()
    })?;
    assert_eq!(committed.status().owner, Owner::Unconfirmed);
    let report = committed.confirm(LIMIT)?;
    assert_eq!(report.operation, Some(operation.id));
    assert_eq!(report.owner, Owner::Successor);
    assert_eq!((report.handed_off, report.unresolved), (1, 0));
    assert!(upgrade.resume().is_empty());
    // The supervisor adopts the child when this source exits.
    host.write_all(&committed.child.id().to_be_bytes())
}
