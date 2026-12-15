//! Host capability detection used to size parallel work.

use std::fs;

/// Detected CPU and memory budget for the current host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resources {
    pub cpus: usize,
    pub memory_mb: Option<u64>,
    /// Maximum number of rustc/ninja jobs that should run at once.
    pub jobs: usize,
    /// Codegen units for large crates on the critical path.
    pub codegen_units: usize,
}

impl Resources {
    pub fn detect() -> Self {
        let cpus = std::thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(4)
            .max(1);
        let memory_mb = available_memory_mb();
        let jobs = std::env::var("RMAKE_JOBS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| *value > 0)
            .unwrap_or_else(|| {
                let memory_limit = memory_mb
                    .map(|memory| (memory / 768).max(1) as usize)
                    .unwrap_or(cpus);
                cpus.min(memory_limit).max(1)
            });
        let codegen_units = std::env::var("RMAKE_DYNAMIC_CODEGEN_UNITS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| *value > 0)
            .unwrap_or_else(|| (cpus * 4).clamp(4, 16));
        Resources {
            cpus,
            memory_mb,
            jobs,
            codegen_units,
        }
    }

    /// Depth for the pool that runs final links. Keep half the cores free for
    /// codegen while a heavy link is in flight.
    pub fn link_pool_depth(&self) -> usize {
        (self.cpus / 2).max(1)
    }
}

/// Read `MemAvailable` from `/proc/meminfo`. Returns `None` off Linux or when
/// the file cannot be parsed.
fn available_memory_mb() -> Option<u64> {
    let content = fs::read_to_string("/proc/meminfo").ok()?;
    for line in content.lines() {
        let Some(rest) = line.strip_prefix("MemAvailable:") else {
            continue;
        };
        let kilobytes = rest
            .split_whitespace()
            .next()
            .and_then(|value| value.parse::<u64>().ok())?;
        return Some(kilobytes / 1024);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_at_least_one_cpu_and_job() {
        let resources = Resources::detect();
        assert!(resources.cpus >= 1);
        assert!(resources.jobs >= 1);
        assert!((4..=16).contains(&resources.codegen_units));
        assert!(resources.link_pool_depth() >= 1);
    }

    #[test]
    fn parses_linux_meminfo() {
        let content = "MemTotal:       16000000 kB\nMemAvailable:    8000000 kB\n";
        let available = content
            .lines()
            .find_map(|line| line.strip_prefix("MemAvailable:"))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .map(|kilobytes| kilobytes / 1024);
        assert_eq!(available, Some(7812));
    }
}
