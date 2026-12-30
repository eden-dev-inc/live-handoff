//! Roll independently owned IPv4 TCP workers under one stable listener.
//!
//! Call [`Supervisor::new`] once. Run [`Acceptor::accept`] on a separate
//! thread or reactor. [Start](Supervisor::start) at least two workers, each
//! running [`Worker::join`] after initialization. [Prepare](Supervisor::prepare)
//! one replacement while every source serves, then [apply](Supervisor::apply)
//! at a safe point. Only that slot stops taking new clients during transfer.
//! Use fresh IDs for a return deployment, even when reusing an older binary.
//!
//! Use trusted direct children with exclusive stdin, no inherited service
//! descriptors, no subprocesses holding sockets and no competing child reaper.
//! The host supplies approved commands, authorization and healthy worker policy.
//! The supervisor is in memory. On controller loss stop the entire pool before
//! starting another one. Never replay ambiguous work. For TLS, use the
//! separate authenticated TLS transfer protocol instead of raw descriptors.

mod accept;
mod cpu;
mod custody;
mod process;
mod worker;

pub use accept::Acceptor;
pub use worker::{Update, Worker};

use crate::flow::invalid;
use crate::observe::{Observer, Step};
use crate::wire::{self, Channel, deadline};
use crate::{Endpoint, Flow, Operation, Owner, Shape};
use accept::Routes;
use custody::Route;
use process::Process;
use std::io;
use std::net::TcpListener;
use std::process::Command;
use std::time::{Duration, Instant};

// Separate offer and final acknowledgement distinguish this long-lived
// channel from a one-shot Upgrade, whose ACTIVE receipt is peeked.
const WARM: u8 = 9;
const PARK: u8 = 10;
const RETIRE: u8 = 11;
const RESUMED: u8 = 12;
const SERVING: u8 = 13;

fn endpoint(channel: &Channel, op: Operation, end: Instant) -> io::Result<Endpoint> {
    match channel.receive(op, Shape::Server, end)? {
        (None, Some(Flow::Server(client))) => Ok(client),
        _ => Err(invalid("expected one server socket")),
    }
}

/// Exact identity of one attempt. Both processes also have their own private
/// channel. A ticket is a correlation value, never an authorization credential.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket {
    /// Zero-based, stable worker slot.
    pub slot: usize,
    /// Currently serving generation.
    pub source: Operation,
    /// Proposed generation.
    pub successor: Operation,
    /// Process launched for the original generation.
    pub source_pid: u32,
    /// Process launched for the new generation.
    pub successor_pid: u32,
}

/// How far the sole outstanding transfer has progressed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    /// Both processes initialized. The source still serves all traffic.
    Ready,
    /// Source paused and replacement staged. Abort is still possible.
    Parked,
    /// Source paused but replacement failed to stage. Only abort or stop.
    Refused,
    /// Source was told to exit. Never restore it after this point.
    Released,
    /// Activation was sent once. Only confirm that same successor or stop.
    Unconfirmed,
    /// A partial exchange cannot safely resume. Stop both participants.
    Fenced,
}

struct Pending {
    ticket: Ticket,
    next: Process,
    phase: Phase,
    end: Instant,
}

/// A pool with one outstanding replacement. The controller never forwards
/// application bytes. Drop stops and reaps its children, including a standby.
pub struct Supervisor {
    profile: u64,
    last: u64,
    workers: Vec<Option<Process>>,
    routes: Routes,
    pending: Option<Pending>,
    pub(crate) observer: Observer,
}

impl Supervisor {
    /// Keep one IPv4 listener across every change. Use a nonzero compatibility
    /// profile shared by all builds. The returned acceptor owns the listener.
    pub fn new(listener: TcpListener, profile: u64) -> io::Result<(Self, Acceptor)> {
        if profile == 0 || !listener.local_addr()?.is_ipv4() {
            return Err(invalid("expected IPv4 and a nonzero profile"));
        }
        let routes = Routes::default();
        let acceptor = Acceptor {
            listener,
            routes: routes.clone(),
            next: 0,
            pending: None,
        };
        Ok((
            Self {
                profile,
                last: 0,
                workers: Vec::new(),
                routes,
                pending: None,
                observer: Observer::default(),
            },
            acceptor,
        ))
    }

    /// Inspect the pending attempt without changing its outcome.
    pub fn pending(&self) -> Option<(Ticket, Phase)> {
        self.pending.as_ref().map(|p| (p.ticket, p.phase))
    }

    /// Return the installed generation and PID. During a transfer the old
    /// entry remains installed until confirmation. Check [`Self::pending`] too.
    pub fn installed(&self, slot: usize) -> Option<(Operation, u32)> {
        self.workers
            .get(slot)?
            .as_ref()
            .map(|p| (p.generation, p.pid()))
    }

