//! What the host has: OS, CPUs, memory and disk, for enrollment facts and the inventory.

use std::path::Path;

use blok_cloud_core::types::HostFacts;

/// CPUs the agent may use.
pub fn cpus() -> f64 {
    std::thread::available_parallelism()
        .map_or(1.0, |n| f64::from(u32::try_from(n.get()).unwrap_or(1)))
}

/// `MemTotal` from `/proc/meminfo`, in MiB (0 when unknown).
pub fn mem_mb() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| parse_meminfo_kb(&text, "MemTotal:"))
        .map_or(0, |kb| kb / 1024)
}

fn parse_meminfo_kb(text: &str, key: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
}

/// Size of the filesystem holding `path`, in GiB (0 when unknown).
pub fn disk_gb(path: &Path) -> u64 {
    nix::sys::statvfs::statvfs(path).map_or(0, |s| {
        // `fsblkcnt_t` is `u32` on macOS and `u64` on 64-bit Linux.
        #[allow(clippy::useless_conversion)]
        let bytes = u64::from(s.blocks()).saturating_mul(s.fragment_size());
        bytes / (1024 * 1024 * 1024)
    })
}

/// `PRETTY_NAME` of `/etc/os-release` (or `linux`).
pub fn os_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_owned())
        })
        .unwrap_or_else(|| std::env::consts::OS.to_owned())
}

/// The enrollment facts of this host.
pub fn host_facts(data_dir: &Path) -> HostFacts {
    HostFacts {
        os: os_name(),
        arch: std::env::consts::ARCH.to_owned(),
        cpu: cpus(),
        mem_mb: mem_mb(),
        disk_gb: disk_gb(data_dir),
        agent_version: crate::AGENT_VERSION.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo_parses() {
        let text = "MemTotal:        8040424 kB\nMemFree: 1 kB\n";
        assert_eq!(parse_meminfo_kb(text, "MemTotal:"), Some(8_040_424));
    }
}
