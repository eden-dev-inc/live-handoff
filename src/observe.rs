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
    #[cfg(feature = "management")]
    ManageUpload,
    #[cfg(feature = "management")]
    ManagePrepare,
    #[cfg(feature = "management")]
    ManageAdvance,
    #[cfg(feature = "management")]
    ManagePause,
    #[cfg(feature = "management")]
    ManageRollback,
    #[cfg(feature = "management")]
    ManagePromote,
    #[cfg(feature = "management")]
    ManageConfirm,
    #[cfg(feature = "management")]
    ManageInspect,
    Register,
    Preview,
    Advance,
    Pause,
    Rollback,
    Fence,
    Seal,
    Promote,
    ConfirmRollout,
    #[cfg(feature = "telemetry")]
    GroupPlan,
    GroupStart,
    GroupCommit,
    GroupRestored,
    GroupUnconfirmed,
    GroupActivated,
    GroupStopped,
    #[cfg(feature = "supervisor")]
    PoolStart,
    #[cfg(feature = "supervisor")]
    PoolPrepare,
    #[cfg(feature = "supervisor")]
    PoolPark,
    #[cfg(feature = "supervisor")]
    PoolRelease,
    #[cfg(feature = "supervisor")]
    PoolRecover,
    #[cfg(feature = "supervisor")]
    PoolAbort,
    #[cfg(feature = "supervisor")]
    PoolStop,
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
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerPrepare,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerRollback,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerCommit,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerStage,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerAwaitCommit,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerWaitForExit,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerReauthorize,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerActivate,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerPreflight,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerAccept,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerPromotePause,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerRollbackPause,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerRefusedPause,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerFailedAttempt,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsServerCleanup,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientPrepare,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientRollback,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientCommit,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientStage,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientAwaitCommit,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientWaitForExit,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientReauthorize,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientActivate,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientPreflight,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientAccept,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientPromotePause,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientRollbackPause,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientRefusedPause,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientFailedAttempt,
    #[cfg(all(feature = "tls", feature = "telemetry"))]
    TlsClientCleanup,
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