    fn reserve(&mut self, id: u64) -> io::Result<Operation> {
        if id <= self.last || self.pending.is_some() {
            return Err(invalid("stale worker ID or outstanding replacement"));
        }
        self.last = id;
        Ok(Operation {
            id,
            profile: self.profile,
        })
    }

    fn check(&self, ticket: Ticket) -> io::Result<&Pending> {
        self.pending
            .as_ref()
            .filter(|p| p.ticket == ticket)
            .ok_or_else(|| invalid("wrong worker transfer"))
    }

    fn publish(&self, slot: usize) {
        let process = self.workers[slot].as_ref().expect("installed worker");
        let mut routes = self.routes.lock().expect("admission lock");
        routes.resize_with(self.workers.len(), || None);
        routes[slot] = Some((process.generation, process.channel.clone()));
    }

    /// Launch a trusted build in the first vacant slot. IDs strictly increase
    /// across the entire pool, including failed launches and cold replacements.
    pub fn start(&mut self, id: u64, command: Command, budget: Duration) -> io::Result<usize> {
        self.observer.clone().measure(Step::PoolStart, || {
            let end = deadline(budget)?;
            let op = self.reserve(id)?;
            let mut worker = Process::launch(op, command, end)?;
            worker.staged(end)?;
            worker.channel.send(op, wire::COMMIT, end)?;
            worker.confirm(end)?;
            let slot = self
                .workers
                .iter()
                .position(Option::is_none)
                .unwrap_or(self.workers.len());
            if slot == self.workers.len() {
                self.workers.push(None);
            }
            self.workers[slot] = Some(worker);
            self.publish(slot);
            Ok(slot)
        })
    }

    /// Warm a trusted replacement under live traffic. Run on the controller
    /// thread. The original budget includes all waits through activation.
    pub fn prepare(
        &mut self,
        slot: usize,
        id: u64,
        command: Command,
        budget: Duration,
    ) -> io::Result<Ticket> {
        self.observer.clone().measure(Step::PoolPrepare, || {
            let end = deadline(budget)?;
            let (source, source_pid) = self
                .installed(slot)
                .ok_or_else(|| invalid("missing worker"))?;
            let successor = self.reserve(id)?;
            let next = Process::launch(successor, command, end)?;
            let ticket = Ticket {
                slot,
                source,
                source_pid,
                successor,
                successor_pid: next.pid(),
            };
            self.pending = Some(Pending {
                ticket,
                next,
                phase: Phase::Ready,
                end,
            });
            Ok(ticket)
        })
    }

    /// Seal just this slot and transfer dormant descriptors and byte progress
    /// at the source worker's next safe point. Returns the number staged.
    /// Check [`Self::pending`] after any error.
    pub fn park(&mut self, ticket: Ticket) -> io::Result<usize> {
        self.observer.clone().measure(Step::PoolPark, || {
            if self.check(ticket)?.phase != Phase::Ready {
                return Err(invalid("worker is not ready to park"));
            }
            let pending = self.pending.as_mut().expect("checked ticket");
            let end = pending.end;
            pending.next.alive()?;
            for (index, peer) in self.workers.iter_mut().enumerate() {
                if index != ticket.slot
                    && let Some(peer) = peer
                    && peer.alive().is_err()
                {
                    self.routes.lock().expect("admission lock")[index] = None;
                }
            }
            let worker = self.workers[ticket.slot]
                .as_mut()
                .expect("installed worker");
            worker.alive()?;
            wire::remaining(end)?;
            {
                let mut routes = self.routes.lock().expect("admission lock");
                if !routes
                    .iter()
                    .enumerate()
                    .any(|(i, r)| i != ticket.slot && r.is_some())
                {
                    return Err(invalid("need another accepting worker"));
                }
                routes[ticket.slot] = None;
            }
            // Every previous dispatch to this slot precedes PARK. A partial
            // source exchange leaves no reliable application checkpoint.
            pending.phase = Phase::Fenced;
            let op = ticket.successor;
            worker.channel.send(op, PARK, end)?;
            let mut count = 0;
            let mut sent = Ok(());
            while worker.channel.kind(end)? == wire::STAGE {
                let client = endpoint(&worker.channel, op, end)?;
                // Drain the source even if the standby disappears. It must
                // reach the resume barrier before a safe abort is possible.
                sent = sent.and_then(|()| pending.next.channel.endpoint(op, &client, Some(end)));
                count += 1;
            }
            worker.channel.expect(op, wire::PREPARED, end)?;
            pending.phase = Phase::Refused;
            sent?;
            pending.next.staged(end)?;
            pending.phase = Phase::Parked;
            Ok(count)
        })
    }

