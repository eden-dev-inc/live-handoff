//! Exercise a signed two-build upgrade. Run scripts/verify-package.sh --managed.
//! Only the synthetic application knows the frame layout. The build key stays
//! in the verifier. The service receives a pinned public key and a signature.

#[cfg(feature = "telemetry")]
#[path = "common/host.rs"]
pub mod host;
#[path = "common/managed_peers.rs"]
mod peers;
use live_handoff::management::{
    Action, Change, Coordinator, Error, Plan, Policy, Release, candidate_channel,
};
use live_handoff::rollout::{
    Handler, Health, Limits, Member, Outcome, Phase, Refusal, Request, Wave,
};
use live_handoff::{Activation, Connections, Flow, Owner, Shape};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, process, thread};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const PROFILE: u64 = 1;
const SERVICE: u64 = 17;
const WAIT: Duration = Duration::from_secs(10);
const WINDOW: Duration = Duration::from_millis(500);
const FAILURE: u8 = 2;

// Synthetic trusted principals for the local harness. The host must derive
// these from an authenticated channel, never from fields in a request body.
#[derive(PartialEq)]
enum Role {
    Operator,
    Observer,
}
use Role::{Observer, Operator};

fn read<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn reply(id: u8) -> [u8; 7] {
    let build: u8 = env!("CARGO_PKG_VERSION_MAJOR")
        .parse()
        .expect("small build number");
    let mut frame = [id, build, u8::from(id == FAILURE), 0, 0, 0, 0];
    frame[3..].copy_from_slice(&process::id().to_be_bytes());
    frame
}

fn worker() -> Result<()> {
    let mut pipe = candidate_channel()?;
    pipe.set_read_timeout(Some(WAIT))?;
    pipe.set_write_timeout(Some(WAIT))?;
    // Simulate loading configuration before announcing readiness.
    thread::sleep(Duration::from_millis(100));
    let handler = thread::spawn(move || -> io::Result<()> {
        let mut id = [0];
        while pipe.read(&mut id)? != 0 {
            pipe.write_all(&reply(id[0]))?;
        }
        Ok(())
    });
    // Wait separately for the real socket. Until commit, only A may write to it.
    let activation = Activation::receive(PROFILE, Shape::Server, WAIT);
    handler.join().expect("dispatch thread")?;
    let activation = match activation {
        Err(err) if err.kind() == io::ErrorKind::ConnectionAborted => return Ok(()),
        other => other?,
    };
    let Some(Flow::Server(mut endpoint)) = activation.flow else {
        return Err("missing transfer".into());
    };
    let [id] = read(&mut endpoint.stream)?;
    endpoint.stream.write_all(&reply(id))?;
    Ok(())
}

struct Peer {
    client: TcpStream,
    server: TcpStream,
}

impl Peer {
    fn new() -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let client = TcpStream::connect(listener.local_addr()?)?;
        let (server, _) = listener.accept()?;
        for socket in [&client, &server] {
            socket.set_read_timeout(Some(WAIT))?;
            socket.set_write_timeout(Some(WAIT))?;
        }
        Ok(Self { client, server })
    }

    fn exchange(
        &mut self,
        member: &mut Member,
        id: u8,
        candidate: Option<&mut UnixStream>,
    ) -> Result<u32> {
        self.client.write_all(&[id])?;
        self.finish(member.begin()?, id, candidate)
    }

    fn finish(
        &mut self,
        pinned: Request<'_>,
        id: u8,
        candidate: Option<&mut UnixStream>,
    ) -> Result<u32> {
        let [request] = read(&mut self.server)?;
        let (response, build) = match pinned.handler() {
            Handler::Source => (reply(request), 1),
            Handler::Candidate => {
                let pipe = candidate.ok_or("early candidate")?;
                pipe.write_all(&[request])?;
                (read(pipe)?, 2)
            }
        };
        self.server.write_all(&response)?;
        pinned.finish(if response[2] == 0 {
            Outcome::Success
        } else {
            Outcome::Failed
        });
        check(&mut self.client, id, build)
    }
}

fn check(client: &mut TcpStream, id: u8, build: u8) -> Result<u32> {
    let frame: [u8; 7] = read(client)?;
    assert_eq!(&frame[..3], &[id, build, u8::from(id == FAILURE)]);
    println!("request={id} build={build} failed={}", frame[2]);
    Ok(u32::from_be_bytes(frame[3..].try_into()?))
}

fn healthy(control: &mut Coordinator<Role>, id: u64) -> Result<()> {
    thread::sleep(WINDOW);
    assert_eq!(
        control.status(&Operator, id)?.routing.health,
        Health::Healthy
    );
    Ok(())
}

