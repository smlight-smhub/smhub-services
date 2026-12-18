//! Memory and CPU per OpenRC service, from one walk over `/proc/[pid]/stat`. The metrics tick
//! asks every 3 s; the walk runs at most every 10 s, and calls in between answer the last list
//! Opening a file under `/proc/[pid]` costs about a third of a millisecond on the hub whatever
//! the file, so a walk of its 150 processes costs far more than the rest of the tick. Half of
//! them are kernel threads, which belong to no service: they are read at a full walk, once a
//! minute, and skipped in between.
//!
//! A service's processes are its root processes, as OpenRC recorded them
//! (`Sys::service_root_pids`), and every descendant of those. Memory is the resident set the
//! kernel reports for each process (the hub's kernel has no `smaps`, so shared pages count in
//! each program). CPU is the ticks each process used since the previous reading over the ticks
//! of the whole system in the same time, the base of `Metrics::cpu_percent`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;

use crate::services::Procs;
use crate::{Sys, lock};

/// At most this many processes are read per tick; the walk stops there.
pub const MAX_PROCESSES: usize = 1024;
/// At most this many programs are listed, the largest first.
pub const MAX_PROGRAMS: usize = 32;
/// How far up the parent chain a process is followed to its service.
const MAX_DEPTH: usize = 64;
/// The walk runs at most this often; a call in between answers the last list.
pub const INTERVAL: Duration = Duration::from_secs(10);
/// CPU is measured against a previous walk at most this old (a page closed and opened again
/// much later would otherwise show an average over all that time).
const CPU_MAX_AGE: Duration = Duration::from_secs(60);
/// The services' root processes are read again when OpenRC's folders changed or one of them is
/// gone, and at least this often.
const ROOTS_MAX_AGE: Duration = Duration::from_secs(60);
/// A full walk, which reads the kernel threads too and learns which they are, runs this often.
const FULL_WALK_EVERY: Duration = Duration::from_secs(60);
/// The kernel's thread daemon: every kernel thread is its child.
const KTHREADD: u32 = 2;

/// One service's share of the hub.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Program {
    /// The OpenRC service.
    pub service: String,
    /// Resident memory of its processes, in bytes.
    pub memory: u64,
    /// Its share of the processor since the previous reading; `None` on the first reading or
    /// when none of its processes was there at the previous one.
    pub cpu_percent: Option<f64>,
    pub processes: u32,
}

/// The parts of `/proc/[pid]/stat` this module uses.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ProcStat {
    pid: u32,
    ppid: u32,
    /// `utime` + `stime`.
    ticks: u64,
    /// `starttime`: with the pid, tells a reused pid from the process that had it.
    start: u64,
    /// `rss`, in pages.
    rss: u64,
}

/// Each process's ticks at a walk, by `(pid, starttime)`.
type Ticks = HashMap<(u32, u64), u64>;

/// The last walk: when it ran, what it answered, the system's total ticks and each process's
/// ticks then, and the services' root processes. Holds only processes of that walk, so at most
/// `MAX_PROCESSES`.
#[derive(Debug)]
pub struct Prev {
    at: Instant,
    list: Vec<Program>,
    /// `None` when `/proc/stat` could not be read.
    total: Option<u64>,
    ticks: Ticks,
    roots: Roots,
    /// The kernel threads found at the last full walk, and when that was.
    kernel: HashSet<u32>,
    kernel_at: Instant,
}

/// Each service with its live root processes, and what told that they were current.
#[derive(Debug)]
struct Roots {
    list: Vec<(String, Vec<u32>)>,
    at: Instant,
    /// Modification times of OpenRC's `daemons` and `options` folders when read.
    stamp: [Option<SystemTime>; 2],
}

/// Parses one `stat` file. The name in parentheses may hold spaces and parentheses, so the
/// fields are counted from after the last `)`: field 3 (`state`) is the first there.
fn parse_stat(text: &str) -> Option<ProcStat> {
    let (head, tail) = text.rsplit_once(')')?;
    let pid = head.split_once('(')?.0.trim().parse().ok()?;
    let f: Vec<&str> = tail.split_whitespace().collect();
    let field = |n: usize| -> Option<u64> { f.get(n.checked_sub(3)?)?.parse().ok() };
    Some(ProcStat {
        pid,
        ppid: u32::try_from(field(4)?).ok()?,
        ticks: field(14)?.saturating_add(field(15)?),
        start: field(22)?,
        rss: field(24)?,
    })
}

