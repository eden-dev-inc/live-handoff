//! Control measurements. An uninstrumented build has a zero-sized observer
//! and executes the original operation without reading another clock.

#[derive(Clone, Debug, Default)]
pub(crate) struct Observer(
    #[cfg(feature = "telemetry")] pub(crate) Option<crate::telemetry::Telemetry>,
);

#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "telemetry", derive(fast_telemetry::DeriveLabel))]
#[cfg_attr(feature = "telemetry", label_name = "step")]
pub(crate) enum Step {
    #[cfg(feature = "telemetry")]
    Checkpoint,
    #[cfg(feature = "telemetry")]
    TakeUnread,
    #[cfg(feature = "telemetry")]
    FlushPending,
    #[cfg(feature = "telemetry")]
    StartRollout,
    Register,
    Preview,
    Advance,
    Pause,
    Rollback,
    Fence,
    Seal,
    Promote,
    ConfirmRollout,
    Prepare,
    StartTransport,
    Quiesce,
    Stage,
    AwaitReady,
    Commit,
    Resume,
    ConfirmTransfer,
    #[cfg(feature = "telemetry")]
    Receive,
    #[cfg(feature = "shardmap")]
    PrepareCache,
    #[cfg(feature = "shardmap")]
    ConnectCache,
    #[cfg(feature = "shardmap")]
    StageCache,
    #[cfg(feature = "shardmap")]
    RecordCache,
    #[cfg(all(feature = "telemetry", feature = "shardmap"))]
    ImportCache,
    #[cfg(feature = "shardmap")]
    CommitCache,
    #[cfg(feature = "shardmap")]
    RestoreCache,
    #[cfg(all(feature = "telemetry", feature = "shardmap"))]
    ReceiveCache,
    #[cfg(all(feature = "telemetry", feature = "shardmap"))]
    ActivateCache,
}

impl Observer {
    pub(crate) fn measure_value<T>(&self, step: Step, operation: impl FnOnce() -> T) -> T {
        let Ok(value) = self.measure(step, || Ok::<_, std::convert::Infallible>(operation()));
        value
    }

    pub(crate) fn measure<T, E>(
        &self,
        _step: Step,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        #[cfg(feature = "telemetry")]
        if let Some(metrics) = &self.0 {
            return metrics.measure(_step, operation);
        }
        operation()
    }
}
