//! Bytes received and sent per interface, read from `/proc/net/dev` in the metrics tick, with
//! the rate since the previous reading.

use std::time::{Duration, Instant};

use serde::Serialize;

use crate::{Sys, lock};

/// At most this many interfaces, in the file's order.
pub const MAX_INTERFACES: usize = 16;
/// A rate needs a previous reading at most this old; an average over minutes says nothing.
pub const MAX_GAP: Duration = Duration::from_secs(10);

/// One interface's counters at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Counters {
    pub name: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

/// The previous reading, kept on `Sys` between calls.
#[derive(Debug, Clone)]
pub struct Reading {
    at: Instant,
    counters: Vec<Counters>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Traffic {
    pub name: String,
    /// Totals since the interface came up, as the kernel counts them.
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    /// Bytes per second since the previous reading; `None` when there is no usable one.
    pub rx_rate: Option<f64>,
    pub tx_rate: Option<f64>,
}

/// Parse `/proc/net/dev`: two header lines, then `name: rx_bytes rx_packets … tx_bytes …`
/// (received bytes is the first number after the colon, sent bytes the ninth). `lo` is left out.
pub fn parse(text: &str) -> Vec<Counters> {
    text.lines()
        .skip(2)
        .filter_map(|line| {
            let (name, rest) = line.split_once(':')?;
            let name = name.trim();
            if name.is_empty() || name == "lo" {
                return None;
            }
            let mut v = rest.split_whitespace().map(str::parse::<u64>);
            let rx_bytes = v.next()?.ok()?;
            let tx_bytes = v.nth(7)?.ok()?;
            Some(Counters { name: name.to_owned(), rx_bytes, tx_bytes })
        })
        .take(MAX_INTERFACES)
        .collect()
}

fn rate(prev: u64, now: u64, secs: f64) -> Option<f64> {
    let delta = now.checked_sub(prev)?;
    Some((delta as f64 / secs).round())
}

/// Traffic at `at` from `counters`, with rates against `prev` where it allows one.
pub fn with_rates(prev: Option<&Reading>, at: Instant, counters: &[Counters]) -> Vec<Traffic> {
    let secs = prev
        .map(|p| at.saturating_duration_since(p.at))
        .filter(|d| !d.is_zero() && *d <= MAX_GAP)
        .map(|d| d.as_secs_f64());
    counters
        .iter()
        .map(|c| {
            let before = secs.and_then(|s| Some((s, prev?.counters.iter().find(|p| p.name == c.name)?)));
            let (rx_rate, tx_rate) = match before {
                Some((s, p)) => (rate(p.rx_bytes, c.rx_bytes, s), rate(p.tx_bytes, c.tx_bytes, s)),
                None => (None, None),
            };
            Traffic { name: c.name.clone(), rx_bytes: c.rx_bytes, tx_bytes: c.tx_bytes, rx_rate, tx_rate }
        })
        .collect()
}

impl Sys {
    /// Traffic per interface. The previous reading is shared by every caller, so a request
    /// between two ticks only shortens one interval.
    pub fn traffic(&self) -> Vec<Traffic> {
        let counters = parse(&std::fs::read_to_string(self.p("/proc/net/dev")).unwrap_or_default());
        let at = Instant::now();
        let mut prev = lock(&self.traffic_prev);
        let out = with_rates(prev.as_ref(), at, &counters);
        *prev = Some(Reading { at, counters });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEV: &str = "Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:  123456     100    0    0    0     0          0         0   123456     100    0    0    0     0       0          0
  eth0: 1000000    2000    0    0    0     0          0        10   200000    1500    0    0    0     0       0          0
 wlan0:    5000      40    0    0    0     0          0         0     3000      30    0    0    0     0       0          0
";

    fn reading(at: Instant, rx: u64, tx: u64) -> Reading {
        Reading { at, counters: vec![Counters { name: "eth0".into(), rx_bytes: rx, tx_bytes: tx }] }
    }

    #[test]
    fn parses_proc_net_dev() {
        let c = parse(DEV);
        assert_eq!(
            c,
            vec![
                Counters { name: "eth0".into(), rx_bytes: 1_000_000, tx_bytes: 200_000 },
                Counters { name: "wlan0".into(), rx_bytes: 5000, tx_bytes: 3000 },
            ]
        );
        // Old kernels write no space after the colon.
        assert_eq!(parse("a\nb\neth0:7 0 0 0 0 0 0 0 9 0 0 0 0 0 0 0\n")[0].tx_bytes, 9);
        assert!(parse("a\nb\neth0: 1 2 3\n").is_empty());
    }

    #[test]
    fn keeps_sixteen_interfaces() {
        let mut text = String::from("h1\nh2\n");
        for i in 0..17 {
            text.push_str(&format!("veth{i}: 1 0 0 0 0 0 0 0 2 0 0 0 0 0 0 0\n"));
        }
        let c = parse(&text);
        assert_eq!(c.len(), MAX_INTERFACES);
        assert_eq!(c[15].name, "veth15");
    }

    #[test]
    fn rates_over_three_seconds() {
        let t0 = Instant::now();
        let prev = reading(t0, 1_000_000, 200_000);
        let now = [Counters { name: "eth0".into(), rx_bytes: 1_300_000, tx_bytes: 200_150 }];
        let t = with_rates(Some(&prev), t0 + Duration::from_secs(3), &now);
        assert_eq!((t[0].rx_rate, t[0].tx_rate), (Some(100_000.0), Some(50.0)));
        assert_eq!((t[0].rx_bytes, t[0].tx_bytes), (1_300_000, 200_150));
    }

    #[test]
    fn no_rate_without_a_usable_reading() {
        let t0 = Instant::now();
        let now = [
            Counters { name: "eth0".into(), rx_bytes: 500, tx_bytes: 300_000 },
            Counters { name: "wlan0".into(), rx_bytes: 10, tx_bytes: 10 },
        ];
        // First reading.
        let t = with_rates(None, t0, &now);
        assert_eq!((t[0].rx_rate, t[0].tx_rate), (None, None));
        // Received went backwards (the interface was reset); sent still counts. wlan0 is new.
        let t = with_rates(Some(&reading(t0, 1_000_000, 200_000)), t0 + Duration::from_secs(3), &now);
        assert_eq!((t[0].rx_rate, t[0].tx_rate), (None, Some(33_333.0)));
        assert_eq!((t[1].rx_rate, t[1].tx_rate), (None, None));
        // The previous reading is 11 s old.
        let now = [Counters { name: "eth0".into(), rx_bytes: 2_000_000, tx_bytes: 300_000 }];
        let t = with_rates(Some(&reading(t0, 1_000_000, 200_000)), t0 + Duration::from_secs(11), &now);
        assert_eq!((t[0].rx_rate, t[0].tx_rate), (None, None));
        // No time passed.
        let t = with_rates(Some(&reading(t0, 1_000_000, 200_000)), t0, &now);
        assert_eq!(t[0].rx_rate, None);
    }

    #[test]
    fn reads_and_keeps_the_previous_reading() {
        let root = std::env::temp_dir().join(format!("smhub-traffic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("proc/net")).unwrap_or_default();
        std::fs::write(root.join("proc/net/dev"), DEV).unwrap_or_default();
        let sys = Sys::new(&root, None);
        let first = sys.traffic();
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].rx_rate, None);
        let second = sys.traffic();
        assert_eq!(second[0].rx_rate, Some(0.0));
        let _ = std::fs::remove_dir_all(&root);
    }
}
