//! Processor time and memory of the server, from the kernel's own counters.

use std::fs;

use tokio::time::Instant;

/// Ticks of `/proc/stat` in a second.
const TICKS: f64 = 100.0;

/// Time of one processor in ticks.
#[derive(Debug, Default, Clone, Copy)]
pub struct Core {
    pub busy: f64,
    /// The part of `busy` that handled network packets.
    pub interrupts: f64,
    /// Time that the host gave to other machines.
    pub steal: f64,
    pub idle: f64,
}

impl Core {
    fn since(self, before: Self) -> Self {
        Self {
            busy: self.busy - before.busy,
            interrupts: self.interrupts - before.interrupts,
            steal: self.steal - before.steal,
            idle: self.idle - before.idle,
        }
    }

    pub fn percent(self, part: f64) -> f64 {
        100.0 * part / (self.busy + self.steal + self.idle)
    }
}

/// Microseconds in `ticks`.
pub fn microseconds(ticks: f64) -> f64 {
    ticks / TICKS * 1e6
}

/// Counters at one moment.
#[derive(Debug)]
pub struct Snapshot {
    at: Instant,
    /// Processor time of the server's cgroup in microseconds: all of it, in the
    /// program and in the kernel.
    server: [f64; 3],
    cores: Vec<Core>,
}

/// What changed between two moments.
#[derive(Debug)]
pub struct Usage {
    pub seconds: f64,
    pub server: [f64; 3],
    pub cores: Vec<Core>,
}

impl Snapshot {
    pub fn now(group: &str) -> Self {
        let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
        let times = read(&format!("{group}/cpu.stat"));
        let time = |name: &str| {
            let value = times.lines().find_map(|line| line.strip_prefix(name));
            value.and_then(|text| text.trim().parse().ok())
        };
        let cores = read("/proc/stat");
        let cores = cores.lines().filter_map(|line| {
            let (name, times) = line.split_once(' ')?;
            name.strip_prefix("cpu")?.parse::<usize>().ok()?;
            let times: Vec<f64> = times.split(' ').filter_map(|t| t.parse().ok()).collect();
            let [user, nice, system, idle, waiting, hard, soft, steal, ..] = times[..] else {
                return None;
            };
            Some(Core {
                busy: user + nice + system + hard + soft,
                interrupts: hard + soft,
                steal,
                idle: idle + waiting,
            })
        });
        Self {
            at: Instant::now(),
            server: ["usage_usec", "user_usec", "system_usec"]
                .map(|name| time(name).unwrap_or_default()),
            cores: cores.collect(),
        }
    }

    pub fn since(&self, before: &Self) -> Usage {
        let cores = self.cores.iter().zip(&before.cores);
        Usage {
            seconds: (self.at - before.at).as_secs_f64(),
            server: [0, 1, 2].map(|index| self.server[index] - before.server[index]),
            cores: cores.map(|(now, before)| now.since(*before)).collect(),
        }
    }
}

/// Memory of all processes in a cgroup in MiB. Shared pages count once.
pub fn memory(group: &str) -> f64 {
    let processes = fs::read_to_string(format!("{group}/cgroup.procs")).unwrap_or_default();
    let of = |process: &str| -> Option<f64> {
        let text = fs::read_to_string(format!("/proc/{process}/smaps_rollup")).ok()?;
        let line = text.lines().find_map(|line| line.strip_prefix("Pss:"))?;
        line.split_whitespace().next()?.parse().ok()
    };
    processes.lines().filter_map(of).sum::<f64>() / 1024.0
}