/// The kernel's page size; 4 KiB if it cannot be read.
fn page_size() -> u64 {
    static PAGE: OnceLock<u64> = OnceLock::new();
    *PAGE.get_or_init(|| {
        nix::unistd::sysconf(nix::unistd::SysconfVar::PAGE_SIZE)
            .ok()
            .flatten()
            .and_then(|v| u64::try_from(v).ok())
            .filter(|v| *v > 0)
            .unwrap_or(4096)
    })
}

/// Groups processes by service. `roots` is each service with its root pids. A process belongs
/// to the service of its nearest ancestor (itself included) that is a root, so a process is
/// counted once. `prev` is the total and the per-process ticks of the walk to measure CPU from.
/// Answers the list, largest memory first, and this walk's per-process ticks.
fn group(stats: &[ProcStat], roots: &[(String, Vec<u32>)], page: u64, prev: Option<(u64, &Ticks)>, total: Option<u64>) -> (Vec<Program>, Ticks) {
    let parent: HashMap<u32, u32> = stats.iter().map(|p| (p.pid, p.ppid)).collect();
    let mut root_of: HashMap<u32, usize> = HashMap::new();
    for (i, (_, pids)) in roots.iter().enumerate() {
        for pid in pids {
            root_of.entry(*pid).or_insert(i);
        }
    }
    let span = match (prev, total) {
        (Some((before, ticks)), Some(t)) if t > before => Some((ticks, t - before)),
        _ => None,
    };
    // memory, CPU ticks (None until a process with a previous reading is seen), processes
    let mut sums: Vec<(u64, Option<u64>, u32)> = vec![(0, None, 0); roots.len()];
    for p in stats {
        let mut cur = p.pid;
        let mut owner = None;
        for _ in 0..MAX_DEPTH {
            if let Some(i) = root_of.get(&cur) {
                owner = Some(*i);
                break;
            }
            match parent.get(&cur) {
                Some(&pp) if pp > 1 && pp != cur => cur = pp,
                _ => break,
            }
        }
        let Some(sum) = owner.and_then(|i| sums.get_mut(i)) else { continue };
        sum.0 = sum.0.saturating_add(p.rss.saturating_mul(page));
        sum.2 += 1;
        if let Some(before) = span.and_then(|(ticks, _)| ticks.get(&(p.pid, p.start))) {
            sum.1 = Some(sum.1.unwrap_or(0).saturating_add(p.ticks.saturating_sub(*before)));
        }
    }
    let mut list: Vec<Program> = roots
        .iter()
        .zip(sums)
        .filter(|(_, (_, _, n))| *n > 0)
        .map(|((service, _), (memory, ticks, processes))| Program {
            service: service.clone(),
            memory,
            cpu_percent: ticks.zip(span).map(|(t, (_, d))| (t as f64 * 1000.0 / d as f64).round() / 10.0),
            processes,
        })
        .collect();
    list.sort_by(|a, b| b.memory.cmp(&a.memory).then_with(|| a.service.cmp(&b.service)));
    list.truncate(MAX_PROGRAMS);
    (list, stats.iter().map(|p| ((p.pid, p.start), p.ticks)).collect())
}

