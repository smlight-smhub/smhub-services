//! CPU, memory, swap, load, uptime and storage, read from `/proc` and `statvfs`.

use std::sync::atomic::Ordering;

use serde::Serialize;

use crate::{Sys, lock};

/// One reading of `/proc/stat`'s total line.
#[derive(Debug, Clone, Copy)]
pub struct CpuSample {
    busy: u64,
    total: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Usage {
    pub total: u64,
    pub used: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Storage {
    pub id: &'static str,
    pub path: String,
    pub total: u64,
    pub used: u64,
}

/// A mark on the processor's temperature scale.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SocLimit {
    /// In °C.
    pub temperature: f64,
    /// The OS stops the hub there. At the others it only notes that the mark was passed.
    pub critical: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Metrics {
    pub cpu_percent: f64,
    /// The processor chip's temperature in °C; `None` where the OS has no sensor for it.
    pub soc_temperature: Option<f64>,
    /// Its limits as the OS has them, lowest first. Empty without the sensor, and while the live
    /// details are off: only their chart shows them.
    pub soc_limits: Vec<SocLimit>,
    pub load: [f64; 3],
    pub memory: Usage,
    pub swap: Usage,
    pub uptime_s: f64,
    pub storage: Vec<Storage>,
    /// Whether `traffic` and `programs` are read at all; both are empty when not.
    pub live_details: bool,
    pub traffic: Vec<crate::traffic::Traffic>,
    /// Memory and CPU per service, the largest first.
    pub programs: Vec<crate::programs::Program>,
}

fn cpu_sample(text: &str) -> Option<CpuSample> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let v: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    if v.len() < 4 {
        return None;
    }
    let idle = v[3] + v.get(4).copied().unwrap_or(0);
    let total: u64 = v.iter().take(8).sum();
    Some(CpuSample { busy: total.saturating_sub(idle), total })
}

fn meminfo(text: &str) -> (Usage, Usage) {
    let get = |k: &str| -> u64 {
        text.lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024
    };
    let total = get("MemTotal:");
    let available = get("MemAvailable:");
    let st = get("SwapTotal:");
    let sf = get("SwapFree:");
    (Usage { total, used: total.saturating_sub(available) }, Usage { total: st, used: st.saturating_sub(sf) })
}

/// The sensor's range; a value outside it is no reading.
const SOC_RANGE: std::ops::RangeInclusive<f64> = -40.0..=125.0;
/// Trip points read from the thermal zone at most; today's OS has three.
const MAX_LIMITS: usize = 8;

/// A temperature in °C from a file of the thermal zone, which holds thousandths of a degree.
fn soc_degrees(file: &std::path::Path) -> Option<f64> {
    let milli: f64 = crate::fsx::read_trim(file)?.parse().ok()?;
    let t = (milli / 100.0).round() / 10.0;
    SOC_RANGE.contains(&t).then_some(t)
}

/// The zone's trip points, lowest first. One that is switched off has a temperature outside the
/// sensor's range and is left out.
fn soc_limits(zone: &std::path::Path) -> Vec<SocLimit> {
    let mut limits: Vec<SocLimit> = (0..MAX_LIMITS)
        .map_while(|n| Some((n, crate::fsx::read_trim(&zone.join(format!("trip_point_{n}_type")))?)))
        .filter_map(|(n, kind)| Some(SocLimit { temperature: soc_degrees(&zone.join(format!("trip_point_{n}_temp")))?, critical: kind == "critical" }))
        .collect();
    limits.sort_by(|a, b| a.temperature.total_cmp(&b.temperature));
    limits
}

impl Sys {
    /// The kernel's thermal zone of the type `soc-thermal` (its number is not fixed). OS 1.0.2 and
    /// older do not have it.
    fn soc_zone(&self) -> Option<std::path::PathBuf> {
        std::fs::read_dir(self.p("/sys/class/thermal"))
            .ok()?
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("thermal_zone"))
            .map(|e| e.path())
            .find(|z| crate::fsx::read_trim(&z.join("type")).as_deref() == Some("soc-thermal"))
    }

