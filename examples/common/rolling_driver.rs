//! Local stdin fixture for the packaged checks. All test clients use loopback.
//! Never expose this command loop as a management endpoint.

use crate::{BUDGET, PROFILE, build};
use live_handoff::supervisor::{Phase, Supervisor, Ticket};
#[cfg(feature = "telemetry")]
use live_handoff::telemetry::{CpuWindow, Telemetry};
use std::io::{self, BufRead, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

struct Driver<'a> {
    pool: Supervisor,
    a: &'a Path,
    b: &'a Path,
    last: u64,
    window: Option<(Instant, Duration, bool)>,
    #[cfg(feature = "telemetry")]
    metrics: Telemetry,
}

impl Driver<'_> {
    fn ticket(&self) -> io::Result<Ticket> {
        self.pool
            .pending()
            .map(|(ticket, _)| ticket)
            .ok_or_else(|| io::Error::other("no pending attempt"))
    }

    fn command(&mut self, line: &str) -> io::Result<String> {
        let mut result = String::new();
        match line.split_whitespace().collect::<Vec<_>>().as_slice() {
            ["prepare", slot, target, mode] => {
                let slot = slot.parse().map_err(|_| io::Error::other("bad slot"))?;
                let mut cmd = build(if *target == "A" { self.a } else { self.b });
                if *mode == "slow" {
                    cmd.env(
                        "ROLLING_SLOW_INIT",
                        std::env::var_os("ROLLING_BARRIER")
                            .ok_or_else(|| io::Error::other("missing warmup barrier"))?,
                    );
                }
                self.last += 1;
                let ticket = self.pool.prepare(slot, self.last, cmd, BUDGET)?;
                result = format!(
                    "{} {} {}",
                    ticket.successor.id, ticket.source_pid, ticket.successor_pid
                );
            }
            ["park"] => result = self.pool.park(self.ticket()?)?.to_string(),
            ["release"] => self.pool.release(self.ticket()?)?,
            ["recover"] => self.pool.recover(self.ticket()?, BUDGET)?,
            ["abort"] => self.pool.abort(self.ticket()?, BUDGET)?,
            ["apply"] => result = self.pool.apply(self.ticket()?)?.to_string(),
            ["stop"] => self.pool.stop(self.ticket()?)?,
            ["restart"] => {
                self.last += 1;
                let slot = self.pool.start(self.last, build(self.a), BUDGET)?;
                result = format!("{slot} {}", self.last);
            }
            ["phase"] => result = format!("{:?}", self.pool.pending().map(|(_, phase)| phase)),
            ["stale"] => {
                let ticket = self.ticket()?;
                assert_eq!(self.pool.pending(), Some((ticket, Phase::Unconfirmed)));
                let mut wrong = [ticket; 6];
                wrong[0].slot += 1;
                wrong[1].source_pid += 1;
                wrong[2].successor_pid += 1;
                wrong[3].source.id += 1;
                wrong[4].successor.id += 1;
                wrong[5].successor.profile += 1;
                for mismatch in wrong {
                    assert!(self.pool.recover(mismatch, BUDGET).is_err());
                    assert!(self.pool.stop(mismatch).is_err());
                    assert_eq!(self.pool.pending(), Some((ticket, Phase::Unconfirmed)));
                }
            }
            ["begin", kind] => {
                self.window = Some((Instant::now(), self.pool.cpu_time()?, *kind == "control"));
            }
            ["end"] => {
                let (start, cpu, control) = self
                    .window
                    .take()
                    .ok_or_else(|| io::Error::other("missing window"))?;
                let delta = self
                    .pool
                    .cpu_time()?
                    .checked_sub(cpu)
                    .ok_or_else(|| io::Error::other("non-monotonic CPU time"))?;
                let wall = start.elapsed();
                #[cfg(feature = "telemetry")]
                let percent = self.metrics.record_cpu(
                    if control {
                        CpuWindow::Baseline
                    } else {
                        CpuWindow::Rollout
                    },
                    delta,
                    wall,
                )?;
                #[cfg(not(feature = "telemetry"))]
                let percent = {
                    let _ = control;
                    100.0 * delta.as_secs_f64() / wall.as_secs_f64()
                };
                result = format!("{} {} {percent:.6}", delta.as_nanos(), wall.as_nanos());
            }
            _ => return Err(io::Error::other("bad driver input")),
        }
        Ok(result)
    }
}

pub(super) fn run(a: &Path, b: &Path) -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    #[cfg(feature = "telemetry")]
    let observer = crate::host::Host::new("pool");
    #[cfg(feature = "telemetry")]
    let metrics = observer.metrics.clone();
    #[cfg(feature = "telemetry")]
    let (mut pool, mut acceptor) = metrics.supervisor(listener, PROFILE)?;
    #[cfg(not(feature = "telemetry"))]
    let (mut pool, mut acceptor) = Supervisor::new(listener, PROFILE)?;
    pool.start(1, build(a), BUDGET)?;
    pool.start(2, build(a), BUDGET)?;
    let mut driver = Driver {
        pool,
        a,
        b,
        last: 2,
        window: None,
        #[cfg(feature = "telemetry")]
        metrics,
    };
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let ingress = scope.spawn(|| -> io::Result<()> {
            while !stop.load(Ordering::Acquire) {
                match acceptor.accept() {
                    Ok(_) => (),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_micros(100))
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        });
        println!("{}", addr.port());
        let control = (|| -> io::Result<()> {
            io::stdout().flush()?;
            for line in io::stdin().lock().lines() {
                let line = line?;
                if line == "quit" {
                    break;
                }
                let start = Instant::now();
                match driver.command(&line) {
                    Ok(reply) => println!("OK {} {reply}", start.elapsed().as_nanos()),
                    Err(error) => println!("ERR {error}"),
                }
                io::stdout().flush()?;
            }
            Ok(())
        })();
        stop.store(true, Ordering::Release);
        let _wake = TcpStream::connect_timeout(&addr, Duration::from_secs(1))?;
        ingress.join().expect("accept thread")?;
        control
    })
}
