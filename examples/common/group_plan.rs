//! Drive the real Rust scheduler from the local timing supervisor.
//!
//! The private control socket carries a command and a one-based roster index.
//! No network listener, credential or application socket reaches this process.

use super::{Result, invalid, read};
use live_handoff::Operation;
use live_handoff::groups::{Event, Schedule};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;

pub(super) fn run(count: u32, limit: usize) -> Result<()> {
    if !(1..=4096).contains(&count) {
        return Err(invalid().into());
    }
    // Local IDs belong to this single trial. Each actual endpoint gets its
    // own independently issued TLS grant from the supervisor.
    let op = |id: u32| Operation {
        id: u64::from(id),
        profile: 1,
    };
    let mut plan = Schedule::new((1..=count).map(op), limit)?;
    let mut host = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    host.write_all(b"Y")?;
    while !plan.is_finished() {
        let [command] = read(&mut host)?;
        let expected = op(u32::from_be_bytes(read(&mut host)?));
        match command {
            b'P' | b'R' => {
                let Some(group) = plan.start() else {
                    host.write_all(b"W")?;
                    continue;
                };
                if group != expected {
                    return Err(invalid().into());
                }
                if command == b'P' {
                    // In this example a promotion grant permits the source
                    // to commit without another supervisor round trip.
                    plan.record(group, Event::BeginCommit)?;
                }
            }
            b'A' => {
                plan.record(expected, Event::Activated)?;
            }
            b'C' => {
                plan.record(expected, Event::Restored)?;
            }
            _ => return Err(invalid().into()),
        }
        host.write_all(b"Y")?;
    }
    Ok(())
}
