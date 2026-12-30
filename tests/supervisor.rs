//! Run the real worker API in direct children of the test controller.
#![cfg(feature = "supervisor")]

use live_handoff::supervisor::{Phase, Supervisor, Update, Worker};
use live_handoff::{Halves, Progress};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{
    Pid, PidfdFlags, Signal, WaitId, WaitIdOptions, pidfd_open, pidfd_send_signal, waitid,
};
use std::env;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(10);
const ROLE: &str = "ROLLING_FIXTURE_ROLE";

fn launch(role: &str) -> io::Result<Command> {
    let mut cmd = Command::new(env::current_exe()?);
    cmd.args(["--exact", "fixture", "--nocapture"])
        .env(ROLE, role)
        .stdout(Stdio::null());
    Ok(cmd)
}

#[test]
fn fixture() -> io::Result<()> {
    let Ok(role) = env::var(ROLE) else {
        return Ok(());
    };
    if role == "incompatible" {
        assert!(Worker::join(99, LIMIT).is_err());
        return Ok(());
    }
    let mut worker = Worker::join(1, LIMIT * 2)?;
    match role.as_str() {
        "queued" => {
            assert_eq!(worker.control(LIMIT)?, Update::Accepted);
            let mut go = [0];
            // The test closes the second peer before allowing this worker
            // to receive its descriptor. Its reset must stay local.
            worker.clients()[0].stream.read_exact(&mut go)?;
            assert_eq!(worker.control(LIMIT)?, Update::Accepted);
            // A reset and the signal on the first socket can arrive in
            // either order. Freeze both clients only once the reset is real.
            let reset = &worker.clients()[1].stream;
            let mut fds = [PollFd::new(reset, PollFlags::IN)];
            let timeout = Timespec::try_from(LIMIT).expect("test timeout");
            assert_eq!(poll(&mut fds, Some(&timeout))?, 1);
            assert!(fds[0].revents().intersects(PollFlags::ERR | PollFlags::HUP));
            assert_eq!(
                reset.peer_addr().expect_err("reset").kind(),
                io::ErrorKind::NotConnected
            );
            worker.clients()[0].stream.write_all(&go)?;
            assert_eq!(worker.control(LIMIT)?, Update::Retire);
            return Ok(());
        }
        "retained" => {
            assert_eq!(worker.clients().len(), 2);
            assert!(worker.clients()[1].stream.peer_addr().is_err());
        }
        "save" => {
            assert_eq!(worker.control(LIMIT)?, Update::Accepted);
            let client = &mut worker.clients()[0];
            let mut input = [0; 3];
            client.stream.read_exact(&mut input)?;
            client.stream.write_all(b"X")?;
            client.progress = Progress::record(&input, b"XYZ", Some(1), Halves::default())?;
            assert_eq!(worker.control(LIMIT)?, Update::Resumed);
            assert_eq!(worker.clients()[0].progress.pending(), b"YZ");
            assert_eq!(worker.control(LIMIT)?, Update::Retire);
            assert!(worker.clients().is_empty());
            assert!(worker.control(LIMIT).is_err());
            return Ok(());
        }
        "restore" => {
            assert_eq!(worker.clients().len(), 1);
            let client = &mut worker.clients()[0];
            assert_eq!(client.progress.sent(), 1);
            client.flush_pending()?;
            client.stream.write_all(&client.progress.take_unread())?;
        }
        _ => (),
    }
    let generation = worker.generation().id;
    worker.serve(LIMIT, |endpoint| {
        let mut byte = [0];
        if endpoint.stream.read(&mut byte)? == 0 {
            return Ok(false);
        }
        endpoint.stream.write_all(&[byte[0], generation as u8])?;
        Ok(true)
    })
}

