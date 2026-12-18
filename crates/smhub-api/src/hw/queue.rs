//! The rules every sound passes, the same for the buzzer and the speaker (docs/peripherals.md,
//! "One place for every caller"): one sound at a time, four priorities, a bounded queue, no
//! repeats within a second and a limit of sound a minute. Each device has its own [`Player`].

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;
use smhub_model::time::{now_unix, rfc3339};

/// Sounds waiting.
pub const QUEUE: usize = 16;
/// The same sound is not repeated sooner.
const SAME_GAP: Duration = Duration::from_secs(1);
/// At most this much sound per minute.
const BUDGET_MS: u32 = 60_000;
/// A hub event sound waits at most this long for its turn.
const EVENT_WAIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Prio {
    /// Feedback clicks.
    Click,
    /// Hub event sounds.
    Event,
    /// Sounds a person started (the page, Home Assistant, a button).
    Person,
    /// Find my hub.
    Alarm,
}

/// A sound that plays or waits. `what` is what the device plays.
#[derive(Debug, Clone, Serialize)]
pub struct Job<T> {
    pub id: u64,
    pub label: String,
    #[serde(skip)]
    pub what: T,
    pub ms: u32,
    pub prio: Prio,
    pub by: String,
    #[serde(skip)]
    queued: Instant,
    pub started: Option<String>,
}

/// What happened to a request.
#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    /// `playing`, `queued` or `dropped`
    pub result: &'static str,
    pub position: Option<usize>,
    /// For `dropped`: `quiet`, `muted`, `repeat`, `limit` or `full`.
    pub reason: Option<&'static str>,
    pub ms: u32,
}

impl Outcome {
    pub fn dropped(reason: &'static str, ms: u32) -> Self {
        Self { result: "dropped", position: None, reason: Some(reason), ms }
    }
}

/// Why the sound that plays must end early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    /// A sound of a higher priority waits.
    Interrupt,
    Stop,
}

#[derive(Debug)]
pub struct Player<T> {
    pub playing: Option<Job<T>>,
    pub queue: VecDeque<Job<T>>,
    recent: VecDeque<(Instant, String, u32)>,
    next_id: u64,
    cut: Option<Cut>,
}

impl<T> Default for Player<T> {
    fn default() -> Self {
        Self { playing: None, queue: VecDeque::new(), recent: VecDeque::new(), next_id: 0, cut: None }
    }
}

impl<T: Clone> Player<T> {
    /// Ask for a sound; the rules decide.
    pub fn offer(&mut self, label: &str, what: T, ms: u32, prio: Prio, by: &str) -> Outcome {
        let now = Instant::now();
        self.recent.retain(|(t, _, _)| now.duration_since(*t) < Duration::from_secs(60));
        let used: u32 = self.recent.iter().map(|(_, _, m)| *m).sum();
        if self.recent.iter().any(|(t, l, _)| l == label && now.duration_since(*t) < SAME_GAP) {
            return Outcome::dropped("repeat", ms);
        }
        if used.saturating_add(ms) > BUDGET_MS && prio < Prio::Alarm {
            return Outcome::dropped("limit", ms);
        }
        self.next_id += 1;
        let job = Job { id: self.next_id, label: label.to_owned(), what, ms, prio, by: by.to_owned(), queued: now, started: None };
        let playing = Outcome { result: "playing", position: None, reason: None, ms };
        // between two sounds nothing plays, but the first one waiting is about to
        let starting = self.playing.is_none();
        let out = match self.playing.as_ref().map(|p| p.prio) {
            None if self.queue.front().is_none_or(|f| f.prio < prio) => {
                self.queue.push_front(job);
                playing
            }
            Some(p) if p < prio => {
                self.cut.get_or_insert(Cut::Interrupt);
                self.queue.push_front(job);
                playing
            }
            _ if self.queue.len() >= QUEUE => return Outcome::dropped("full", ms),
            _ => {
                let at = self.queue.iter().position(|j| j.prio < prio).unwrap_or(self.queue.len());
                self.queue.insert(at, job);
                Outcome { result: "queued", position: Some(if starting { at } else { at + 1 }), reason: None, ms }
            }
        };
        self.recent.push_back((now, label.to_owned(), ms));
        out
    }

    /// Take the next sound and mark it as playing. Event sounds and clicks that waited too long
    /// are dropped.
    pub fn take(&mut self) -> Option<Job<T>> {
        while let Some(mut j) = self.queue.pop_front() {
            if j.prio <= Prio::Event && j.queued.elapsed() > EVENT_WAIT {
                continue;
            }
            j.started = Some(rfc3339(now_unix()));
            self.playing = Some(j.clone());
            self.cut = None;
            return Some(j);
        }
        None
    }

