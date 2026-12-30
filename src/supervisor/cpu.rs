//! Linux pool CPU sampling, kept outside request and admission paths.

use super::Supervisor;
use crate::flow::invalid;
use std::io;
use std::time::Duration;

// The command in field 2 can itself contain spaces, ')' and newlines.
// Fields 14..17 count user, system, waited child user and child system ticks.
fn ticks(stat: &str, include_reaped: bool) -> io::Result<u64> {
    let (_, fields) = stat
        .rsplit_once(')')
        .ok_or_else(|| invalid("missing process name"))?;
    let mut times = fields.split_ascii_whitespace().skip(11);
    let mut total = 0_u64;
    for _ in 0..if include_reaped { 4 } else { 2 } {
        let value = times
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| invalid("missing process CPU time"))?;
        total = total
            .checked_add(value)
            .ok_or_else(|| invalid("CPU time overflow"))?;
    }
    Ok(total)
}

impl Supervisor {
    /// Sample cumulative Linux CPU time for a **dedicated** supervisor and its
    /// workers. Take a difference across two settled snapshots. This includes
    /// all threads and all reaped children of the supervisor, so use external
    /// accounting if it also runs the load generator or owns unrelated children.
    ///
    /// Reads procfs sequentially at clock-tick precision. No attempt may be
    /// pending and every installed worker must be live. Use multi-second
    /// windows, never interpret this as a short per-connection CPU measurement.
    pub fn cpu_time(&mut self) -> io::Result<Duration> {
        if self.pending.is_some() {
            return Err(invalid("measure CPU at a settled pool boundary"));
        }
        let mut total = ticks(&std::fs::read_to_string("/proc/self/stat")?, true)?;
        for process in self.workers.iter_mut().flatten() {
            process.alive()?;
            let stat = std::fs::read_to_string(format!("/proc/{}/stat", process.pid()))?;
            total = total
                .checked_add(ticks(&stat, false)?)
                .ok_or_else(|| invalid("CPU time overflow"))?;
            process.alive()?;
        }
        let hz = rustix::param::clock_ticks_per_second();
        Duration::try_from_secs_f64(total as f64 / hz as f64)
            .map_err(|_| invalid("unrepresentable CPU duration"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounting_separates_running_and_waited_children() -> io::Result<()> {
        let stat = "20 (a) b) R 1 2 3 4 5 6 7 8 9 10 111 222 333 444 555";
        assert_eq!(ticks(stat, false)?, 333);
        assert_eq!(ticks(stat, true)?, 1110);
        assert!(ticks("20 (a) R 1", true).is_err());
        Ok(())
    }
}
