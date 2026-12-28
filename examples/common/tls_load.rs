//! One process in the synthetic shared-worker timing experiment.
//! The supervisor supplies duplicate descriptors on stdin. Each application
//! socket gets a separate grant and a direct worker-to-worker channel.
#![forbid(unsafe_code)]

mod group_plan;
mod tls_fixture;
use live_handoff::telemetry::{Telemetry, TlsOutcome, fast_telemetry::Runtime};
use live_handoff::tls::{
    self, Phase,
    client::{self, Client},
    rustls::{ClientConfig, ServerConfig, pki_types::DnsName},
    server::{self, Server},
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, recvmsg};
use rustix::time::{ClockId, clock_gettime};
use std::collections::VecDeque;
use std::io::{self, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::net::TcpStream;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering::Relaxed},
    mpsc,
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

enum Warm {
    Inbound(server::Preflight),
    Outbound(client::Preflight),
}

enum Owner {
    Inbound(Box<Server>),
    Outbound(Box<Client>),
}

fn error(e: tls::Error) -> io::Error {
    io::Error::other(format!("handoff {e:?}"))
}

impl Profile {
    fn observed(self, slot: Arc<Slot>) -> Self {
        match self {
            Self::Inbound(p) => Self::Inbound(p.with_observer(slot)),
            Self::Outbound(p) => Self::Outbound(p.with_observer(slot)),
        }
    }

    fn preflight(
        &self,
        control: UnixStream,
        config: ServerConfig,
        grant: client::Grant,
    ) -> io::Result<Warm> {
        match self {
            Self::Inbound(p) => p
                .preflight(control, config, grant.connection)
                .map(Warm::Inbound),
            Self::Outbound(p) => p.preflight(control, config, grant).map(Warm::Outbound),
        }
        .map_err(error)
    }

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
    slow: Option<(&Slot, Option<&mut UnixStream>)>,
) -> io::Result<bool> {
    let request = read::<8>(stream)?;
    if u64::from_be_bytes(request) == STOP {
        close(stream);
        stream.flush()?;
        return Ok(false);
    }
    let probe = if let Some((probe, barrier)) = slow {
        probe.slow_start.store(stamp(), Relaxed);
        if let Some(control) = barrier {
            // The supervisor releases this request only after observing a
            // different group's successor answer on every original socket.
            control.write_all(b"H")?;
            if read::<1>(control)? != *b"R" {
                return Err(invalid());
            }
        } else {
            thread::sleep(Duration::from_millis(250));
        }
        Some(probe)
    } else {
        None
    };
    let mut response = [0; 9];
    response[..8].copy_from_slice(&request);
    let version: u8 = env!("CARGO_PKG_VERSION_MAJOR")
        .parse()
        .map_err(|_| invalid())?;
    response[8] = version | if after { 128 } else { 0 };
    stream.write_all(&response)?;
    stream.flush()?;
    if let Some(probe) = probe {
        probe.slow_end.store(stamp(), Relaxed);
    }
    Ok(true)
}

impl Owner {
    fn reply(
        &mut self,
        after: bool,
        slow: Option<(&Slot, Option<&mut UnixStream>)>,
    ) -> io::Result<bool> {
        match self {
            Self::Inbound(s) => exchange(s.as_mut(), Server::send_close_notify, after, slow),
            Self::Outbound(c) => exchange(c.as_mut(), Client::send_close_notify, after, slow),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Inbound(s) => s.flush(),
            Self::Outbound(c) => c.flush(),
        }
    }

    fn transfer(self, warm: Warm, rollback: bool) -> io::Result<Option<Self>> {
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
        match (self, warm) {
            (Self::Inbound(s), Warm::Inbound(w)) => {
                Ok(decide(s.prepare_with(w), rollback)?.map(Self::Inbound))
            }
            (Self::Outbound(c), Warm::Outbound(w)) => {
                Ok(decide(c.prepare_with(w), rollback)?.map(Self::Outbound))
            }
            _ => Err(invalid()),
        }
    }
}

