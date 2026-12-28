//! Two-phase transfer to a child explicitly launched by the application.

#[cfg(feature = "shardmap")]
pub mod cache;

use crate::flow::{Flow, invalid};
use crate::gate::{Action, Connections, Gate, Owner, Report, Upgrade};
use crate::observe::Step;
#[cfg(feature = "telemetry")]
use crate::telemetry::{Disposition, GateEvent};
use crate::wire::{self, Channel, deadline};
use std::io;
use std::net::{Shutdown, TcpListener};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// An application attempt and a compatibility choice shared by the two builds.
///
/// Use a fresh increasing ID for each attempt and change the profile whenever
/// the two builds cannot interpret the same protocol state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Operation {
    /// Nonzero attempt identifier supplied by the source.
    pub id: u64,
    /// Nonzero application protocol and state compatibility identifier.
    pub profile: u64,
}

impl Operation {
    pub(crate) fn validate(&self) -> io::Result<()> {
        if self.id == 0 || self.profile == 0 {
            return Err(invalid("zero operation ID or profile"));
        }
        Ok(())
    }
}

/// The connection set the successor is willing to serve.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
#[cfg_attr(feature = "telemetry", derive(fast_telemetry::DeriveLabel))]
#[cfg_attr(feature = "telemetry", label_name = "shape")]
pub enum Shape {
    /// A listening socket with all previous clients drained or recycled.
    Listener = 0,
    /// A connected server stream and optionally the service listener.
    Server = 1,
    /// A connected client and upstream pair and optionally the service listener.
    Proxy = 2,
}

/// A verified, inactive successor. Dropping this value aborts before commit.
#[must_use = "commit or abort this prepared upgrade"]
pub struct Prepared<'a> {
    source: &'a mut Upgrade,
    op: Operation,
    channel: Option<Channel>,
    child: Option<Child>,
    end: Instant,
    #[cfg(feature = "telemetry")]
    awaiting_decision: bool,
}

/// A binding decision. Losing a reply cannot return these sockets to the source.
///
/// The caller owns the successor's lifecycle, including reaping the child.
/// Dropping this value leaves the committed process running.
pub struct Committed {
    /// The new service process. Hand supervision to the application's process manager.
    pub child: Child,
    gate: Arc<Gate>,
    channel: Channel,
    op: Operation,
}

/// Committed state returned to the new build. No socket is exposed before commit.
#[derive(Debug)]
pub struct Activation {
    /// The precise operation accepted on this channel.
    pub operation: Operation,
    /// Original listener when the source supplied one.
    pub listener: Option<TcpListener>,
    /// One server or proxy flow under handoff. Empty for drain and recycle.
    pub flow: Option<Flow>,
    /// Whether the kernel accepted the acknowledgement. The decision stands either way.
    pub reply_sent: bool,
}

impl Upgrade {
    /// Launch a trusted child and wait for explicit readiness under a total budget.
    ///
    /// The command's stdin becomes a private local control channel. Both builds
    /// must be approved by the host. Stop accepting and wake application workers
    /// so each can check its [`Action`] at a safe point. The total budget includes
    /// startup, any drain interval, quiescence, staging and the commit decision.
    ///
    /// # Errors
    ///
    /// Refuses invalid policies, incompatible peers, unsafe checkpoints and
    /// missed deadlines. The source can call [`Upgrade::resume`] on failure.
    pub fn prepare(
        &mut self,
        command: Command,
        op: Operation,
        budget: Duration,
    ) -> io::Result<Prepared<'_>> {
        self.gate.observer.clone().measure(Step::Prepare, move || {
            let end = deadline(budget)?;
            let mut prepared = self
                .gate
                .observer
                .clone()
                .measure(Step::StartTransport, || {
                    self.start_transport(command, op, budget, end, wire::OFFER)
                })?;
            prepared.stage()?;
            prepared.await_ready()?;
            Ok(prepared)
        })
    }

    fn start_transport(
        &mut self,
        command: Command,
        op: Operation,
        budget: Duration,
        end: Instant,
        offer: u8,
    ) -> io::Result<Prepared<'_>> {
        self.reserve(op, budget)?;
        Ok(Standby::launch(command, op, offer, end)?.attach(self, end))
    }

    fn reserve(&mut self, op: Operation, budget: Duration) -> io::Result<()> {
        op.validate()?;
        let prior = self.status();
        if prior.owner != Owner::Source || prior.operation.is_some_and(|id| op.id <= id) {
            return Err(invalid(
                "source no longer owns admission or attempt ID was reused",
            ));
        }
        if let Connections::Drain(drain) = prior.policy
            && (drain.wait.is_zero() || drain.wait >= budget)
        {
            return Err(invalid(
                "drain needs a positive interval below the total budget",
            ));
        }
        if prior.policy != Connections::Handoff && self.listener.is_none() {
            return Err(invalid("drain and recycle require a reconnect listener"));
        }
        let mut state = self.gate.lock();
        state.report.operation = Some(op.id);
        state.report.drained = 0;
        state.report.unresolved = 0;
        state.report.elapsed = Duration::ZERO;
        Ok(())
    }
}

