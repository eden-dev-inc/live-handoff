//! Bounded forwarding to the application's Eden Logger. Only copied values
//! and monotonic timestamps cross this queue. No sink runs in a controller.

use super::{
    Disposition, GateEvent, Handler, Health, Outcome, Policy, Reason, Removal, SCOPE, Selection,
    Shape, Step, Telemetry, Transition, Worker, nanos,
};
use eden_logger::{FieldWriter, LogAudience, LogContext, LogLevel, RequestFields};
use fast_telemetry::{DeriveLabel, LabelEnum};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::Instant;

/// The logger used for these events, including its optional structured sink API.
pub use eden_logger;

#[derive(Clone, Copy, Debug, DeriveLabel)]
#[label_name = "reason"]
pub(super) enum Rejection {
    Full,
    Disconnected,
}

/// Fixed application fields on the internal `live_handoff` log records.
///
/// Use this as the request type in `eden_logger::register_sink`. Numeric values
/// remain numbers in JSON. Times are local to this process.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LogFields {
    /// Stable event code from the logging guide.
    pub code: &'static str,
    /// Metric label name, empty for an unlabeled event.
    pub dimension: &'static str,
    /// Metric label value, empty for an unlabeled event.
    pub value: &'static str,
    /// Number of outcomes represented by the record, normally one.
    pub count: u64,
    /// Time since this queue was attached, measured at observation.
    pub observed_ns: u64,
    /// Measured interval for a control, completed request or admission gate.
    pub elapsed_ns: Option<u64>,
}

impl LogFields {
    fn label(mut self, label: impl LabelEnum) -> Self {
        self.dimension = label.label_name();
        self.value = label.variant_name();
        self
    }
}

impl RequestFields for LogFields {
    fn write_display(&self, writer: &mut dyn FieldWriter) {
        writer.write_str("code", self.code);
        if !self.dimension.is_empty() {
            writer.write_str(self.dimension, self.value);
        }
        writer.write_u64("count", self.count);
        writer.write_u64("observed_ns", self.observed_ns);
        if let Some(ns) = self.elapsed_ns {
            writer.write_u64("elapsed_ns", ns);
        }
    }

    fn write_json(&self, writer: &mut dyn FieldWriter) {
        self.write_display(writer);
    }