// Both workers and the supervisor share this Linux monotonic clock. Stamps
// stay in the private test report, outside the transfer and label sets.
fn stamp() -> u64 {
    let now = clock_gettime(ClockId::Monotonic);
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

struct Slot {
    metrics: Telemetry,
    times: Times,
}

#[derive(Default)]
struct Times {
    warming: AtomicU64,
    warmed: AtomicU64,
    live_replies: AtomicU64,
    parked: AtomicU64,
    decided: AtomicU64,
    ready: AtomicU64,
    exit_ns: AtomicU64,
    activate_ns: AtomicU64,
    slow_start: AtomicU64,
    slow_end: AtomicU64,
    during_slow: AtomicU64,
    resumed_during_slow: AtomicU64,
}

impl std::ops::Deref for Slot {
    type Target = Times;
    fn deref(&self) -> &Times {
        &self.times
    }
}

impl tls::Observer for Slot {
    fn observe(&self, endpoint: tls::Endpoint, phase: Phase, success: bool, elapsed: Duration) {
        self.metrics.observe(endpoint, phase, success, elapsed);
        match phase {
            Phase::WaitForExit => self.exit_ns.store(elapsed.as_nanos() as u64, Relaxed),
            Phase::Activate => self.activate_ns.store(elapsed.as_nanos() as u64, Relaxed),
            Phase::Commit | Phase::Rollback if success => self.decided.store(stamp(), Relaxed),
            _ => {}
        }
    }

    fn observe_setup(
        &self,
        endpoint: tls::Endpoint,
        step: tls::Setup,
        success: bool,
        elapsed: Duration,
    ) {
        self.metrics.observe_setup(endpoint, step, success, elapsed);
    }
}

impl Slot {
    fn report(&self, output: &mut Vec<u8>) {
        // Same order as the timing supervisor's FIELDS.
        for value in [
            &self.warming,
            &self.warmed,
            &self.live_replies,
            &self.parked,
            &self.decided,
            &self.ready,
            &self.exit_ns,
            &self.activate_ns,
            &self.slow_start,
            &self.slow_end,
            &self.during_slow,
            &self.resumed_during_slow,
        ] {
            output.extend_from_slice(&value.load(Relaxed).to_be_bytes());
        }
    }
}

fn join<T>(worker: thread::ScopedJoinHandle<'_, io::Result<T>>) -> io::Result<T> {
    worker
        .join()
        .map_err(|_| io::Error::other("worker panicked"))?
}

// Park only when a transfer lane is free. The dispatcher never joins a
// sibling before accepting a recovered or activated endpoint.
enum Event {
    Park(usize, mpsc::SyncSender<Owner>),
    Register(usize, Owner),
}

struct Service {
    slots: Vec<Arc<Slot>>,
    owners: Vec<Option<Owner>>,
    // For readiness polling only, never application I/O. A duplicate is
    // excluded from polling until that worker actually holds the owner.
    sockets: Vec<TcpStream>,
    cursor: usize,
}

impl Service {
    fn tick(&mut self) -> io::Result<()> {
        // Only a transitioning group polls. Give the control queue a turn
        // even when no peer has sent its next request yet.
        let n = self.owners.len();
        let indices = (0..n)
            .map(|i| (i + self.cursor) % n)
            .filter(|&i| self.owners[i].is_some())
            .collect::<Vec<_>>();
        let mut fds = indices
            .iter()
            .map(|&i| PollFd::new(&self.sockets[i], PollFlags::IN))
            .collect::<Vec<_>>();
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 100_000,
        };
        if poll(&mut fds, Some(&timeout))? == 0 {
            return Ok(());
        }
        let pos = fds
            .iter()
            .position(|fd| !fd.revents().is_empty())
            .ok_or_else(invalid)?;
        let index = indices[pos];
        let owner = self.owners[index].as_mut().ok_or_else(invalid)?;
        let slot = &self.slots[index];
        let resumed = slot.ready.load(Relaxed) != 0;
        if !owner.reply(resumed, None)? {
            if !resumed {
                return Err(invalid());
            }
            // The peer can finish before the last sender thread unwinds.
            self.owners[index] = None;
            return Ok(());
        }
        if slot.warming.load(Relaxed) != 0 && slot.warmed.load(Relaxed) == 0 {
            slot.live_replies.fetch_add(1, Relaxed);
        }
        let probe = &self.slots[n - 1];
        if probe.slow_start.load(Relaxed) != 0 && probe.slow_end.load(Relaxed) == 0 {
            slot.during_slow.fetch_add(1, Relaxed);
            if resumed {
                slot.resumed_during_slow.fetch_add(1, Relaxed);
            }
        }
        self.cursor = (index + 1) % n;
        Ok(())
    }

    fn dispatch(&mut self, queue: mpsc::Receiver<Event>) -> io::Result<()> {
        loop {
            let event = if self.owners.iter().all(Option::is_none) {
                match queue.recv() {
                    Ok(event) => event,
                    Err(_) => return Ok(()),
                }
            } else {
                match queue.try_recv() {
                    Ok(event) => event,
                    Err(mpsc::TryRecvError::Empty) => {
                        self.tick()?;
                        continue;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                }
            };
            match event {
                Event::Park(i, lane) => {
                    self.slots[i].parked.store(stamp(), Relaxed);
                    let owner = self.owners[i].take().ok_or_else(invalid)?;
                    lane.send(owner).map_err(|_| invalid())?;
                }
                Event::Register(i, owner) => {
                    if self.owners[i].replace(owner).is_some() {
                        return Err(invalid());
                    }
                    self.slots[i].ready.store(stamp(), Relaxed);
                }
            }
        }
    }

    fn finish(&mut self, after: bool) -> io::Result<()> {
        let mut queue = self
            .owners
            .iter_mut()
            .filter_map(Option::take)
            .collect::<VecDeque<_>>();
        while let Some(mut owner) = queue.pop_front() {
            if owner.reply(after, None)? {
                queue.push_back(owner);
            }
        }
        Ok(())
    }
}

// Warm at most four channels at once. Keep answering on the same sockets
// until every member of the process is ready for the short exit window.
fn warm(
    service: &mut Service,
    profile: Profile,
    config: ServerConfig,
    controls: Vec<(UnixStream, client::Grant)>,
) -> io::Result<Vec<Vec<(usize, Warm)>>> {
    let mut lanes = (0..LANES.min(controls.len()))
        .map(|_| Vec::new())
        .collect::<Vec<_>>();
    for (i, (stream, grant)) in controls.into_iter().enumerate() {
        lanes[i % LANES].push((i, stream, grant, service.slots[i].clone()));
    }
    thread::scope(|scope| {
        let mut workers = Vec::new();
        for lane in lanes {
            let (profile, config) = (profile.clone(), config.clone());
            workers.push(thread::Builder::new().spawn_scoped(scope, move || {
                let mut hot = Vec::new();
                for (i, stream, grant, slot) in lane {
                    let p = profile.clone().observed(slot.clone());
                    slot.warming.store(stamp(), Relaxed);
                    let channel = p.preflight(stream, config.clone(), grant)?;
                    slot.warmed.store(stamp(), Relaxed);
                    hot.push((i, channel));
                }
                Ok(hot)
            })?);
        }
        while workers.iter().any(|w| !w.is_finished()) {
            service.tick()?;
        }
        workers.into_iter().map(join).collect()
    })
}

fn offer(
    host: &mut UnixStream,
    service: &mut Service,
    controls: Vec<UnixStream>,
    profile: Profile,
    mode: &str,
) -> Result<()> {
    let config = server_config("control", "source")?;
    host.write_all(b"Y")?;
    if mode == "baseline" {
        return Ok(service.finish(false)?);
    }
    host.set_nonblocking(true)?;
    loop {
        for owner in &mut service.owners {
            if !owner.as_mut().ok_or_else(invalid)?.reply(false, None)? {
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
    let controls = controls
        .into_iter()
        .map(|stream| Ok((stream, approved(host)?)))
        .collect::<io::Result<Vec<_>>>()?;
    let mut lanes = warm(service, profile, config, controls)?;
    let rollback = matches!(mode, "rollback" | "slow-rollback" | "held-rollback");
    thread::scope(|scope| {
        let mut workers = Vec::new();
        let (tx, rx) = mpsc::channel();
        if matches!(mode, "slow" | "slow-rollback" | "held" | "held-rollback") {
            let last = service.slots.len() - 1;
            let mut owner = service.owners[last].take().ok_or_else(invalid)?;
            let slot = service.slots[last].clone();
            let mut barrier = if mode.starts_with("held") {
                let control = host.try_clone()?;
                control.set_read_timeout(Some(TIMEOUT))?;
                Some(control)
            } else {
                None
            };
            let delayed = thread::Builder::new().spawn_scoped(scope, move || {
                if !owner.reply(false, Some((&slot, barrier.as_mut())))? {
                    return Err(invalid());
                }
                Ok(owner)
            })?;
            if rollback {
                // A can resume all other owners even while this request is open.
                let (i, control) = lanes[last % LANES].pop().ok_or_else(invalid)?;
                let slot = service.slots[i].clone();
                let tx = tx.clone();
                workers.push(thread::Builder::new().spawn_scoped(scope, move || {
                    let owner = join(delayed)?;
                    slot.parked.store(stamp(), Relaxed);
                    let resumed = owner.transfer(control, true)?.ok_or_else(invalid)?;
                    tx.send(Event::Register(i, resumed)).map_err(|_| invalid())
                })?);
            } else {
                // B requires process exit, so keep siblings serving on A.
                while !delayed.is_finished() {
                    service.tick()?;
                }
                service.owners[last] = Some(join(delayed)?);
            }
        }
        for lane in lanes {
            let tx = tx.clone();
            workers.push(thread::Builder::new().spawn_scoped(scope, move || {
                for (i, control) in lane {
                    let (send, recv) = mpsc::sync_channel(1);
                    tx.send(Event::Park(i, send)).map_err(|_| invalid())?;
                    let owner = recv.recv().map_err(|_| invalid())?;
                    if let Some(owner) = owner.transfer(control, rollback)? {
                        tx.send(Event::Register(i, owner)).map_err(|_| invalid())?;
                    }
                }
                Ok(())
            })?);
        }
        drop(tx);
        service.dispatch(rx)?;
        workers.into_iter().try_for_each(join)
    })?;
    Ok(service.finish(true)?)
}

fn receive(
    host: &mut UnixStream,
    service: &mut Service,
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
    let rollback = matches!(mode, "rollback" | "slow-rollback" | "held-rollback");
    thread::scope(|scope| {
        // Each blocking receive has its own waiter until source exit.
        let (tx, rx) = mpsc::channel();
        let mut workers = Vec::new();
        for (i, (socket, control)) in members.into_iter().enumerate() {
            let grant = approved(host)?;
            let profile = profile.clone().observed(service.slots[i].clone());
            let (config, peer, tx) = (config.clone(), &peer, tx.clone());
            workers.push(thread::Builder::new().spawn_scoped(
                scope,
                move || match profile.receive(socket, control, config, grant, peer.as_ref()) {
                    Err(tls::Error::Channel) if rollback => Ok(()),
                    Err(e) => Err(error(e)),
                    Ok(mut owner) if !rollback => {
                        owner.flush()?;
                        tx.send(Event::Register(i, owner)).map_err(|_| invalid())
                    }
                    Ok(_) => Err(invalid()),
                },
            )?);
        }
        drop(tx);
        service.dispatch(rx)?;
        workers.into_iter().try_for_each(join)
    })?;
    Ok(service.finish(true)?)
}

fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("schedule") {
        let [count, limit]: [String; 2] = std::env::args()
            .skip(2)
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| invalid())?;
        return group_plan::run(count.parse()?, limit.parse()?);
    }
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
    let metrics = Telemetry::register(&runtime);
    let mut service = Service {
        slots: (0..count)
            .map(|_| {
                Arc::new(Slot {
                    metrics: metrics.clone(),
                    times: Times::default(),
                })
            })
            .collect(),
        owners: (0..count).map(|_| None).collect(),
        sockets: Vec::new(),
        cursor: 0,
    };
    let policy = read::<32>(&mut host)?;
    let name = DnsName::try_from("localhost")?;
    let (profile, endpoint) = match role.as_str() {
        "server" => (
            Profile::Inbound(
                server::Profile::new(server_config("app", "server")?, name, policy)
                    .map_err(error)?,
            ),
            tls::Endpoint::Server,
        ),
        "client" => (
            Profile::Outbound(
                client::Profile::new(client_config("app", "client")?, name, policy)
                    .map_err(error)?,
            ),
            tls::Endpoint::Client,
        ),
        _ => return Err(invalid().into()),
    };
    let source = side == "source";
    if source {
        let listener = UnixListener::bind(&address)?;
        host.write_all(b"L")?;
        let mut controls = Vec::new();
        for i in 0..count {
            let socket = application_socket(&host)?;
            service.sockets.push(socket.try_clone()?);
            let mut owner = profile
                .clone()
                .observed(service.slots[i].clone())
                .enroll(socket)?;
            controls.push(listener.accept()?.0);
            if !owner.reply(false, None)? {
                return Err(invalid().into());
            }
            service.owners[i] = Some(owner);
        }
        drop(listener);
        std::fs::remove_file(&address)?;
        offer(&mut host, &mut service, controls, profile, &mode)?;
    } else {
        let mut members = Vec::new();
        for _ in 0..count {
            let socket = application_socket(&host)?;
            service.sockets.push(socket.try_clone()?);
            members.push((socket, UnixStream::connect(&address)?));
        }
        receive(&mut host, &mut service, members, profile, &mode)?;
    }
    if mode != "baseline" {
        let mut report = Vec::new();
        for slot in &service.slots {
            slot.report(&mut report);
        }
        host.write_all(&report)?;
        // The supervisor joins stamps only after the measurement window.
        // An exiting source never waits for this reconciliation.
        let rollback = matches!(
            mode.as_str(),
            "rollback" | "slow-rollback" | "held-rollback"
        );
        if source == rollback {
            let result = if rollback {
                TlsOutcome::RolledBack
            } else {
                TlsOutcome::Promoted
            };
            for _ in 0..count {
                let ns = u64::from_be_bytes(read(&mut host)?);
                metrics.record_tls_outcome(endpoint, result, Duration::from_nanos(ns));
            }
            let cleanup = u64::from_be_bytes(read(&mut host)?);
            metrics.record_tls_cleanup(endpoint, true, Duration::from_nanos(cleanup));
        }
    }
    let mut output = String::new();
    metrics.export_prometheus(&mut output);
    print!("{output}");
    Ok(())
}