enum Scenario {
    Promote,
    Revoke,
    Peers,
}

fn run(path: &str, directory: &str, key: &str, sig: &str, scenario: Scenario) -> Result<()> {
    let revoke = matches!(scenario, Scenario::Revoke);
    let many = matches!(scenario, Scenario::Peers);
    let public_key = fs::read(key)?.try_into().map_err(|_| "expected raw key")?;
    let signature = fs::read(sig)?
        .try_into()
        .map_err(|_| "expected signature")?;
    let release = Release::describe(SERVICE, PROFILE, 2, &fs::read(path)?);
    let policy = Policy {
        service: SERVICE,
        profile: PROFILE,
        serving: 1,
        last_id: 100,
        public_key,
        max_bytes: 64 << 20,
        limits: Limits {
            window: if many { Duration::from_secs(5) } else { WINDOW },
            min_samples: 1,
            max_error_bps: 0,
            max_latency: WAIT,
        },
    };
    let warming = std::sync::Arc::new(AtomicBool::new(false));
    let signal = warming.clone();
    let approved = AtomicBool::new(true);
    #[cfg(feature = "telemetry")]
    let observer = host::Host::with_capacity("source", if many { 4096 } else { 256 });
    let control = Coordinator::new(policy, directory, move |role: &Role, _, action| {
        if action == Action::Prepare {
            signal.store(true, Ordering::Release);
        }
        if *role != Operator {
            return action == Action::Inspect;
        }
        !revoke || action != Action::Promote || approved.swap(false, Ordering::AcqRel)
    })?;
    #[cfg(feature = "telemetry")]
    let control = control.with_telemetry(&observer.metrics);
    let mut control = control;
    let mut peer = Peer::new()?;
    let first = Plan {
        id: 101,
        release,
        expires: Instant::now() + WAIT,
    };
    assert!(matches!(
        control.upload(&Observer, first, &signature, io::empty()),
        Err(Error::Denied)
    ));
    assert!(matches!(
        control.upload(&Operator, first, &signature, io::empty()),
        Err(Error::Content)
    ));
    control.upload(&Operator, first, &signature, fs::File::open(path)?)?;
    if many {
        return peers::rollback(&mut control, first.id, peer);
    }
    let acceptor = control.acceptor(first.id)?;
    let (mut pipe, mut member) = thread::scope(|scope| -> Result<(UnixStream, Member)> {
        let start = scope.spawn(|| control.prepare(&Operator, first.id, WAIT));
        while !warming.load(Ordering::Acquire) && !start.is_finished() {
            thread::yield_now();
        }
        let mut member = acceptor.register(None)?;
        assert_eq!(peer.exchange(&mut member, 1, None)?, process::id());
        assert!(!start.is_finished(), "the source must answer during warmup");
        Ok((start.join().expect("prepare thread")?, member))
    })?;
    pipe.set_read_timeout(Some(WAIT))?;
    pipe.set_write_timeout(Some(WAIT))?;
    control.advance(&Operator, first.id, 0, &Wave::Canary(50))?;
    assert!(matches!(
        control.advance(&Operator, first.id, 0, &Wave::Canary(50)),
        Err(Error::Stale)
    ));
    let failed = peer.exchange(&mut member, FAILURE, Some(&mut pipe))?;
    assert_ne!(failed, process::id());
    let paused = control.status(&Observer, first.id)?.routing;
    assert_eq!(
        (paused.phase, paused.health),
        (Phase::Paused, Health::ErrorLimit)
    );
    assert!(matches!(
        control.advance(&Operator, first.id, 1, &Wave::BlueGreen),
        Err(Error::Rollout(Refusal::Health(Health::ErrorLimit)))
    ));
    // An existing candidate assignment stays pinned even during a pause.
    peer.client.write_all(&[3])?;
    let pinned = member.begin()?;
    assert_eq!(pinned.handler(), Handler::Candidate);
    control.rollback(&Operator, first.id)?;
    assert_eq!(peer.finish(pinned, 3, Some(&mut pipe))?, failed);
    pipe.shutdown(Shutdown::Write)?;
    // The next A request can stay open while the old B is collected.
    peer.client.write_all(&[4])?;
    let source = member.begin()?;
    assert_eq!(source.handler(), Handler::Source);
    assert_eq!(control.status(&Observer, first.id)?.routing.in_flight, 1);
    assert_eq!(pipe.read(&mut [0])?, 0);
    assert!(matches!(
        control.advance(&Operator, first.id, 1, &Wave::BlueGreen),
        Err(Error::State)
    ));
    assert_eq!(peer.finish(source, 4, None)?, process::id());
    drop((member, pipe, acceptor));

    // A fresh attempt on the same TCP connection. The first child has been reaped.
    let next = Plan {
        id: 103,
        release,
        expires: Instant::now() + WAIT,
    };
    control.upload(&Operator, next, &signature, fs::File::open(path)?)?;
    let mut member = control.register(next.id, None)?;
    let mut pipe = control.prepare(&Operator, next.id, WAIT)?;
    pipe.set_read_timeout(Some(WAIT))?;
    pipe.set_write_timeout(Some(WAIT))?;
    control.advance(
        &Operator,
        next.id,
        0,
        &Wave::Connections([member.id()].into()),
    )?;
    let warm = peer.exchange(&mut member, 5, Some(&mut pipe))?;
    assert_ne!(warm, process::id());
    control.pause(&Operator, next.id)?;
    healthy(&mut control, next.id)?;
    control.advance(&Operator, next.id, 1, &Wave::BlueGreen)?;
    assert_eq!(peer.exchange(&mut member, 6, Some(&mut pipe))?, warm);
    healthy(&mut control, next.id)?;
    pipe.shutdown(Shutdown::Write)?;
    let mut transport = control.upgrade(Connections::handoff());
    transport.stage(Flow::server(peer.server))?;
    if revoke {
        assert!(matches!(
            control.promote(&Operator, next.id, &mut transport, WAIT),
            Err(Error::Denied)
        ));
        assert_eq!(transport.status().owner, Owner::Source);
        assert_eq!(
            control.status(&Observer, next.id)?.routing.phase,
            Phase::RolledBack
        );
        let mut resumed = transport.resume();
        assert_eq!(resumed.len(), 1);
        let mut connection = resumed.pop().expect("original connection");
        let Flow::Server(server) = connection.flow() else {
            return Err("expected server".into());
        };
        peer.client.write_all(&[7])?;
        let request = member.begin()?;
        assert_eq!(request.handler(), Handler::Source);
        let [id] = read(&mut server.stream)?;
        server.stream.write_all(&reply(id))?;
        request.finish(Outcome::Success);
        assert_eq!(check(&mut peer.client, 7, 1)?, process::id());
        connection.finish();
        println!("verified revocation before commit and recovery on the original connection");
        return Ok(());
    }
    control.promote(&Operator, next.id, &mut transport, WAIT)?;
    // A failed readback cannot revive A. Retry only confirmation.
    assert!(control.confirm(&Operator, next.id, Duration::ZERO).is_err());
    assert_eq!(
        control.status(&Observer, next.id)?.owner,
        Owner::Unconfirmed
    );
    assert!(member.begin().is_err());
    assert!(control.rollback(&Operator, next.id).is_err());
    let report = control.confirm(&Operator, next.id, WAIT)?;
    assert_eq!(
        (report.owner, report.handed_off, report.unresolved),
        (Owner::Successor, 1, 0)
    );
    let mut child = control.take_child(next.id)?;
    assert_eq!(child.id(), warm);
    peer.client.write_all(&[7])?;
    assert_eq!(check(&mut peer.client, 7, 2)?, warm);
    assert_eq!(peer.client.read(&mut [0])?, 0);
    assert!(child.wait()?.success());
    let history: Vec<_> = control
        .history(&Observer)
        .into_iter()
        .map(|e| e.change)
        .collect();
    use Change::*;
    assert_eq!(
        history,
        [
            Uploaded, Prepared, Advanced, RolledBack, Uploaded, Prepared, Advanced, Paused,
            Advanced, Sealed, Committed, Confirmed
        ]
    );
    println!("verified rollback, same-process promotion and 7 ordered replies on one connection");
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [mode] if mode == "--live-handoff" => worker(),
        [mode, path] if mode == "--manifest" => {
            let release = Release::describe(SERVICE, PROFILE, 2, &fs::read(path)?);
            Ok(io::stdout().write_all(&release.signing_bytes())?)
        }
        [path, directory, key, sig] => run(path, directory, key, sig, Scenario::Promote),
        [path, directory, key, sig, mode] => {
            let scenario = match mode.as_str() {
                "--revoke" => Scenario::Revoke,
                "--peers" => Scenario::Peers,
                _ => return Err("unknown scenario".into()),
            };
            run(path, directory, key, sig, scenario)
        }
        _ => Err("run scripts/verify-package.sh --managed".into()),
    }
}