// READY proves the child has initialized. There is no borrow of the serving
// gate, no socket transfer and no admission pause until attach and stage.
pub(crate) struct Standby {
    op: Operation,
    channel: Option<Channel>,
    child: Option<Child>,
}

impl Standby {
    pub(crate) fn launch(
        mut command: Command,
        op: Operation,
        offer: u8,
        end: Instant,
    ) -> io::Result<Self> {
        let (source, target) = Channel::pair()?;
        wire::remaining(end)?;
        let child = command.stdin(Stdio::from(target)).spawn()?;
        drop(command);
        let pending = Self {
            op,
            channel: Some(source),
            child: Some(child),
        };
        let channel = pending.channel.as_ref().expect("live offer");
        channel.send(op, offer, end)?;
        channel.expect(op, wire::READY, end)?;
        Ok(pending)
    }

    fn attach(mut self, source: &mut Upgrade, end: Instant) -> Prepared<'_> {
        Prepared {
            source,
            op: self.op,
            channel: self.channel.take(),
            child: self.child.take(),
            end,
            #[cfg(feature = "telemetry")]
            awaiting_decision: false,
        }
    }

    #[cfg(feature = "management")]
    pub(crate) fn running(&mut self) -> io::Result<bool> {
        Ok(self
            .child
            .as_mut()
            .expect("live offer")
            .try_wait()?
            .is_none())
    }

    #[cfg(feature = "management")]
    pub(crate) fn stage(self, source: &mut Upgrade, end: Instant) -> io::Result<Prepared<'_>> {
        source.reserve(self.op, wire::remaining(end)?)?;
        let mut prepared = self.attach(source, end);
        prepared.stage()?;
        prepared.await_ready()?;
        Ok(prepared)
    }
}

impl Drop for Standby {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            cancel(self.channel.take(), self.op);
            reap(child);
        }
    }
}

impl Prepared<'_> {
    fn channel(&self) -> &Channel {
        self.channel
            .as_ref()
            .expect("channel belongs to this live preparation")
    }

    fn stage(&self) -> io::Result<()> {
        let ch = self.channel();
        let gate = &self.source.gate;
        gate.observer
            .measure(Step::Quiesce, || gate.close(self.op.id, self.end))?;
        gate.observer.measure(Step::Stage, || {
            let state = gate.lock();
            let flow = if state.report.policy == Connections::Handoff {
                state.parked.first()
            } else {
                None
            };
            ch.stage(self.op, self.source.listener.as_ref(), flow, self.end)
        })
    }

    fn await_ready(&mut self) -> io::Result<()> {
        self.source.gate.observer.measure(Step::AwaitReady, || {
            self.channel().expect(self.op, wire::PREPARED, self.end)
        })?;
        #[cfg(feature = "telemetry")]
        {
            self.awaiting_decision = true;
        }
        Ok(())
    }

    // Only a preparation returned to the application can be abandoned.
    // A refused preparation or a failed commit is already a control error.
    fn begin_commit(&mut self) {
        #[cfg(feature = "telemetry")]
        {
            self.awaiting_decision = false;
        }
    }

    /// Read the counts before deciding.
    pub fn status(&self) -> Report {
        self.source.status()
    }

    /// Cancel the attempt. Retrieve the original paused sockets with [`Upgrade::resume`].
    pub fn abort(self) {
        drop(self);
    }

    /// Irreversibly authorize the new owner by sending one complete local packet.
    ///
    /// Once sent, the source cannot resume, even if the acknowledgement is lost.
    /// Use [`Committed::confirm`] to check the result. For recycle, all workers
    /// have already stopped I/O before any connection is shut down.
    ///
    /// # Errors
    ///
    /// If the decision cannot be sent, the pre-commit abort path applies.
    pub fn commit(mut self) -> io::Result<Committed> {
        self.begin_commit();
        self.source
            .gate
            .observer
            .clone()
            .measure(Step::Commit, || self.commit_transport())
    }

    fn commit_transport(mut self) -> io::Result<Committed> {
        self.channel().send(self.op, wire::COMMIT, self.end)?;
        let child = self.child.take().expect("prepared successor exists");
        let channel = self.channel.take().expect("prepared channel exists");
        let gate = self.source.gate.clone();
        {
            let mut state = gate.lock();
            state.unconfirmed(&gate.observer);
            state.action = Action::Park;
            if state.report.policy == Connections::Handoff {
                state.report.unresolved = state.parked.len();
            } else {
                for flow in &state.parked {
                    for leg in flow.endpoints() {
                        // Dropping the last exclusive handle also closes a disconnected peer.
                        let _ = leg.stream.shutdown(Shutdown::Both);
                    }
                }
                state.report.recycled = state.parked.len();
            }
            state.parked.clear();
            state.report.active = 0;
            self.source.listener.take();
            state.freeze_time(&gate.observer);
            #[cfg(feature = "telemetry")]
            if let Some(metrics) = &gate.observer.0 {
                metrics.connections(Disposition::Recycled, state.report.recycled);
            }
        }
        Ok(Committed {
            child,
            gate,
            channel,
            op: self.op,
        })
    }
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        let Some(child) = self.child.take() else {
            return;
        };
        #[cfg(feature = "telemetry")]
        if self.awaiting_decision
            && let Some(metrics) = &self.source.gate.observer.0
        {
            metrics.aborted();
        }
        let channel = self
            .channel
            .take()
            .filter(|_| self.source.status().owner == Owner::Source);
        cancel(channel, self.op);
        self.source.gate.reopen();
        reap(child);
    }
}

