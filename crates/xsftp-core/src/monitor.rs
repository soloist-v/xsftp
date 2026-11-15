//! Read-only Linux host samples, independent of file transfers and terminal I/O.

use std::collections::HashMap;

use crate::error::{Error, Result};

pub use crate::fs::sftp::MonitorConnection;

pub(crate) fn command(full: bool) -> String {
    format!(
        "sh -c {} xsftp-monitor {}",
        crate::terminal::shell_quote(include_str!("monitor.sh")),
        if full { "full" } else { "live" }
    )
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemInfo {
    pub hostname: String,
    pub system: String,
    pub kernel: String,
    pub arch: String,
    pub cpu_model: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MemoryUsage {
    pub total: u64,
    pub used: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiskUsage {
    pub mount: String,
    pub total: u64,
    pub used: u64,
    pub percent: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NetworkRate {
    pub name: String,
    pub receive_bps: Option<u64>,
    pub transmit_bps: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub system: SystemInfo,
    pub uptime_seconds: f64,
    pub logical_cpus: usize,
    pub cpu_percent: Option<f64>,
    pub memory: Option<MemoryUsage>,
    pub disks: Vec<DiskUsage>,
    pub networks: Vec<NetworkRate>,
    pub default_interface: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Sample {
    uptime: f64,
    cpu: (u64, u64),
    cores: usize,
    memory: Option<MemoryUsage>,
    networks: HashMap<String, (u64, u64)>,
    default_interface: Option<String>,
    system: Option<SystemInfo>,
    disks: Option<Vec<DiskUsage>>,
}

pub(crate) fn parse(text: &str) -> Result<Sample> {
    if text.lines().any(|line| line == "__XSFTP_UNSUPPORTED__") {
        return Err(Error::MonitorUnsupported);
    }
    let mut sections = HashMap::<&str, Vec<&str>>::new();
    let mut section = "";
    let mut started = false;
    let mut ended = false;
    for line in text.lines() {
        if line == "__XSFTP_MONITOR_1__" {
            started = true;
            continue;
        }
        if !started {
            continue;
        }
        if line == "__END__" {
            ended = true;
            break;
        }
        if line.starts_with("__") && line.ends_with("__") {
            section = line;
            sections.entry(section).or_default();
        } else {
            sections.entry(section).or_default().push(line);
        }
    }
    if !started || !ended {
        return Err(Error::message("服务器监控数据不完整"));
    }
    let lines = |key| sections.get(key).map(Vec::as_slice).unwrap_or(&[]);
    let first = |key| lines(key).first().copied().unwrap_or("").trim().to_string();
    let uptime = first("__UPTIME__")
        .split_whitespace()
        .next()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .ok_or_else(|| Error::message("无法读取服务器运行时间"))?;
    let cpu_lines = lines("__CPU__");
    let counters: Vec<u64> = cpu_lines
        .iter()
        .find(|line| line.split_whitespace().next() == Some("cpu"))
        .map(|line| {
            line.split_whitespace()
                .skip(1)
                .take(8)
                .map(str::parse::<u64>)
                .collect::<std::result::Result<Vec<_>, _>>()
        })
        .transpose()
        .map_err(|_| Error::message("服务器 CPU 统计格式无效"))?
        .filter(|values| values.len() >= 4)
        .ok_or_else(|| Error::message("无法读取服务器 CPU 统计"))?;
    // Guest time is already counted in user/nice; summing only the first eight
    // counters avoids counting it twice. Treat iowait as idle, like top does.
    let total = counters
        .iter()
        .try_fold(0u64, |sum, value| sum.checked_add(*value))
        .ok_or_else(|| Error::message("服务器 CPU 统计溢出"))?;
    let idle = counters[3].saturating_add(counters.get(4).copied().unwrap_or(0));
    let cores = cpu_lines
        .iter()
        .filter(|line| {
            line.strip_prefix("cpu")
                .is_some_and(|tail| tail.starts_with(|c: char| c.is_ascii_digit()))
        })
        .count();
    let memory: HashMap<_, _> = lines("__MEMORY__")
        .iter()
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            Some((
                key,
                value
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()?
                    .checked_mul(1024)?,
            ))
        })
        .collect();
    let memory = memory
        .get("MemTotal")
        .copied()
        .filter(|total| *total > 0)
        .map(|total| {
            let available = memory.get("MemAvailable").copied().unwrap_or_else(|| {
                ["MemFree", "Buffers", "Cached", "SReclaimable"]
                    .iter()
                    .fold(0u64, |sum, key| {
                        sum.saturating_add(memory.get(key).copied().unwrap_or(0))
                    })
                    .saturating_sub(memory.get("Shmem").copied().unwrap_or(0))
            });
            MemoryUsage {
                total,
                used: total.saturating_sub(available),
            }
        });
    let networks = lines("__NETWORK__")
        .iter()
        .filter_map(|line| {
            let (name, values) = line.split_once(':')?;
            let name = name.trim();
            if name == "lo" || name.is_empty() {
                return None;
            }
            let values: Vec<_> = values.split_whitespace().collect();
            Some((
                name.to_string(),
                (values.first()?.parse().ok()?, values.get(8)?.parse().ok()?),
            ))
        })
        .collect::<HashMap<_, _>>();
    let default_interface = lines("__ROUTE__").iter().find_map(|line| {
        let values: Vec<_> = line.split_whitespace().collect();
        if values.get(1) == Some(&"00000000")
            && values.get(7) == Some(&"00000000")
            && u32::from_str_radix(values.get(3)?, 16).ok()? & 1 != 0
            && networks.contains_key(*values.first()?)
        {
            Some(values[0].to_string())
        } else {
            None
        }
    });
    let system = sections.contains_key("__SYSTEM__").then(|| {
        let os = lines("__SYSTEM__")
            .iter()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="))
            .or_else(|| {
                lines("__SYSTEM__")
                    .iter()
                    .find_map(|line| line.strip_prefix("NAME="))
            })
            .unwrap_or("Linux")
            .trim_matches(['\'', '"'])
            .to_string();
        SystemInfo {
            hostname: first("__HOST__"),
            system: os,
            kernel: first("__KERNEL__"),
            arch: first("__ARCH__"),
            cpu_model: first("__MODEL__"),
        }
    });
    let disks = sections.get("__DISKS__").map(|rows| {
        rows.iter()
            .filter_map(|line| {
                let values: Vec<_> = line.split_whitespace().collect();
                if values.len() < 6 {
                    return None;
                }
                let total = values[1].parse::<u64>().ok()?.checked_mul(1024)?;
                if total == 0 {
                    return None;
                }
                let percent = values[4].strip_suffix('%')?.parse::<f64>().ok()?;
                if !percent.is_finite() {
                    return None;
                }
                Some(DiskUsage {
                    mount: values[5..].join(" "),
                    total,
                    used: values[2].parse::<u64>().ok()?.checked_mul(1024)?,
                    percent: percent.clamp(0.0, 100.0),
                })
            })
            .collect()
    });
    Ok(Sample {
        uptime,
        cpu: (total, idle),
        cores,
        memory,
        networks,
        default_interface,
        system,
        disks,
    })
}

#[cfg(test)]
mod tests;

#[derive(Default)]
pub struct Sampler {
    previous: Option<Sample>,
    system: SystemInfo,
    disks: Vec<DiskUsage>,
}

impl Sampler {
    pub fn update(&mut self, sample: Sample) -> Stats {
        let previous = self
            .previous
            .as_ref()
            .filter(|old| sample.uptime > old.uptime);
        let cpu_percent = previous.and_then(|old| {
            let total = sample.cpu.0.checked_sub(old.cpu.0)?;
            let idle = sample.cpu.1.checked_sub(old.cpu.1)?;
            (total > 0 && idle <= total && old.cores == sample.cores)
                .then(|| 100.0 * (total - idle) as f64 / total as f64)
        });
        let mut networks: Vec<_> = sample
            .networks
            .iter()
            .map(|(name, &(received, transmitted))| {
                let rates = previous.and_then(|old| {
                    let (old_received, old_transmitted) = old.networks.get(name)?;
                    let elapsed = sample.uptime - old.uptime;
                    Some((
                        (received.checked_sub(*old_received)? as f64 / elapsed) as u64,
                        (transmitted.checked_sub(*old_transmitted)? as f64 / elapsed) as u64,
                    ))
                });
                NetworkRate {
                    name: name.clone(),
                    receive_bps: rates.map(|value| value.0),
                    transmit_bps: rates.map(|value| value.1),
                }
            })
            .collect();
        networks.sort_by(|a, b| a.name.cmp(&b.name));
        if let Some(system) = &sample.system {
            self.system = system.clone();
        }
        if let Some(disks) = &sample.disks {
            self.disks = disks.clone();
        }
        let stats = Stats {
            system: self.system.clone(),
            uptime_seconds: sample.uptime,
            logical_cpus: sample.cores,
            cpu_percent,
            memory: sample.memory.clone(),
            disks: self.disks.clone(),
            networks,
            default_interface: sample.default_interface.clone(),
        };
        self.previous = Some(sample);
        stats
    }
}
