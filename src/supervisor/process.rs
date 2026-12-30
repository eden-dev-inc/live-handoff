//! One private sequenced channel and one exclusively reaped direct child.

use super::{SERVING, WARM};
use crate::Operation;
use crate::flow::invalid;
use crate::wire::{self, Channel, remaining};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use std::io;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Instant;

pub(super) struct Process {
    pub generation: Operation,
    pub channel: Arc<Channel>,
    child: Child,
}

impl Process {
    pub fn launch(op: Operation, mut command: Command, end: Instant) -> io::Result<Self> {
        let (channel, child_end) = Channel::pair()?;
        remaining(end)?;
        let child = command.stdin(Stdio::from(child_end)).spawn()?;
        drop(command);
        let worker = Self {
            generation: op,
            channel: Arc::new(channel),
            child,
        };
        worker.channel.send(op, WARM, end)?;
        worker.channel.expect(op, wire::READY, end)?;
        Ok(worker)
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn alive(&mut self) -> io::Result<()> {
        match self.child.try_wait()? {
            None => Ok(()),
            Some(_) => Err(io::Error::other("worker exited")),
        }
    }

    pub fn staged(&mut self, end: Instant) -> io::Result<()> {
        self.channel.send(self.generation, wire::PREPARED, end)?;
        self.channel.expect(self.generation, wire::PREPARED, end)?;
        self.alive()
    }

    pub fn confirm(&mut self, end: Instant) -> io::Result<()> {
        self.channel.expect(self.generation, SERVING, end)?;
        self.alive()
    }

    pub fn wait_for_exit(&mut self, end: Instant) -> io::Result<()> {
        if self.child.try_wait()?.is_none() {
            let watch = pidfd_open(Pid::from_child(&self.child), PidfdFlags::empty())?;
            let mut fds = [PollFd::new(&watch, PollFlags::IN)];
            let timeout =
                Timespec::try_from(remaining(end)?).map_err(|_| invalid("timeout overflow"))?;
            if poll(&mut fds, Some(&timeout))? == 0 {
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
        match self.child.try_wait()? {
            Some(status) if status.success() => Ok(()),
            _ => Err(io::Error::other("source exit not confirmed")),
        }
    }

    pub fn stop(&mut self) -> io::Result<()> {
        if self.child.try_wait()?.is_none() {
            self.child
                .kill()
                .or_else(|e| self.child.try_wait()?.ok_or(e).map(|_| ()))?;
            self.child.wait()?;
        }
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