impl Sys {
    /// `stat` of the running processes, at most `MAX_PROCESSES`, without those in `skip`.
    fn process_stats(&self, skip: Option<&HashSet<u32>>) -> Vec<ProcStat> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(self.p("/proc")).into_iter().flatten().flatten() {
            if out.len() >= MAX_PROCESSES {
                break;
            }
            let Some(pid) = e.file_name().to_str().filter(|n| n.bytes().all(|b| b.is_ascii_digit())).and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            if skip.is_some_and(|s| s.contains(&pid)) {
                continue;
            }
            // a process that ended since the folder was listed is skipped
            if let Some(st) = std::fs::read_to_string(e.path().join("stat")).ok().as_deref().and_then(parse_stat) {
                out.push(st);
            }
        }
        out
    }

    /// Services OpenRC recorded a daemon or a supervised child for.
    fn recorded_services(&self) -> BTreeSet<String> {
        let names = |dir: &str| -> Vec<String> {
            std::fs::read_dir(self.p(dir))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.'))
                .collect()
        };
        let mut out: BTreeSet<String> = names("/run/openrc/daemons").into_iter().collect();
        out.extend(names("/run/openrc/options").into_iter().filter(|n| self.p(&format!("/run/openrc/options/{n}/child_pid")).exists()));
        out
    }

    /// When OpenRC's `daemons` and `options` folders last changed: a service that starts or
    /// stops adds or removes its folder there.
    fn roots_stamp(&self) -> [Option<SystemTime>; 2] {
        ["/run/openrc/daemons", "/run/openrc/options"].map(|d| std::fs::metadata(self.p(d)).and_then(|m| m.modified()).ok())
    }

    /// Each recorded service with its root processes that are alive in `stats`.
    fn read_roots(&self, stats: &[ProcStat], now: Instant) -> Roots {
        let stamp = self.roots_stamp();
        let alive: HashSet<u32> = stats.iter().map(|p| p.pid).collect();
        let mut procs = Procs::new(self.p("/"));
        let list = self
            .recorded_services()
            .into_iter()
            .map(|n| {
                let mut pids = self.service_root_pids(&n, &mut procs);
                pids.retain(|p| alive.contains(p));
                (n, pids)
            })
            .filter(|(_, pids)| !pids.is_empty())
            .collect();
        Roots { list, at: now, stamp }
    }

    /// Whether the roots read earlier still hold: young enough, OpenRC's folders unchanged, and
    /// every root process still there.
    fn roots_current(&self, roots: &Roots, stats: &[ProcStat], now: Instant) -> bool {
        if now.saturating_duration_since(roots.at) >= ROOTS_MAX_AGE || roots.stamp != self.roots_stamp() {
            return false;
        }
        let alive: HashSet<u32> = stats.iter().map(|p| p.pid).collect();
        roots.list.iter().all(|(_, pids)| pids.iter().all(|p| alive.contains(p)))
    }

    /// Memory and CPU per service, the largest first. `total_ticks` is the system's total from
    /// the `/proc/stat` reading `metrics()` took; CPU is measured since the previous walk. The
    /// walk runs at most every `INTERVAL`; in between the last list is answered.
    pub(crate) fn programs(&self, total_ticks: Option<u64>) -> Vec<Program> {
        let mut state = lock(&self.programs_prev);
        let now = Instant::now();
        if let Some(p) = state.as_ref().filter(|p| now.saturating_duration_since(p.at) < INTERVAL) {
            return p.list.clone();
        }
        let mut old = state.take();
        // the kernel threads known from a full walk that is young enough are not read
        let known = old
            .as_mut()
            .filter(|p| now.saturating_duration_since(p.kernel_at) < FULL_WALK_EVERY)
            .map(|p| (std::mem::take(&mut p.kernel), p.kernel_at));
        let stats = self.process_stats(known.as_ref().map(|(k, _)| k));
        let (kernel, kernel_at) =
            known.unwrap_or_else(|| (stats.iter().filter(|p| p.pid == KTHREADD || p.ppid == KTHREADD).map(|p| p.pid).collect(), now));
        let (roots, before) = match old {
            Some(p) => {
                let fresh = now.saturating_duration_since(p.at) <= CPU_MAX_AGE;
                let before = p.total.filter(|_| fresh).map(|t| (t, p.ticks));
                let roots = if self.roots_current(&p.roots, &stats, now) { p.roots } else { self.read_roots(&stats, now) };
                (roots, before)
            }
            None => (self.read_roots(&stats, now), None),
        };
        let (list, ticks) = group(&stats, &roots.list, page_size(), before.as_ref().map(|(t, m)| (*t, m)), total_ticks);
        *state = Some(Prev { at: now, list: list.clone(), total: total_ticks, ticks, roots, kernel, kernel_at });
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stat() {
        let line = "42 (a (b) c) S 7 42 42 0 -1 4194560 100 0 0 0 30 12 0 0 20 0 3 0 5000 123456 250 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0\n";
        assert_eq!(parse_stat(line), Some(ProcStat { pid: 42, ppid: 7, ticks: 42, start: 5000, rss: 250 }));
        assert_eq!(parse_stat("42 (x) S 7"), None);
        assert_eq!(parse_stat("garbage"), None);
    }

    fn stat(pid: u32, ppid: u32, ticks: u64, start: u64, rss: u64) -> String {
        format!("{pid} (p {pid}) S {ppid} {pid} {pid} 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 1 0 {start} 1000 {rss} 0\n")
    }

    /// Makes the last walk look `by` older, as if that much time had passed.
    fn age(sys: &Sys, by: Duration) {
        if let Some(p) = lock(&sys.programs_prev).as_mut() {
            p.at = p.at.checked_sub(by).unwrap_or(p.at);
            p.roots.at = p.roots.at.checked_sub(by).unwrap_or(p.roots.at);
            p.kernel_at = p.kernel_at.checked_sub(by).unwrap_or(p.kernel_at);
        }
    }

    struct Root(std::path::PathBuf);

    impl Root {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("smhub-programs-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            Self(root)
        }

        fn put(&self, path: &str, text: &str) {
            let f = self.0.join(path);
            if let Some(d) = f.parent() {
                std::fs::create_dir_all(d).unwrap_or_default();
            }
            std::fs::write(f, text).unwrap_or_default();
        }

        fn proc(&self, pid: u32, ppid: u32, ticks: u64, start: u64, rss: u64, cmdline: &str) {
            self.put(&format!("proc/{pid}/stat"), &stat(pid, ppid, ticks, start, rss));
            self.put(&format!("proc/{pid}/cmdline"), cmdline);
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Services laid out as on a hub: a pidfile, a record with only `argv`, a supervised child,
    /// children and grandchildren, an unrelated process and a service whose daemon is gone.
    #[test]
    fn memory_and_cpu_by_service() {
        let r = Root::new("map");
        r.put("run/openrc/daemons/zigbee2mqtt/001", "exec=/usr/bin/node\npidfile=/run/z2m.pid\n");
        r.put("run/z2m.pid", "100\n");
        r.put("run/openrc/daemons/nodered/001", "argv_0=/usr/bin/node-red\nargv_1=--userDir\n");
        r.put("run/openrc/options/esphome/child_pid", "300");
        r.put("run/openrc/daemons/gone/001", "pidfile=/run/gone.pid\n");
        r.put("run/gone.pid", "999\n");
        r.put("run/openrc/options/nochild/start_time", "1");
        r.proc(1, 0, 10, 1, 100, "/sbin/init\0");
        r.proc(100, 1, 10, 50, 1000, "/usr/bin/node\0index.js\0");
        r.proc(101, 100, 5, 60, 200, "/bin/sh\0");
        r.proc(102, 101, 1, 70, 50, "/bin/sleep\0");
        r.proc(200, 1, 20, 80, 3000, "/usr/bin/node-red\0--userDir\0/x\0");
        r.proc(201, 1, 0, 81, 7, "/usr/bin/node-red\0");
        r.proc(300, 1, 7, 90, 400, "/opt/esphome/bin/python\0");
        r.proc(500, 1, 99, 95, 9000, "/usr/bin/unrelated\0");
        let sys = Sys::new(&r.0, None);

        let first = sys.programs(Some(1000));
        let page = page_size();
        let got: Vec<(&str, u64, Option<f64>, u32)> = first.iter().map(|p| (p.service.as_str(), p.memory, p.cpu_percent, p.processes)).collect();
        assert_eq!(
            got,
            vec![("nodered", 3000 * page, None, 1), ("zigbee2mqtt", 1250 * page, None, 3), ("esphome", 400 * page, None, 1)],
            "largest first, children counted, the gone service and unrelated processes left out, no CPU on the first reading"
        );

        // 100 more system ticks: zigbee2mqtt used 10 + 5, nodered 30; esphome's pid is reused
        r.proc(100, 1, 20, 50, 1000, "/usr/bin/node\0index.js\0");
        r.proc(101, 100, 10, 60, 200, "/bin/sh\0");
        r.proc(200, 1, 50, 80, 3000, "/usr/bin/node-red\0--userDir\0/x\0");
        r.proc(300, 1, 7, 91, 400, "/opt/esphome/bin/python\0");
        // within the interval the last list is answered again, whatever /proc says by now
        assert_eq!(sys.programs(Some(1100)), first);
        age(&sys, INTERVAL);
        let second = sys.programs(Some(1100));
        let cpu: Vec<(&str, Option<f64>)> = second.iter().map(|p| (p.service.as_str(), p.cpu_percent)).collect();
        assert_eq!(cpu, vec![("nodered", Some(30.0)), ("zigbee2mqtt", Some(15.0)), ("esphome", None)]);

        // no new total (the system ticks did not move): no CPU figure
        age(&sys, INTERVAL);
        assert!(sys.programs(Some(1100)).iter().all(|p| p.cpu_percent.is_none()));

        // a previous walk that is too old gives no CPU figure either
        age(&sys, CPU_MAX_AGE + Duration::from_secs(1));
        assert!(sys.programs(Some(1300)).iter().all(|p| p.cpu_percent.is_none()));
    }

    /// The services' root processes are kept between walks and read again when one is gone.
    #[test]
    fn roots_follow_a_restarted_service() {
        let r = Root::new("roots");
        r.put("run/openrc/daemons/zigbee2mqtt/001", "pidfile=/run/z2m.pid\n");
        r.put("run/z2m.pid", "100\n");
        r.proc(100, 1, 10, 50, 1000, "/usr/bin/node\0");
        let sys = Sys::new(&r.0, None);
        assert_eq!(sys.programs(Some(10)).iter().map(|p| (p.service.as_str(), p.memory)).collect::<Vec<_>>(), vec![("zigbee2mqtt", 1000 * page_size())]);

        // the service is restarted: a new process, the pidfile rewritten, the old process gone
        std::fs::remove_dir_all(r.0.join("proc/100")).unwrap_or_default();
        r.put("run/z2m.pid", "150\n");
        r.proc(150, 1, 1, 900, 2000, "/usr/bin/node\0");
        age(&sys, INTERVAL);
        let again = sys.programs(Some(20));
        assert_eq!(again.iter().map(|p| (p.service.as_str(), p.memory, p.cpu_percent)).collect::<Vec<_>>(), vec![("zigbee2mqtt", 2000 * page_size(), None)]);

        // a service that starts is found when the kept roots have aged (or OpenRC's folder changed)
        r.put("run/openrc/options/esphome/child_pid", "300");
        r.proc(300, 1, 7, 950, 400, "/opt/esphome/bin/python\0");
        age(&sys, ROOTS_MAX_AGE);
        assert_eq!(sys.programs(Some(30)).iter().map(|p| p.service.as_str()).collect::<Vec<_>>(), vec!["zigbee2mqtt", "esphome"]);
    }

    /// Kernel threads are read at a full walk and skipped until the next one.
    #[test]
    fn kernel_threads_are_skipped_between_full_walks() {
        let r = Root::new("kthreads");
        r.put("run/openrc/options/esphome/child_pid", "300");
        r.proc(1, 0, 10, 1, 100, "/sbin/init\0");
        r.proc(2, 0, 0, 1, 0, "");
        r.proc(3, 2, 5, 1, 0, "");
        r.proc(4, 2, 5, 1, 0, "");
        r.proc(300, 1, 7, 90, 400, "/opt/esphome/bin/python\0");
        let sys = Sys::new(&r.0, None);
        let read = |sys: &Sys| lock(&sys.programs_prev).as_ref().map(|p| p.ticks.len());
        assert_eq!(sys.programs(Some(10)).len(), 1);
        assert_eq!(read(&sys), Some(5), "the first walk reads every process");
        age(&sys, INTERVAL);
        assert_eq!(sys.programs(Some(20)).first().and_then(|p| p.cpu_percent), Some(0.0));
        assert_eq!(read(&sys), Some(2), "the next reads init and the service's process only");
        age(&sys, FULL_WALK_EVERY);
        let _ = sys.programs(Some(30));
        assert_eq!(read(&sys), Some(5), "a full walk again after a minute");
    }

    #[test]
    fn a_process_is_counted_once() {
        // `outer`'s root is an ancestor of `inner`'s: inner's processes are inner's alone
        let stats = [
            ProcStat { pid: 10, ppid: 1, ticks: 0, start: 1, rss: 1 },
            ProcStat { pid: 11, ppid: 10, ticks: 0, start: 1, rss: 2 },
            ProcStat { pid: 12, ppid: 11, ticks: 0, start: 1, rss: 4 },
        ];
        let roots = [("inner".to_owned(), vec![11]), ("outer".to_owned(), vec![10, 11])];
        let (list, _) = group(&stats, &roots, 1, None, None);
        let got: Vec<(&str, u64, u32)> = list.iter().map(|p| (p.service.as_str(), p.memory, p.processes)).collect();
        assert_eq!(got, vec![("inner", 6, 2), ("outer", 1, 1)]);
    }

    #[test]
    fn at_most_32_programs() {
        let stats: Vec<ProcStat> = (2..50).map(|pid| ProcStat { pid, ppid: 1, ticks: 0, start: 1, rss: u64::from(pid) }).collect();
        let roots: Vec<(String, Vec<u32>)> = (2..50).map(|pid| (format!("s{pid}"), vec![pid])).collect();
        let (list, _) = group(&stats, &roots, 1, None, Some(1));
        assert_eq!(list.len(), MAX_PROGRAMS);
        assert_eq!(list.first().map(|p| p.service.as_str()), Some("s49"));
    }

    #[test]
    fn reads_at_most_1024_processes() {
        let r = Root::new("cap");
        for pid in 2..(2 + MAX_PROCESSES as u32 + 10) {
            r.put(&format!("proc/{pid}/stat"), &stat(pid, 1, 0, 1, 1));
        }
        r.put("proc/self/stat", &stat(1, 0, 0, 1, 1));
        let sys = Sys::new(&r.0, None);
        assert_eq!(sys.process_stats(None).len(), MAX_PROCESSES);
        // the kept ticks are those of the processes read
        let _ = sys.programs(Some(10));
        assert_eq!(lock(&sys.programs_prev).as_ref().map(|p| p.ticks.len()), Some(MAX_PROCESSES));
    }
}