#[test]
fn seal_keeps_new_clients_on_peers_and_restores_exact_progress() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let (mut pool, mut acceptor) = Supervisor::new(listener, 1)?;
    let mut client = TcpStream::connect(address)?;
    client.set_read_timeout(Some(LIMIT))?;
    assert_eq!(
        acceptor.accept().expect_err("no owner").kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(acceptor.has_pending());
    let slot = pool.start(1, launch("save")?, LIMIT)?;
    let peer = pool.start(2, launch("echo")?, LIMIT)?;
    assert_eq!(acceptor.accept()?, slot);
    assert!(!acceptor.has_pending());
    client.write_all(b"abc")?;
    let mut prefix = [0];
    client.read_exact(&mut prefix)?;
    assert_eq!(prefix, *b"X");

    let first = pool.prepare(slot, 3, launch("restore")?, LIMIT)?;
    assert_eq!(pool.park(first)?, 1);
    pool.abort(first, LIMIT)?;
    assert!(pool.prepare(slot, 3, launch("restore")?, LIMIT).is_err());

    let next = pool.prepare(slot, 4, launch("restore")?, LIMIT)?;
    assert_eq!(pool.park(next)?, 1);
    assert!(pool.release(first).is_err());
    assert!(pool.cpu_time().is_err());
    let mut fresh = TcpStream::connect(address)?;
    fresh.set_read_timeout(Some(LIMIT))?;
    assert_eq!(acceptor.accept()?, peer);
    fresh.write_all(b"?")?;
    let mut answer = [0; 2];
    fresh.read_exact(&mut answer)?;
    assert_eq!(answer, [b'?', 2]);

    // Hold this particular child after staging so the confirmation wait
    // actually expires. The grant remains queued and must never be resent.
    let pid = Pid::from_raw(next.successor_pid as i32).expect("child PID");
    let standby = pidfd_open(pid, PidfdFlags::empty())?;
    pidfd_send_signal(&standby, Signal::STOP)?;
    let start = Instant::now();
    while waitid(
        WaitId::Pid(pid),
        WaitIdOptions::STOPPED | WaitIdOptions::NOHANG,
    )?
    .is_none()
    {
        assert!(start.elapsed() < LIMIT, "standby did not stop");
        std::thread::sleep(Duration::from_millis(1));
    }
    pool.release(next)?;
    assert_eq!(pool.pending(), Some((next, Phase::Unconfirmed)));
    assert!(pool.abort(next, LIMIT).is_err());
    assert!(pool.recover(first, LIMIT).is_err());
    assert!(pool.recover(next, Duration::ZERO).is_err());
    assert_eq!(
        pool.recover(next, Duration::from_millis(5))
            .expect_err("no confirmation")
            .kind(),
        io::ErrorKind::TimedOut
    );
    assert_eq!(pool.pending(), Some((next, Phase::Unconfirmed)));
    let mut during = TcpStream::connect(address)?;
    during.set_read_timeout(Some(LIMIT))?;
    assert_eq!(acceptor.accept()?, peer);
    during.write_all(b"?")?;
    during.read_exact(&mut answer)?;
    assert_eq!(answer, [b'?', 2]);
    pidfd_send_signal(&standby, Signal::CONT)?;
    pool.recover(next, LIMIT)?;
    assert_eq!(
        pool.installed(slot),
        Some((next.successor, next.successor_pid))
    );
    let mut data = [0; 5];
    client.read_exact(&mut data)?;
    assert_eq!(data, *b"YZabc");
    client.write_all(b"!")?;
    client.read_exact(&mut answer)?;
    assert_eq!(answer, [b'!', 4]);
    Ok(())
}

#[test]
fn reset_during_dispatch_does_not_cancel_another_clients_transfer() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let (mut pool, mut acceptor) = Supervisor::new(listener, 1)?;
    let slot = pool.start(1, launch("queued")?, LIMIT)?;
    let peer = pool.start(2, launch("echo")?, LIMIT)?;
    let mut retained = TcpStream::connect(address)?;
    retained.set_read_timeout(Some(LIMIT))?;
    assert_eq!(acceptor.accept()?, slot);
    let _other = TcpStream::connect(address)?;
    assert_eq!(acceptor.accept()?, peer);
    let closed = TcpStream::connect(address)?;
    assert_eq!(acceptor.accept()?, slot);
    rustix::net::sockopt::set_socket_linger(&closed, Some(Duration::ZERO))?;
    drop(closed);
    retained.write_all(b"a")?;
    let mut echo = [0];
    retained.read_exact(&mut echo)?;
    assert_eq!(echo, *b"a");
    let ticket = pool.prepare(slot, 3, launch("retained")?, LIMIT)?;
    assert_eq!(pool.apply(ticket)?, 2);
    retained.write_all(b"b")?;
    let mut answer = [0; 2];
    retained.read_exact(&mut answer)?;
    assert_eq!(answer, [b'b', 3]);
    Ok(())
}

#[test]
fn failed_start_and_last_worker_refusal_leave_service_available() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let (mut pool, mut acceptor) = Supervisor::new(listener, 1)?;
    let only = pool.start(1, launch("echo")?, LIMIT)?;
    assert!(
        pool.prepare(only, 2, launch("incompatible")?, LIMIT)
            .is_err()
    );
    assert_eq!(pool.pending(), None);
    let ticket = pool.prepare(only, 3, launch("echo")?, LIMIT)?;
    assert!(pool.park(ticket).is_err());
    assert_eq!(pool.pending(), Some((ticket, Phase::Ready)));
    pool.abort(ticket, LIMIT)?;
    let mut client = TcpStream::connect(address)?;
    client.set_read_timeout(Some(LIMIT))?;
    assert_eq!(acceptor.accept()?, only);
    client.write_all(b"?")?;
    let mut answer = [0; 2];
    client.read_exact(&mut answer)?;
    assert_eq!(answer, [b'?', 1]);
    Ok(())
}