    /// Irreversibly request source exit. After verified exit, grant service
    /// once. Use [`Self::recover`] to collect confirmation and route new clients.
    pub fn release(&mut self, ticket: Ticket) -> io::Result<()> {
        self.observer.clone().measure(Step::PoolRelease, || {
            if self.check(ticket)?.phase != Phase::Parked {
                return Err(invalid("worker is not parked"));
            }
            let pending = self.pending.as_mut().expect("checked ticket");
            pending.next.alive()?;
            wire::remaining(pending.end)?;
            let source = self.workers[ticket.slot]
                .as_ref()
                .expect("installed worker");
            pending.phase = Phase::Fenced;
            source.channel.send(ticket.successor, RETIRE, pending.end)?;
            pending.phase = Phase::Released;
            let end = pending.end;
            self.activate(ticket, end)
        })
    }

    fn activate(&mut self, ticket: Ticket, until: Instant) -> io::Result<()> {
        let pending = self.pending.as_mut().expect("checked ticket");
        let end = until.min(pending.end);
        self.workers[ticket.slot]
            .as_mut()
            .expect("installed worker")
            .wait_for_exit(end)?;
        pending.next.alive()?;
        pending.phase = Phase::Fenced;
        pending
            .next
            .channel
            .send(ticket.successor, wire::COMMIT, end)?;
        pending.phase = Phase::Unconfirmed;
        Ok(())
    }

    /// Wait up to `budget` for confirmation, completing an interrupted exit
    /// wait first. Retrying cannot extend activation authority or send another
    /// grant. Until confirmation new clients go to other workers.
    pub fn recover(&mut self, ticket: Ticket, budget: Duration) -> io::Result<()> {
        self.observer.clone().measure(Step::PoolRecover, || {
            let until = deadline(budget)?;
            match self.check(ticket)?.phase {
                Phase::Released => self.activate(ticket, until)?,
                Phase::Unconfirmed => (),
                _ => return Err(invalid("worker has not been released")),
            }
            let pending = self.pending.as_mut().expect("checked ticket");
            pending.next.confirm(until)?;
            self.reopen(ticket, Owner::Successor)
        })
    }

    /// Park, release and confirm under the original deadline. On failure
    /// inspect [`Self::pending`] before attempting abort, recovery or stop.
    pub fn apply(&mut self, ticket: Ticket) -> io::Result<usize> {
        let count = self.park(ticket)?;
        self.release(ticket)?;
        self.recover(ticket, wire::remaining(self.check(ticket)?.end)?)?;
        Ok(count)
    }

    /// Cancel before release. Reap the standby before explicitly resuming
    /// a parked worker. A fresh budget here can authorize cleanup only.
    pub fn abort(&mut self, ticket: Ticket, budget: Duration) -> io::Result<()> {
        self.observer.clone().measure(Step::PoolAbort, || {
            let end = deadline(budget)?;
            let phase = self.check(ticket)?.phase;
            if !matches!(phase, Phase::Ready | Phase::Parked | Phase::Refused) {
                return Err(invalid("cannot resume after release or uncertainty"));
            }
            let pending = self.pending.as_mut().expect("checked ticket");
            pending.next.stop()?;
            let worker = self.workers[ticket.slot]
                .as_mut()
                .expect("installed worker");
            if phase != Phase::Ready {
                pending.phase = Phase::Fenced;
                worker.channel.send(ticket.successor, wire::ABORT, end)?;
                worker.channel.expect(ticket.successor, RESUMED, end)?;
                pending.phase = Phase::Ready;
            }
            worker.alive()?;
            self.reopen(ticket, Owner::Source)
        })
    }

    fn reopen(&mut self, ticket: Ticket, report: Owner) -> io::Result<()> {
        let pending = self.pending.as_ref().expect("checked ticket");
        let released = matches!(pending.phase, Phase::Released | Phase::Unconfirmed);
        let report = match pending.phase {
            Phase::Ready | Phase::Unconfirmed => report,
            _ => Owner::Unconfirmed,
        };
        match custody::decide(ticket == pending.ticket, released, report) {
            Route::Closed => return Err(invalid("unconfirmed worker")),
            Route::Original => (),
            Route::Replacement => {
                let pending = self.pending.take().expect("verified successor");
                self.workers[ticket.slot] = Some(pending.next);
            }
        }
        self.pending = None;
        self.publish(ticket.slot);
        Ok(())
    }

    /// Fence and reap **both** participants of an unresolved transfer. Clients
    /// in this slot disconnect. [`Self::start`] can install a fresh worker.
    pub fn stop(&mut self, ticket: Ticket) -> io::Result<()> {
        self.observer.clone().measure(Step::PoolStop, || {
            self.check(ticket)?;
            self.routes.lock().expect("admission lock")[ticket.slot] = None;
            let pending = self.pending.as_mut().expect("checked ticket");
            pending.phase = Phase::Fenced;
            pending.next.stop()?;
            self.workers[ticket.slot]
                .as_mut()
                .expect("installed worker")
                .stop()?;
            self.workers[ticket.slot] = None;
            self.pending = None;
            Ok(())
        })
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.routes.lock().expect("admission lock").clear();
    }
}