    fn merge(&mut self, other: Self) {
        if !other.code.is_empty() {
            *self = other;
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Event {
    Cpu(super::CpuWindow, u64, u64),
    Control(Step, bool, u64),
    Started(Handler),
    Completed(Handler, Outcome, bool, u64),
    Removed(Removal),
    Health(Health),
    Wave(Selection),
    Transition(Transition),
    Refused(Reason),
    Gate(Policy, u64),
    GateChange(GateEvent),
    Workers(Worker, usize),
    Admission(Shape, bool),
    Connections(Disposition, usize),
    Aborted,
    Activated(Shape, bool),
    #[cfg(feature = "shardmap")]
    CacheAbandoned(Shape),
}

impl Event {
    fn level(self) -> LogLevel {
        match self {
            Self::Activated(_, false)
            | Self::Connections(Disposition::LostWorker, _)
            | Self::Removed(Removal::Forgotten)
            | Self::Transition(Transition::Fenced) => LogLevel::Error,
            #[cfg(feature = "shardmap")]
            Self::CacheAbandoned(_) => LogLevel::Error,
            Self::Control(_, false, _)
            | Self::Admission(_, false)
            | Self::Refused(_)
            | Self::Completed(_, Outcome::Failed, _, _)
            | Self::Workers(Worker::ParkRefused, _)
            | Self::GateChange(GateEvent::DrainTimeout)
            | Self::Transition(
                Transition::ErrorPause
                | Transition::LatencyPause
                | Transition::SamplePause
                | Transition::Expired
                | Transition::SealedExpired
                | Transition::Unconfirmed,
            ) => LogLevel::Warn,
            Self::Started(_)
            | Self::Completed(..)
            | Self::Control(Step::Register | Step::Preview, true, _)
            | Self::Admission(_, true)
            | Self::Workers(..)
            | Self::Removed(_) => LogLevel::Debug,
            _ => LogLevel::Info,
        }
    }

    fn emit(self, observed_ns: u64) {
        let mut fields = LogFields {
            count: 1,
            observed_ns,
            ..LogFields::default()
        };
        let (code, message, mut fields) = match self {
            Self::Cpu(window, cpu, wall) => {
                fields.count = cpu;
                fields.elapsed_ns = Some(wall);
                ("LH160", "Service CPU window measured", fields.label(window))
            }
            Self::Control(step, ok, ns) => {
                fields.elapsed_ns = Some(ns);
                if ok {
                    ("LH100", "Control step completed", fields.label(step))
                } else {
                    ("LH101", "Control step failed", fields.label(step))
                }
            }
            Self::Wave(selection) => ("LH110", "Wave accepted", fields.label(selection)),
            Self::Transition(phase) => ("LH111", "Rollout changed", fields.label(phase)),
            Self::Refused(reason) => ("LH112", "Rollout refused", fields.label(reason)),
            Self::Health(health) => ("LH113", "Candidate health changed", fields.label(health)),
            Self::Removed(reason) => ("LH114", "Member removed", fields.label(reason)),
            Self::Started(handler) => ("LH120", "Request admitted", fields.label(handler)),
            Self::Completed(handler, outcome, finished, ns) => {
                fields.elapsed_ns = Some(ns);
                match (outcome, finished) {
                    (_, false) => ("LH123", "Request cancelled", fields.label(handler)),
                    (Outcome::Failed, true) => ("LH122", "Request failed", fields.label(handler)),
                    (Outcome::Success, true) => {
                        ("LH121", "Request completed", fields.label(handler))
                    }
                }
            }
            Self::Admission(shape, true) => ("LH130", "Flow admitted", fields.label(shape)),
            Self::Admission(shape, false) => ("LH131", "Flow refused", fields.label(shape)),
            Self::Workers(action, n) => {
                fields.count = n as u64;
                ("LH132", "Worker action", fields.label(action))
            }
            Self::Connections(outcome, n) => {
                fields.count = n as u64;
                ("LH133", "Connection disposition", fields.label(outcome))
            }
            Self::GateChange(event) => (
                "LH140",
                "Admission or ownership changed",
                fields.label(event),
            ),
            Self::Gate(policy, ns) => {
                fields.elapsed_ns = Some(ns);
                ("LH141", "Gate interval ended", fields.label(policy))
            }
            Self::Aborted => ("LH142", "Preparation abandoned before commit", fields),
            Self::Activated(shape, true) => {
                ("LH143", "Activated and sent reply", fields.label(shape))
            }
            Self::Activated(shape, false) => {
                ("LH144", "Activated but reply failed", fields.label(shape))
            }
            #[cfg(feature = "shardmap")]
            Self::CacheAbandoned(shape) => (
                "LH150",
                "Committed cache dropped before activation",
                fields.label(shape),
            ),
        };
        fields.code = code;
        let context = LogContext::new().with_feature(SCOPE).with_request(fields);
        eden_logger::emit_direct(
            self.level(),
            message,
            &context,
            LogAudience::Internal,
            &[],
            None,
            None,
        );
    }
}

#[derive(Clone)]
pub(super) struct Producer {
    start: Instant,
    sender: SyncSender<(u64, Event)>,
}

/// Consumer of one bounded queue. Keep this in a host task outside the
/// request and transfer paths. Dropping it discards any remaining records.
#[must_use = "drain the queue to emit events through the host's logger"]
pub struct LogDrain {
    receiver: Receiver<(u64, Event)>,
    capacity: usize,
}

impl LogDrain {
    /// Forward up to one queue capacity to Eden Logger, without waiting for
    /// new records. Returns the number dequeued. The host's writer can block
    /// or filter these records. Call once more after producers have stopped.
    pub fn flush(&mut self) -> usize {
        let mut drained = 0;
        for (at, event) in self.receiver.try_iter().take(self.capacity) {
            event.emit(at);
            drained += 1;
        }
        drained
    }
}

impl Telemetry {
    /// Attach an independent bounded queue to a clone of this metric handle.
    ///
    /// Use the returned handle for new controllers. Existing clones keep
    /// their original configuration. Choose the queue capacity in records.
    /// A capacity of zero rejects every record. Level filtering occurs on
    /// enqueue and again at output. No writer or background task is installed.
    pub fn with_logging(&self, capacity: usize) -> (Self, LogDrain) {
        // Resolve the logger's environment filter before entering a controller.
        let _ = eden_logger::should_log(LogLevel::Info);
        let (sender, receiver) = sync_channel(capacity);
        let producer = Producer {
            start: Instant::now(),
            sender,
        };
        (
            Self(self.0.clone(), Some(producer)),
            LogDrain { receiver, capacity },
        )
    }

    pub(super) fn log(&self, event: Event) {
        let Some(producer) = &self.1 else { return };
        if !eden_logger::should_log(event.level()) {
            return;
        }
        let record = (nanos(producer.start.elapsed()), event);
        if let Err(err) = producer.sender.try_send(record) {
            let reason = match err {
                TrySendError::Full(_) => Rejection::Full,
                TrySendError::Disconnected(_) => Rejection::Disconnected,
            };
            self.0.log_rejections_total.inc(reason);
        }
    }
}