    /// Stop the sound that plays; with `clear`, also what waits.
    pub fn stop(&mut self, clear: bool) {
        if clear {
            self.queue.clear();
        }
        if self.playing.is_some() {
            self.cut = Some(Cut::Stop);
        }
    }

    /// Whether the sound that plays must end now.
    pub fn cut(&self) -> Option<Cut> {
        self.cut
    }

    /// The sound that plays, as the pages see it: none as soon as it was told to stop. The
    /// answer to that request must not say "playing": it can reach a page after the live message
    /// that the sound has ended, and would then stay on the page.
    pub fn now(&self) -> Option<&Job<T>> {
        self.playing.as_ref().filter(|_| self.cut != Some(Cut::Stop))
    }

    /// The sound that played has ended.
    pub fn ended(&mut self) {
        self.playing = None;
        self.cut = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_person_interrupts_an_event_and_the_rest_waits_in_order() {
        let mut p: Player<u8> = Player::default();
        assert_eq!(p.offer("a", 1, 500, Prio::Event, "hub").result, "playing");
        assert_eq!(p.take().map(|j| j.what), Some(1));
        let o = p.offer("b", 2, 500, Prio::Event, "hub");
        assert_eq!((o.result, o.position), ("queued", Some(1)));
        assert_eq!(p.cut(), None);
        assert_eq!(p.offer("c", 3, 500, Prio::Person, "me").result, "playing");
        assert_eq!(p.cut(), Some(Cut::Interrupt));
        assert_eq!(p.now().map(|j| j.what), Some(1));
        p.ended();
        assert_eq!(p.take().map(|j| j.what), Some(3));
        // a second person's sound waits, but before the event
        let o = p.offer("d", 4, 500, Prio::Person, "me");
        assert_eq!((o.result, o.position), ("queued", Some(1)));
        p.ended();
        assert_eq!(p.take().map(|j| j.what), Some(4));
        p.ended();
        assert_eq!(p.take().map(|j| j.what), Some(2));
    }

    /// Two requests before the player has taken the first one play in the order they came.
    #[test]
    fn two_at_once_keep_their_order() {
        let mut p: Player<u8> = Player::default();
        assert_eq!(p.offer("a", 1, 10, Prio::Person, "me").result, "playing");
        let o = p.offer("b", 2, 10, Prio::Person, "me");
        assert_eq!((o.result, o.position), ("queued", Some(1)));
        assert_eq!(p.offer("c", 3, 10, Prio::Alarm, "find").result, "playing", "a higher priority goes first");
        let mut order = Vec::new();
        while let Some(j) = p.take() {
            order.push(j.what);
            p.ended();
        }
        assert_eq!(order, vec![3, 1, 2]);
    }

    #[test]
    fn repeats_the_limit_and_a_full_queue_drop_a_sound() {
        let mut p: Player<()> = Player::default();
        assert_eq!(p.offer("a", (), 25_000, Prio::Person, "me").result, "playing");
        assert_eq!(p.offer("a", (), 25_000, Prio::Person, "me").reason, Some("repeat"));
        assert_eq!(p.offer("b", (), 25_000, Prio::Person, "me").result, "queued");
        assert_eq!(p.offer("c", (), 25_000, Prio::Person, "me").reason, Some("limit"));
        assert_eq!(p.offer("c", (), 25_000, Prio::Alarm, "find").result, "playing", "an alarm has no limit");
        let mut p: Player<()> = Player::default();
        p.offer("now", (), 10, Prio::Person, "me");
        p.take();
        for i in 0..QUEUE {
            assert_eq!(p.offer(&format!("s{i}"), (), 10, Prio::Person, "me").result, "queued");
        }
        assert_eq!(p.offer("one more", (), 10, Prio::Person, "me").reason, Some("full"));
    }

    #[test]
    fn stopping() {
        let mut p: Player<()> = Player::default();
        p.stop(true);
        assert_eq!(p.cut(), None, "nothing plays");
        p.offer("a", (), 10, Prio::Person, "me");
        p.take();
        p.offer("b", (), 10, Prio::Person, "me");
        p.stop(false);
        assert_eq!((p.cut(), p.queue.len()), (Some(Cut::Stop), 1));
        assert!(p.now().is_none() && p.playing.is_some(), "stopped for the pages at once");
        // a stop stays a stop when a higher priority comes in before the sound has ended
        p.offer("c", (), 10, Prio::Alarm, "find");
        assert_eq!(p.cut(), Some(Cut::Stop));
        p.stop(true);
        assert!(p.queue.is_empty());
        p.ended();
        assert!(p.take().is_none() && p.playing.is_none());
    }
}