    /// Whether something is mounted exactly at `mount_point`.
    pub fn is_mounted(&self, mount_point: &str) -> bool {
        std::fs::read_to_string(self.p("/proc/mounts"))
            .map(|t| t.lines().any(|l| l.split_whitespace().nth(1) == Some(mount_point)))
            .unwrap_or(false)
    }

    fn storage(&self, id: &'static str, path: &str) -> Option<Storage> {
        if self.is_live() && !self.is_mounted(path) {
            return None;
        }
        let st = nix::sys::statvfs::statvfs(&self.p(path)).ok()?;
        let frag = st.fragment_size();
        let total = st.blocks() * frag;
        let free = st.blocks_available() * frag;
        Some(Storage { id, path: path.to_owned(), total, used: total.saturating_sub(free) })
    }

    /// Read the traffic and the programs with the metrics, or leave both out. Off also drops what
    /// was kept for them, so the first reading after turning it on again starts afresh.
    pub fn set_live_details(&self, on: bool) {
        self.live_details.store(on, Ordering::Relaxed);
        if !on {
            *lock(&self.traffic_prev) = None;
            *lock(&self.programs_prev) = None;
        }
    }

    /// Current metrics. CPU use is measured since the previous call (or since boot).
    pub fn metrics(&self) -> Metrics {
        let stat = std::fs::read_to_string(self.p("/proc/stat")).unwrap_or_default();
        let now = cpu_sample(&stat);
        let cpu_percent = {
            let mut prev = lock(&self.metrics_prev);
            let pct = match (*prev, now) {
                (Some(p), Some(n)) if n.total > p.total => {
                    (n.busy.saturating_sub(p.busy)) as f64 * 100.0 / (n.total - p.total) as f64
                }
                (_, Some(n)) if n.total > 0 => n.busy as f64 * 100.0 / n.total as f64,
                _ => 0.0,
            };
            *prev = now;
            (pct * 10.0).round() / 10.0
        };
        let load_text = std::fs::read_to_string(self.p("/proc/loadavg")).unwrap_or_default();
        let lv: Vec<f64> = load_text.split_whitespace().take(3).filter_map(|v| v.parse().ok()).collect();
        let load = [lv.first().copied().unwrap_or(0.0), lv.get(1).copied().unwrap_or(0.0), lv.get(2).copied().unwrap_or(0.0)];
        let (memory, swap) = meminfo(&std::fs::read_to_string(self.p("/proc/meminfo")).unwrap_or_default());
        let storage = [self.storage("user", "/mnt/user"), self.storage("sdcard", "/mnt/sdcard")].into_iter().flatten().collect();
        let live_details = self.live_details.load(Ordering::Relaxed);
        let (traffic, programs) = if live_details { (self.traffic(), self.programs(now.map(|n| n.total))) } else { (Vec::new(), Vec::new()) };
        let zone = self.soc_zone();
        let soc_temperature = zone.as_deref().and_then(|z| soc_degrees(&z.join("temp")));
        let soc_limits = zone.as_deref().filter(|_| live_details).map(soc_limits).unwrap_or_default();
        Metrics { cpu_percent, soc_temperature, soc_limits, load, memory, swap, uptime_s: self.uptime(), storage, live_details, traffic, programs }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc() {
        let s = cpu_sample("cpu  100 0 100 700 100 0 0 0 0 0\ncpu0 1 2 3 4\n");
        assert_eq!(s.map(|s| (s.busy, s.total)), Some((200, 1000)));
        let (m, sw) = meminfo("MemTotal: 1000 kB\nMemAvailable: 400 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n");
        assert_eq!((m.total, m.used, sw.total), (1_024_000, 614_400, 0));
    }

    #[test]
    fn soc_temperature_by_the_zones_type() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("smhub-metrics-temp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("sys/class/thermal");
        let sys = Sys::new(&root, None);
        // an OS without the sensor: no value, and no error
        assert_eq!(sys.metrics().soc_temperature, None);
        for (n, kind, temp) in [("thermal_zone0", "battery", "21000"), ("thermal_zone1", "soc-thermal", "59828"), ("cooling_device0", "soc-thermal", "1")] {
            std::fs::create_dir_all(dir.join(n))?;
            std::fs::write(dir.join(n).join("type"), format!("{kind}\n"))?;
            std::fs::write(dir.join(n).join("temp"), format!("{temp}\n"))?;
        }
        assert_eq!(sys.metrics().soc_temperature, Some(59.8));
        // what the sensor cannot mean is no reading
        for (text, want) in [("-5250\n", Some(-5.3)), ("125000\n", Some(125.0)), ("126000\n", None), ("-41000\n", None), ("\n", None), ("n/a\n", None)] {
            std::fs::write(dir.join("thermal_zone1/temp"), text)?;
            assert_eq!(sys.metrics().soc_temperature, want, "{text:?}");
        }
        std::fs::remove_dir_all(&root)
    }

    #[test]
    fn soc_limits_are_the_zones_trip_points() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("smhub-metrics-limits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let zone = root.join("sys/class/thermal/thermal_zone0");
        let sys = Sys::new(&root, None);
        sys.live_details.store(true, Ordering::Relaxed);
        assert_eq!(sys.metrics().soc_limits, []);
        std::fs::create_dir_all(&zone)?;
        std::fs::write(zone.join("type"), "soc-thermal\n")?;
        std::fs::write(zone.join("temp"), "55100\n")?;
        assert_eq!(sys.metrics().soc_limits, [], "a sensor without limits");
        // in the kernel's order, which need not be by temperature; number 3 is switched off
        for (n, kind, temp) in [(0, "critical", "115000"), (1, "passive", "95000"), (2, "passive", "105000"), (3, "passive", "-274000"), (4, "hot", "n/a")] {
            std::fs::write(zone.join(format!("trip_point_{n}_type")), format!("{kind}\n"))?;
            std::fs::write(zone.join(format!("trip_point_{n}_temp")), format!("{temp}\n"))?;
        }
        let limit = |temperature, critical| SocLimit { temperature, critical };
        assert_eq!(sys.metrics().soc_limits, [limit(95.0, false), limit(105.0, false), limit(115.0, true)]);
        // only the chart of the live details shows them
        sys.live_details.store(false, Ordering::Relaxed);
        let m = sys.metrics();
        assert_eq!((m.soc_temperature, m.soc_limits), (Some(55.1), Vec::new()));
        std::fs::remove_dir_all(&root)
    }

    #[test]
    fn live_details_off_reads_neither_traffic_nor_programs() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("smhub-metrics-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("proc/net"))?;
        std::fs::write(root.join("proc/stat"), "cpu  100 0 100 700 100 0 0 0 0 0\n")?;
        std::fs::write(root.join("proc/meminfo"), "MemTotal: 1000 kB\nMemAvailable: 400 kB\n")?;
        let dev = "Inter-| Receive | Transmit\n face |bytes\n  eth0: 1000 2 0 0 0 0 0 0 500 1 0 0 0 0 0 0\n";
        std::fs::write(root.join("proc/net/dev"), dev)?;
        let sys = Sys::new(&root, None);
        // off unless turned on
        let m = sys.metrics();
        assert!(!m.live_details && m.traffic.is_empty() && m.programs.is_empty());
        sys.set_live_details(true);
        let m = sys.metrics();
        assert!(m.live_details);
        assert_eq!(m.traffic.len(), 1);
        assert!(lock(&sys.traffic_prev).is_some() && lock(&sys.programs_prev).is_some());
        // off: the rest of the metrics stays, and nothing is kept for the two
        sys.set_live_details(false);
        let m = sys.metrics();
        assert!(!m.live_details && m.traffic.is_empty() && m.programs.is_empty());
        assert_eq!((m.memory.total, m.memory.used), (1_024_000, 614_400));
        assert!(lock(&sys.traffic_prev).is_none() && lock(&sys.programs_prev).is_none());
        // on again: totals at once, a rate only from the second reading
        sys.set_live_details(true);
        let m = sys.metrics();
        assert_eq!(m.traffic.first().map(|t| (t.rx_bytes, t.rx_rate)), Some((1000, None)));
        std::fs::remove_dir_all(&root)
    }
}