fn cancel(channel: Option<Channel>, op: Operation) {
    if let Some(channel) = channel {
        let _ = channel.send(op, wire::ABORT, Instant::now() + Duration::from_millis(10));
    }
}

fn reap(mut child: Child) {
    // Give our own uncommitted child a chance to exit cleanly on abort/EOF.
    let end = Instant::now() + Duration::from_millis(100);
    while Instant::now() < end {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }
    let _ = child.kill();
    let _ = child.wait();
}

impl Committed {
    /// Return the last known outcome, even when a command reply was lost.
    pub fn status(&self) -> Report {
        self.gate.lock().snapshot()
    }

    /// Wait for the matching acknowledgement and cache it for later queries.
    ///
    /// # Errors
    ///
    /// On a timeout retry this query, never the transfer. On loss of the peer,
    /// retain [`Owner::Unconfirmed`] and consult the successor's application
    /// status for [`Activation::operation`]. Never reopen old writers.
    pub fn confirm(&mut self, budget: Duration) -> io::Result<Report> {
        let r = self.status();
        if r.owner == Owner::Successor {
            return Ok(r);
        }
        self.gate.observer.measure(Step::ConfirmTransfer, || {
            self.channel
                .expect(self.op, wire::ACTIVE, deadline(budget)?)?;
            let mut state = self.gate.lock();
            state.report.owner = Owner::Successor;
            #[cfg(feature = "telemetry")]
            self.gate.event(GateEvent::Confirmed);
            state.report.handed_off = state.report.unresolved;
            state.report.unresolved = 0;
            #[cfg(feature = "telemetry")]
            if let Some(metrics) = &self.gate.observer.0 {
                metrics.connections(Disposition::HandedOff, state.report.handed_off);
            }
            Ok(state.snapshot())
        })
    }
}

impl Activation {
    /// Accept an upgrade only from the inherited control channel.
    ///
    /// Complete startup and host admission first. Select a locally supported
    /// profile and shape. The budget must allow the source time to drain.
    /// Preserve this operation ID in normal service status for reconciliation.
    ///
    /// # Errors
    ///
    /// Rejects a wrong profile, unexpected packet, invalid TCP state, timeout
    /// or abort. A rejected child performs no reads or writes on the TCP flows.
    pub fn receive(profile: u64, shape: Shape, budget: Duration) -> io::Result<Self> {
        let end = deadline(budget)?;
        let ch = Channel::inherited()?;
        let operation = ch.offer(profile, wire::OFFER, end)?;
        ch.send(operation, wire::READY, end)?;
        let (listener, flow) = ch.receive(operation, shape, end)?;
        ch.send(operation, wire::PREPARED, end)?;
        ch.expect(operation, wire::COMMIT, end)?;
        let reply_sent = ch.send(operation, wire::ACTIVE, end).is_ok();
        Ok(Self {
            operation,
            listener,
            flow,
            reply_sent,
        })
    }
}
