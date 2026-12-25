//! Admission and worker coordination. No background task or request polling.

use crate::flow::{Flow, invalid};
use crate::observe::{Observer, Step};
#[cfg(feature = "telemetry")]
use crate::telemetry::{Disposition, GateEvent, Worker};
use std::io;
use std::net::TcpListener;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The application's decision if a drain reaches its deadline.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Timeout {
    /// Leave remaining connections under the original owner.
    #[default]
    Abort,
    /// Stop remaining writers and close their sockets only at commit.
    RecycleRemaining,
}

/// A bounded drain. Use [`Drain::on_timeout`] to opt into forced closures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Drain {
    pub(crate) wait: Duration,
    pub(crate) timeout: Timeout,
}

impl Drain {
    /// Choose the action for stragglers. The default is [`Timeout::Abort`].
    pub fn on_timeout(mut self, timeout: Timeout) -> Self {
        self.timeout = timeout;
        self
    }
}

impl From<Drain> for Connections {
    fn from(drain: Drain) -> Self {
        Self::Drain(drain)
    }
}

/// A required per-service policy. No connection is silently downgraded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Connections {
    /// Move a paused flow to the next build, including both legs of a proxy.
    Handoff,
    /// Allow admitted work to complete within a bounded interval.
    Drain(Drain),
    /// Close all paused flows after the successor is prepared.
    RecycleAll,
}

impl Connections {
    /// Preserve one server connection or one two-leg proxy.
    pub fn handoff() -> Self {
        Self::Handoff
    }

    /// End the wait as soon as all connections finish. Zero is invalid.
    pub fn drain(wait: Duration) -> Drain {
        Drain {
            wait,
            timeout: Timeout::Abort,
        }
    }

    /// Require every old connection to reconnect. Never retry application writes.
    pub fn recycle_all() -> Self {
        Self::RecycleAll
    }
}

/// What to do at the next application safe point.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    /// Admit work as usual.
    Serve,
    /// Stop admitting new requests. Finish admitted work and close cleanly.
    Drain,
    /// Stop I/O, save the exact progress and return the flow to the coordinator.
    Park,
}

/// Which process may serve after a decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Owner {
    /// The original service can still abort and resume.
    Source,
    /// The source is fenced. Activation remains unconfirmed. A cached
    /// operation can also reach this state on an uncertain journal write.
    Unconfirmed,
    /// The new service acknowledged this exact operation.
    Successor,
}

/// Counts are per logical connection. A two-leg proxy is one connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Report {
    /// Requested connection behavior.
    pub policy: Connections,
    /// Application operation ID, absent before the first attempt.
    pub operation: Option<u64>,
    /// Latest known ownership.
    pub owner: Owner,
    /// Connections still held on the original side, including parked flows.
    pub active: usize,
    /// Connections resumed on the new build and acknowledged.
    pub handed_off: usize,
    /// Connections finished cleanly while the admission gate was closed.
    pub drained: usize,
    /// Connections forcibly shut down at commit.
    pub recycled: usize,
    /// Unconfirmed transfers or workers lost without a declared safe point.
    pub unresolved: usize,
    /// Time spent attempting to close admission through commit or recovery,
    /// excluding process startup. A rejected flow count can leave admission
    /// open for this entire interval.
    pub elapsed: Duration,
}

#[derive(Debug)]
pub(crate) struct State {
    pub(crate) report: Report,
    pub(crate) action: Action,
    pub(crate) parked: Vec<Flow>,
    pub(crate) started: Option<Instant>,
    last_finish: Option<Instant>,
}

impl State {
    pub(crate) fn snapshot(&self) -> Report {
        let mut r = self.report;
        if let Some(t) = self.started {
            r.elapsed = t.elapsed();
        }
        r
    }

    // Both cache fencing and TCP commitment can reach this point. The
    // second step must not count another ownership change.
    pub(crate) fn unconfirmed(&mut self, _observer: &Observer) {
        if self.report.owner != Owner::Unconfirmed {
            self.report.owner = Owner::Unconfirmed;
            #[cfg(feature = "telemetry")]
            if let Some(metrics) = &_observer.0 {
                metrics.gate_event(GateEvent::Unconfirmed);
            }
        }
    }

