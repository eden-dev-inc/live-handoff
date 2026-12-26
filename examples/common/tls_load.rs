//! One process in the synthetic shared-worker timing experiment.
//! The supervisor supplies duplicate descriptors on stdin. Each application
//! socket gets a separate grant and a direct worker-to-worker channel.
#![forbid(unsafe_code)]

mod tls_fixture;
use live_handoff::telemetry::{Telemetry, fast_telemetry::Runtime};
use live_handoff::tls::{
    self, Phase,
    client::{self, Client},
    rustls::{ClientConfig, ServerConfig, pki_types::DnsName},
    server::{self, Server},
};
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, recvmsg};
use std::collections::VecDeque;
use std::io::{self, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::net::TcpStream;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use std::thread;
use std::time::Duration;
use tls_fixture::{Result, TIMEOUT, approved, certificate, client_config, read, server_config};

const LANES: usize = 4;
const STOP: u64 = u64::MAX;

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn application_socket(host: &UnixStream) -> io::Result<TcpStream> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut data = [0];
    let message = recvmsg(
        host,
        &mut [IoSliceMut::new(&mut data)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    if message.bytes != 1
        || data != [b'F']
        || message
            .flags
            .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
    {
        return Err(invalid());
    }
    let mut items = control.drain();
    let Some(RecvAncillaryMessage::ScmRights(mut rights)) = items.next() else {
        return Err(invalid());
    };
    let socket = TcpStream::from(rights.next().ok_or_else(invalid)?);
    if rights.next().is_some() || items.next().is_some() {
        return Err(invalid());
    }
    // Earlier groups can be idle while the supervisor opens thousands of
    // independent connections. Grant deadlines still start at the command.
    socket.set_read_timeout(Some(Duration::from_secs(180)))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    Ok(socket)
}

#[derive(Clone)]
enum Profile {
    Inbound(server::Profile),
    Outbound(client::Profile),
}

enum Owner {
    Inbound(Box<Server>),
    Outbound(Box<Client>),
}

fn error(e: tls::Error) -> io::Error {
    io::Error::other(format!("handoff {e:?}"))
}

impl Profile {
    fn enroll(self, socket: TcpStream) -> io::Result<Owner> {
        Ok(match self {
            Self::Inbound(p) => Owner::Inbound(Box::new(Server::new(p, socket).map_err(error)?)),
            Self::Outbound(p) => Owner::Outbound(Box::new(Client::new(p, socket).map_err(error)?)),
        })
    }

    fn receive(
        self,
        socket: TcpStream,
        control: UnixStream,
        config: ClientConfig,
        grant: client::Grant,
        peer: &[u8],
    ) -> std::result::Result<Owner, tls::Error> {
        let name = "localhost".try_into().map_err(|_| tls::Error::Profile)?;
        let authorize = |chain: &[tls::rustls::pki_types::CertificateDer<'static>]| {
            chain.first().is_some_and(|leaf| leaf.as_ref() == peer)
        };
        Ok(match self {
            Self::Inbound(p) => Owner::Inbound(Box::new(Server::receive(
                p,
                socket,
                control,
                config,
                name,
                grant.connection,
                authorize,
            )?)),
            Self::Outbound(p) => Owner::Outbound(Box::new(Client::receive(
                p, socket, control, config, name, grant, authorize,
            )?)),
        })
    }
}

// One outstanding request per socket. The version tag in each reply comes
// from the running binary. Its high bit marks the first post-decision window.
fn exchange<T: Read + Write>(
    stream: &mut T,
    close: fn(&mut T),
    after: bool,
    slow: Option<&Timings>,
) -> io::Result<bool> {
    let request = read::<8>(stream)?;
    if u64::from_be_bytes(request) == STOP {
        close(stream);
        stream.flush()?;
        return Ok(false);
    }
    if let Some(probe) = slow {
        thread::sleep(Duration::from_millis(250));
        probe
            .before_slow_reply
            .store(probe.commits.load(Relaxed), Relaxed);
    }
    let mut response = [0; 9];
    response[..8].copy_from_slice(&request);
    let version: u8 = env!("CARGO_PKG_VERSION_MAJOR")
        .parse()
        .map_err(|_| invalid())?;
    response[8] = version | if after { 128 } else { 0 };
    stream.write_all(&response)?;
    stream.flush()?;
    Ok(true)
}

impl Owner {
    fn reply(&mut self, after: bool, slow: Option<&Timings>) -> io::Result<bool> {
        match self {
            Self::Inbound(s) => exchange(s.as_mut(), Server::send_close_notify, after, slow),
            Self::Outbound(c) => exchange(c.as_mut(), Client::send_close_notify, after, slow),
        }
    }

    fn transfer(
        self,
        channel: UnixStream,
        config: ServerConfig,
        grant: client::Grant,
        rollback: bool,
    ) -> io::Result<Option<Self>> {
        fn decide<T>(
            ready: std::result::Result<tls::Prepared<T>, tls::Refused<T>>,
            rollback: bool,
        ) -> io::Result<Option<Box<T>>> {
            let ready = ready.map_err(|e| error(e.reason))?;
            if rollback {
                Ok(Some(Box::new(ready.rollback())))
            } else {
                ready.commit().map_err(error)?;
                Ok(None)
            }
        }
        match self {
            Self::Inbound(s) => Ok(
                decide(s.prepare(channel, config, grant.connection), rollback)?.map(Self::Inbound),
            ),
            Self::Outbound(c) => {
                Ok(decide(c.prepare(channel, config, grant), rollback)?.map(Self::Outbound))
            }
        }
    }
}

struct Timings {
    metrics: Telemetry,
    max_exit_ns: AtomicU64,
    commits: AtomicU64,
    before_slow_reply: AtomicU64,
}

impl tls::Observer for Timings {
    fn observe(&self, endpoint: tls::Endpoint, phase: Phase, success: bool, elapsed: Duration) {
        self.metrics.observe(endpoint, phase, success, elapsed);
        match phase {
            Phase::WaitForExit => {
                self.max_exit_ns
                    .fetch_max(elapsed.as_nanos() as u64, Relaxed);
            }
            Phase::Commit if success => {
                self.commits.fetch_add(1, Relaxed);
            }
            _ => {}
        }
    }
}

// Steady service is round-robin within a worker. Only the next group to
// transfer needs extra threads. The original owner exits after all its commits.
fn finish(owners: Vec<Owner>, after: bool) -> io::Result<()> {
    let mut queue = VecDeque::from(owners);
    while let Some(mut owner) = queue.pop_front() {
        if owner.reply(after, None)? {
            queue.push_back(owner);
        }
    }
    Ok(())
}

fn join<T>(worker: thread::ScopedJoinHandle<'_, io::Result<T>>) -> io::Result<T> {
    worker
        .join()
        .map_err(|_| io::Error::other("worker panicked"))?
}

// Process a final application request on each socket before preparing it.
// The separate slow probe delays just the last request on one lane.
fn offer(
    host: &mut UnixStream,
    mut members: Vec<(Owner, UnixStream)>,
    mode: &str,
    timings: &Timings,
) -> Result<()> {
    let config = server_config("control", "source")?;
    host.write_all(b"Y")?;
    if mode == "baseline" {
        return Ok(finish(
            members.into_iter().map(|pair| pair.0).collect(),
            false,
        )?);
    }
    host.set_nonblocking(true)?;
    loop {
        for (owner, _) in &mut members {
            if !owner.reply(false, None)? {
                return Err(invalid().into());
            }
        }
        match read::<1>(host) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Ok([b'G']) => break,
            _ => return Err(invalid().into()),
        }
    }
    host.set_nonblocking(false)?;
    let count = members.len();
    let mut lanes = (0..LANES.min(count))
        .map(|_| Vec::new())
        .collect::<Vec<_>>();
    for (idx, (owner, channel)) in members.into_iter().enumerate() {
        let grant = approved(host)?;
        lanes[idx % LANES].push((idx, owner, channel, grant));
    }
    let mut resumed = thread::scope(|scope| {
        let mut workers = Vec::new();
        for lane in lanes {
            let config = config.clone();
            workers.push(thread::Builder::new().spawn_scoped(scope, move || {
                let mut keep = Vec::new();
                for (idx, mut owner, channel, grant) in lane {
                    let slow = (mode == "slow" && idx + 1 == count).then_some(timings);
                    if !owner.reply(false, slow)? {
                        return Err(invalid());
                    }
                    if let Some(mut owner) =
                        owner.transfer(channel, config.clone(), grant, mode == "rollback")?
                    {
                        if !owner.reply(true, None)? {
                            return Err(invalid());
                        }
                        keep.push((idx, owner));
                    }
                }
                Ok(keep)
            })?);
        }
        let mut active = Vec::new();
        for task in workers {
            active.extend(join(task)?);
        }
        io::Result::Ok(active)
    })?;
    resumed.sort_by_key(|(idx, _)| *idx);
    Ok(finish(
        resumed.into_iter().map(|pair| pair.1).collect(),
        true,
    )?)
}

fn receive(
    host: &mut UnixStream,
    members: Vec<(TcpStream, UnixStream)>,
    profile: Profile,
    mode: &str,
) -> Result<()> {
    let config = client_config("control", "successor")?;
    let peer = certificate(if matches!(profile, Profile::Inbound(_)) {
        "client"
    } else {
        "server"
    })?;
    host.write_all(b"Y")?;
    if mode == "baseline" {
        return Ok(());
    }
    if read::<1>(host)? != *b"G" {
        return Err(invalid().into());
    }
    // Each blocking receive needs a live waiter until the shared source exits.
    // Answer the first request on that socket as soon as its own check passes.
    let active = thread::scope(|scope| {
        let mut workers = Vec::new();
        for (socket, control) in members {
            let grant = approved(host)?;
            let (profile, config, peer) = (profile.clone(), config.clone(), &peer);
            workers.push(thread::Builder::new().spawn_scoped(
                scope,
                move || match profile.receive(socket, control, config, grant, peer.as_ref()) {
                    Err(tls::Error::Channel) if mode == "rollback" => Ok(None),
                    Err(e) => Err(error(e)),
                    Ok(mut owner) if mode != "rollback" => {
                        if !owner.reply(true, None)? {
                            return Err(invalid());
                        }
                        Ok(Some(owner))
                    }
                    Ok(_) => Err(invalid()),
                },
            )?);
        }
        let mut active = Vec::new();
        for task in workers {
            if let Some(owner) = join(task)? {
                active.push(owner);
            }
        }
        io::Result::Ok(active)
    })?;
    Ok(finish(active, true)?)
}

fn main() -> Result<()> {
    let [role, side, mode, group, size]: [String; 5] = std::env::args()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "run through the timing supervisor")?;
    let count = size.parse::<usize>()?;
    if !(1..=128).contains(&count) {
        return Err(invalid().into());
    }
    let address = format!("transfer-{}.sock", group.parse::<usize>()?);
    let mut host = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let runtime = Runtime::new(Default::default());
    let timings = Arc::new(Timings {
        metrics: Telemetry::register(&runtime),
        max_exit_ns: AtomicU64::new(0),
        commits: AtomicU64::new(0),
        before_slow_reply: AtomicU64::new(0),
    });
    // The timing supervisor uses the same fixed synthetic application policy
    // for every endpoint. It still grants each operation independently.
    let policy = read::<32>(&mut host)?;
    let name = DnsName::try_from("localhost")?;
    let profile = match role.as_str() {
        "server" => Profile::Inbound(
            server::Profile::new(server_config("app", "server")?, name, policy)
                .map_err(error)?
                .with_observer(timings.clone()),
        ),
        "client" => Profile::Outbound(
            client::Profile::new(client_config("app", "client")?, name, policy)
                .map_err(error)?
                .with_observer(timings.clone()),
        ),
        _ => return Err(invalid().into()),
    };
    if side == "source" {
        let listener = UnixListener::bind(&address)?;
        host.write_all(b"L")?;
        let mut members = Vec::new();
        for _ in 0..count {
            let mut owner = profile.clone().enroll(application_socket(&host)?)?;
            let (control, _) = listener.accept()?;
            if !owner.reply(false, None)? {
                return Err(invalid().into());
            }
            members.push((owner, control));
        }
        drop(listener);
        std::fs::remove_file(&address)?;
        offer(&mut host, members, &mode, &timings)?;
    } else {
        let mut members = Vec::new();
        for _ in 0..count {
            let socket = application_socket(&host)?;
            members.push((socket, UnixStream::connect(&address)?));
        }
        receive(&mut host, members, profile, &mode)?;
    }
    let mut output = String::new();
    timings.metrics.export_prometheus(&mut output);
    println!(
        "# exit_max_ns {} commits_before_slow_reply {}",
        timings.max_exit_ns.load(Relaxed),
        timings.before_slow_reply.load(Relaxed)
    );
    print!("{output}");
    Ok(())
}
