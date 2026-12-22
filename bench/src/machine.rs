//! Processor time and memory, read from `/proc` on Linux and `ps` elsewhere.

use std::fs;
use std::process::Command;
use std::time::Duration;

use crate::Error;

/// Linux reports processor time in hundredths of a second.
const TICK: Duration = Duration::from_millis(10);

/// Output of a program, or `unknown` if it fails.
pub fn output(program: &str, arguments: &[&str]) -> String {
    Command::new(program)
        .args(arguments)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map_or_else(
            || "unknown".into(),
            |output| String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        )
}

/// A server's process and its direct children. nginx serves traffic from children.
fn family(process: u32) -> Vec<u32> {
    let children = output("pgrep", &["-P", &process.to_string()]);
    let children = children.lines().filter_map(|child| child.parse().ok());
    std::iter::once(process).chain(children).collect()
}

/// Resident memory of a server in MiB.
#[derive(Debug, Clone, Copy, Default)]
pub struct Memory {
    /// Sum over its processes. Pages that they share count more than once.
    pub resident: f64,
    /// The same with each shared page divided between its users. Only on Linux.
    pub proportional: Option<f64>,
}

/// Read the memory of a server.
///
/// # Errors
///
/// Returns an error if the process has stopped.
pub fn memory(process: u32) -> Result<Memory, Error> {
    let mut resident = 0.0;
    let mut proportional = cfg!(target_os = "linux").then_some(0.0);
    for process in family(process) {
        let size = output("ps", &["-o", "rss=", "-p", &process.to_string()]);
        // A child may stop between the two commands.
        resident += size.parse::<f64>().unwrap_or_default() / 1024.0;
        if let Some(total) = &mut proportional {
            let details = fs::read_to_string(format!("/proc/{process}/smaps_rollup"));
            *total += shared_size(&details.unwrap_or_default()) / 1024.0;
        }
    }
    if resident == 0.0 {
        return Err("the process has stopped".into());
    }
    Ok(Memory {
        resident,
        proportional,
    })
}

fn shared_size(details: &str) -> f64 {
    details
        .lines()
        .find_map(|line| line.strip_prefix("Pss:"))
        .and_then(|size| size.trim().trim_end_matches(" kB").parse().ok())
        .unwrap_or_default()
}

/// Processor time a server has used so far.
///
/// # Errors
///
/// Returns an error if the process has stopped.
pub fn cpu_time(process: u32) -> Result<Duration, Error> {
    let mut total = Duration::ZERO;
    for process in family(process) {
        total += if cfg!(target_os = "linux") {
            process_ticks(&fs::read_to_string(format!("/proc/{process}/stat"))?)? * TICK
        } else {
            clock(&output("ps", &["-o", "time=", "-p", &process.to_string()]))?
        };
    }
    Ok(total)
}

/// User and system time from `/proc/<process>/stat`.
fn process_ticks(stat: &str) -> Result<u32, Error> {
    // The second field is the program's name, which may contain spaces.
    let (_, fields) = stat.rsplit_once(") ").ok_or("unknown stat format")?;
    let fields: Vec<_> = fields.split(' ').collect();
    let [user, system] = fields.get(11..13).ok_or("unknown stat format")? else {
        return Err("unknown stat format".into());
    };
    Ok(user.parse::<u32>()? + system.parse::<u32>()?)
}

/// `ps` time, which is `[hours:]minutes:seconds`.
fn clock(time: &str) -> Result<Duration, Error> {
    let seconds = time.split(':').try_fold(0.0, |total, part| {
        part.parse::<f64>().map(|part| total * 60.0 + part)
    })?;
    Ok(Duration::from_secs_f64(seconds))
}

/// How busy a whole machine was, in percent of all its processors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Usage {
    /// Time spent on any work.
    pub busy: f64,
    /// Time the host gave to other virtual machines.
    pub stolen: f64,
}

/// Totals since the machine started. Only Linux provides them.
#[derive(Debug, Clone, Copy)]
pub struct Snapshot {
    total: u64,
    idle: u64,
    stolen: u64,
}

impl Snapshot {
    /// Read the totals, or `None` on other systems.
    pub fn now() -> Option<Self> {
        Self::parse(&fs::read_to_string("/proc/stat").ok()?)
    }

    fn parse(stat: &str) -> Option<Self> {
        // user nice system idle iowait irq softirq steal
        let fields: Vec<u64> = stat
            .lines()
            .next()?
            .split_whitespace()
            .skip(1)
            .take(8)
            .map(|field| field.parse().ok())
            .collect::<Option<_>>()?;
        Some(Self {
            total: fields.iter().sum(),
            idle: fields.get(3)? + fields.get(4)?,
            stolen: *fields.get(7)?,
        })
    }

    /// Use of the machine since an earlier snapshot.
    pub fn since(self, earlier: Self) -> Usage {
        #[expect(clippy::cast_precision_loss, reason = "far below 2^52 ticks")]
        let share = |now: u64, before: u64| {
            100.0 * now.saturating_sub(before) as f64
                / self.total.saturating_sub(earlier.total).max(1) as f64
        };
        let stolen = share(self.stolen, earlier.stolen);
        Usage {
            busy: 100.0 - share(self.idle, earlier.idle) - stolen,
            stolen,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_formats_of_linux_and_ps() {
        let stat = "12 (a b) c) S 1 12 12 0 -1 4194560 100 0 0 0 250 50 7 8 20 0";
        assert_eq!(process_ticks(stat).unwrap(), 300);
        assert_eq!(
            clock("1:02:03.50").unwrap(),
            Duration::from_millis(3_723_500)
        );
        assert!((shared_size("Rss: 9 kB\nPss:    2048 kB\nPss_Dirty: 1 kB") - 2048.0).abs() < 0.1);
    }

    #[test]
    fn stolen_time_is_neither_busy_nor_idle() {
        let before = Snapshot::parse("cpu  100 0 100 800 0 0 0 0 0 0\n").unwrap();
        let after = Snapshot::parse("cpu  130 0 110 840 10 0 0 10 0 0\n").unwrap();
        let usage = after.since(before);
        assert!((usage.busy - 40.0).abs() < 0.1, "{usage:?}");
        assert!((usage.stolen - 10.0).abs() < 0.1, "{usage:?}");
    }
}