    pub(crate) fn freeze_time(&mut self, _observer: &Observer) {
        if let Some(started) = self.started.take() {
            self.report.elapsed = started.elapsed();
            #[cfg(feature = "telemetry")]
            if let Some(metrics) = &_observer.0 {
                metrics.gate(self.report.policy, self.report.elapsed);
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct Gate {
    pub(crate) observer: Observer,
    state: Mutex<State>,
    changed: Condvar,
}

impl Gate {
    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(feature = "telemetry")]
    pub(crate) fn event(&self, event: GateEvent) {
        if let Some(metrics) = &self.observer.0 {
            metrics.gate_event(event);
        }
    }

    pub(crate) fn close(&self, id: u64, deadline: Instant) -> io::Result<()> {
        let mut state = self.lock();
        let now = Instant::now();
        state.report.operation = Some(id);
        state.report.drained = 0;
        state.report.unresolved = 0;
        state.started = Some(now);
        state.last_finish = None;
        let drain = match state.report.policy {
            Connections::Drain(drain) => {
                state.action = Action::Drain;
                #[cfg(feature = "telemetry")]
                self.event(GateEvent::Draining);
                Some((
                    now.checked_add(drain.wait)
                        .ok_or_else(|| invalid("drain deadline overflow"))?,
                    drain.timeout,
                ))
            }
            Connections::Handoff if state.report.active != 1 => {
                return Err(invalid("handoff requires exactly one connection"));
            }
            _ => {
                state.action = Action::Park;
                #[cfg(feature = "telemetry")]
                self.event(GateEvent::Parking);
                None
            }
        };
        self.changed.notify_all();
        loop {
            let now = Instant::now();
            if state.report.unresolved > 0 {
                return Err(invalid("worker left without a safe point"));
            }
            if now >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let mut until = deadline;
            if let Some((end, timeout)) = drain {
                if state.report.active == 0 && state.last_finish.is_none_or(|t| t <= end) {
                    return Ok(());
                }
                if now < end {
                    until = until.min(end);
                } else if state.action == Action::Drain {
                    #[cfg(feature = "telemetry")]
                    self.event(GateEvent::DrainTimeout);
                    if timeout == Timeout::Abort {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    state.action = Action::Park;
                    #[cfg(feature = "telemetry")]
                    self.event(GateEvent::Parking);
                    self.changed.notify_all();
                }
            }
            if state.action == Action::Park && state.parked.len() == state.report.active {
                if state.report.policy == Connections::Handoff && state.parked.len() != 1 {
                    return Err(invalid("connection finished before handoff"));
                }
                return Ok(());
            }
            (state, _) = self
                .changed
                .wait_timeout(state, until.duration_since(now))
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(crate) fn reopen(&self) {
        let mut state = self.lock();
        if state.report.owner == Owner::Source {
            // A rejected flow count starts a timer without closing admission.
            #[cfg(feature = "telemetry")]
            if state.action != Action::Serve {
                self.event(GateEvent::Reopened);
            }
            state.action = Action::Serve;
            state.freeze_time(&self.observer);
            self.changed.notify_all();
        }
    }
}

/// A worker's exclusive flow guard. Finish or park it explicitly during upgrade.
///
/// Check [`Connection::action`] at request boundaries and wake idle workers when
/// beginning an upgrade. Dropping an active guard during a cutover without
/// returning the flow or declaring completion causes preparation to fail.
#[derive(Debug)]
pub struct Connection {
    gate: Arc<Gate>,
    flow: Option<Flow>,
}

impl Connection {
    /// Current instruction for this connection.
    pub fn action(&self) -> Action {
        self.gate.lock().action
    }

    /// Read a snapshot from a worker while the coordinator is preparing.
    pub fn status(&self) -> Report {
        self.gate.lock().snapshot()
    }

    /// Wait until the instruction changes or the caller's budget elapses.
    /// An idle worker can block here without polling. An active worker should
    /// check [`Connection::action`] between requests instead.
    pub fn wait_for_change(&self, previous: Action, budget: Duration) -> Action {
        let (state, _) = self
            .gate
            .changed
            .wait_timeout_while(self.gate.lock(), budget, |s| s.action == previous)
            .unwrap_or_else(|e| e.into_inner());
        state.action
    }

    /// Borrow the flow directly. All reads and writes are ordinary socket I/O.
    pub fn flow(&mut self) -> &mut Flow {
        self.flow
            .as_mut()
            .expect("a live guard always holds its flow")
    }

    /// Return the paused connection and its saved progress to the coordinator.
    /// It remains open until commit, or can be recovered after an abort.
    ///
    /// # Errors
    ///
    /// If the pause was cancelled while the worker was stopping, returns the
    /// original guard to the worker. Continue serving on A. Use [`Upgrade::stage`]
    /// for a flow already quiescent before preparation starts.
    pub fn park(mut self) -> Result<(), Box<Self>> {
        let gate = self.gate.clone();
        let mut state = gate.lock();
        // Serialize with reopen() and resume(). A late worker cannot leave
        // its socket behind in an already collected queue.
        if state.action != Action::Park {
            #[cfg(feature = "telemetry")]
            if let Some(metrics) = &gate.observer.0 {
                metrics.workers(Worker::ParkRefused, 1);
            }
            return Err(Box::new(self));
        }
        if let Some(flow) = self.flow.take() {
            state.parked.push(flow);
            #[cfg(feature = "telemetry")]
            if let Some(metrics) = &gate.observer.0 {
                metrics.workers(Worker::Parked, 1);
            }
            gate.changed.notify_all();
        }
        Ok(())
    }

    /// Close at a clean protocol boundary after completing all admitted work.
    pub fn finish(mut self) {
        drop(self.flow.take());
        self.closed(true);
    }

    fn closed(&self, clean: bool) {
        let mut state = self.gate.lock();
        state.report.active -= 1;
        if state.started.is_some() {
            if clean {
                state.report.drained += 1;
                state.last_finish = Some(Instant::now());
            } else {
                state.report.unresolved += 1;
            }
            #[cfg(feature = "telemetry")]
            if let Some(metrics) = &self.gate.observer.0 {
                let outcome = if clean {
                    Disposition::Drained
                } else {
                    Disposition::LostWorker
                };
                metrics.connections(outcome, 1);
            }
        } else {
            #[cfg(feature = "telemetry")]
            if let Some(metrics) = &self.gate.observer.0 {
                metrics.workers(
                    if clean {
                        Worker::Finished
                    } else {
                        Worker::Dropped
                    },
                    1,
                );
            }
        }
        self.gate.changed.notify_all();
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if self.flow.take().is_some() {
            self.closed(false);
        }
    }
}

/// A single-owner upgrade coordinator for one application service.
///
/// Move the listener here when it must follow the upgrade. Register every
/// accepted flow. Stop calling accept before preparation. Do not leave cloned
/// descriptors, outstanding writes or other readers outside these guards.
#[derive(Debug)]
pub struct Upgrade {
    pub(crate) gate: Arc<Gate>,
    pub(crate) listener: Option<TcpListener>,
}

impl Upgrade {
    /// Create an open coordinator. The application must choose a policy.
    pub fn new(policy: impl Into<Connections>) -> Self {
        Self::observed(policy.into(), Observer::default())
    }

    pub(crate) fn observed(policy: Connections, observer: Observer) -> Self {
        let report = Report {
            policy,
            operation: None,
            owner: Owner::Source,
            active: 0,
            handed_off: 0,
            drained: 0,
            recycled: 0,
            unresolved: 0,
            elapsed: Duration::ZERO,
        };
        let state = State {
            report,
            action: Action::Serve,
            parked: Vec::new(),
            started: None,
            last_finish: None,
        };
        Self {
            gate: Arc::new(Gate {
                observer,
                state: Mutex::new(state),
                changed: Condvar::new(),
            }),
            listener: None,
        }
    }

    /// Include the service listener in the transfer so new clients can reconnect.
    pub fn with_listener(mut self, listener: TcpListener) -> Self {
        self.listener = Some(listener);
        self
    }

    /// Borrow the listener only while the source owns admission.
    pub fn listener(&self) -> Option<&TcpListener> {
        (self.gate.lock().action == Action::Serve)
            .then_some(self.listener.as_ref())
            .flatten()
    }

    fn admit(&self, _flow: &Flow) -> io::Result<MutexGuard<'_, State>> {
        let mut state = self.gate.lock();
        #[cfg(feature = "telemetry")]
        if let Some(metrics) = &self.gate.observer.0 {
            metrics.admission(_flow, state.action == Action::Serve);
        }
        if state.action != Action::Serve {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        state.report.active += 1;
        Ok(state)
    }

    /// Register an already paused flow before calling [`Upgrade::prepare`].
    /// It stays parked until commit or [`Upgrade::resume`].
    ///
    /// # Errors
    ///
    /// Returns `WouldBlock` when admission is closed. Refused arrivals close.
    pub fn stage(&self, flow: Flow) -> io::Result<()> {
        self.admit(&flow)?.parked.push(flow);
        Ok(())
    }

    /// Register a worker before dispatching the flow. Closes refused arrivals.
    ///
    /// # Errors
    ///
    /// Returns `WouldBlock` when admission is closed.
    pub fn track(&self, flow: Flow) -> io::Result<Connection> {
        drop(self.admit(&flow)?);
        Ok(Connection {
            gate: self.gate.clone(),
            flow: Some(flow),
        })
    }

    /// Return any parked workers after a refusal, cancellation or timeout.
    /// Already drained connections stay closed. Empty after commit.
    pub fn resume(&mut self) -> Vec<Connection> {
        self.gate.observer.measure_value(Step::Resume, || {
            let mut state = self.gate.lock();
            if state.action != Action::Serve {
                return Vec::new();
            }
            #[cfg(feature = "telemetry")]
            if let Some(metrics) = &self.gate.observer.0 {
                metrics.workers(Worker::Resumed, state.parked.len());
            }
            state
                .parked
                .drain(..)
                .map(|flow| Connection {
                    gate: self.gate.clone(),
                    flow: Some(flow),
                })
                .collect()
        })
    }

    /// Read connection counts and the latest ownership decision.
    pub fn status(&self) -> Report {
        self.gate.lock().snapshot()
    }
}
