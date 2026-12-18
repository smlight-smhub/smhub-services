//! The buzzer: one sound at a time from a queue with priorities, the same rules for every caller
//! (docs/peripherals.md, "One place for every caller"). ESPHome plays the RTTTL text itself; on
//! the Linux side the daemon plays the notes on the PWM output.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use smhub_model::{Error, Result};

use super::queue::{Cut, Player};
pub use super::queue::{Outcome, Prio};
use super::{Inner, Owner, esp, note};
use crate::state::{AppState, lock};

/// A single short rest: replaces whatever ESPHome plays, which stops it.
const SILENT: &str = "stop:d=32,o=5,b=900:p";
/// The Linux player's duty cycle (loudness).
const DUTY: u32 = 50;

#[derive(Debug, Default)]
pub struct Buzzer {
    pub owner: Owner,
    /// What plays and waits, as RTTTL text.
    pub player: Player<String>,
}

pub(crate) fn json(st: &Inner, present: bool) -> Value {
    let b = &st.buzzer;
    json!({
        "available": present && matches!(b.owner, Owner::Esphome | Owner::Linux),
        "owner": b.owner,
        "playing": b.player.now(),
        "queue": b.player.queue,
        "can_stop": matches!(b.owner, Owner::Esphome | Owner::Linux),
    })
}

/// Ask for a sound. The melody is checked first; then the queue rules decide.
pub async fn request(hub: &AppState, label: &str, rtttl: &str, prio: Prio, by: &str) -> Result<Outcome> {
    let melody = smhub_model::rtttl::parse(rtttl).map_err(|e| Error::invalid("rtttl", e))?;
    let ms = melody.duration_ms();
    let owner = lock(&hub.hw.st).buzzer.owner;
    if !matches!(owner, Owner::Esphome | Owner::Linux) {
        return Err(Error::Unavailable("the buzzer is not available on this hub now".into()));
    }
    if prio <= Prio::Event && super::events_quiet(hub).await {
        return Ok(Outcome::dropped("quiet", ms));
    }
    let outcome = lock(&hub.hw.st).buzzer.player.offer(label, rtttl.trim().to_owned(), ms, prio, by);
    hub.hw.buzzer_wake.notify_one();
    if prio > Prio::Click {
        note(hub, "sound", label, by, outcome.reason.unwrap_or(outcome.result));
    }
    Ok(outcome)
}

/// Stop the sound that plays; with `clear`, also what waits.
pub async fn stop(hub: &AppState, clear: bool) {
    lock(&hub.hw.st).buzzer.player.stop(clear);
    hub.hw.buzzer_wake.notify_one();
    hub.publish_later(&["hardware"]);
}

/// Start playing on the owner. Linux returns the note player's task.
async fn begin(hub: &AppState, owner: Owner, rtttl: &str) -> Option<tokio::task::JoinHandle<()>> {
    match owner {
        Owner::Esphome => {
            let key = lock(&hub.hw.st).esp.map.rtttl;
            let sent = match key {
                Some(key) => esp::send(hub, smhub_sys::esphome::Command::Service { key, strings: vec![rtttl.to_owned()] }),
                None => Err(Error::Unavailable("no RTTTL service".into())),
            };
            if sent.is_err() {
                if let Err(e) = hub.sys.rtos_notify(&["buzzer", rtttl]).await {
                    tracing::warn!("buzzer: {e}");
                }
            }
            None
        }
        Owner::Linux => {
            let melody = smhub_model::rtttl::parse(rtttl).ok()?;
            let sys = Arc::clone(&hub.sys);
            if let Err(e) = sys.pwm_prepare() {
                tracing::warn!("buzzer: {e}");
                return None;
            }
            Some(tokio::spawn(async move {
                for n in melody.notes {
                    if let Err(e) = sys.pwm_tone(n.hz, DUTY) {
                        tracing::warn!("buzzer: {e}");
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(u64::from(n.ms))).await;
                }
                let _ = sys.pwm_tone(0, DUTY);
            }))
        }
        Owner::Other | Owner::None => None,
    }
}

async fn halt(hub: &AppState, owner: Owner, player: Option<tokio::task::JoinHandle<()>>) {
    if let Some(p) = player {
        p.abort();
    }
    match owner {
        Owner::Linux => {
            let _ = hub.sys.pwm_tone(0, DUTY);
        }
        Owner::Esphome => {
            let _ = begin(hub, owner, SILENT).await;
        }
        _ => {}
    }
}

/// The player: takes the next sound, plays it for its length, and reacts to interruptions.
pub fn start(hub: &AppState) {
    let h = Arc::clone(hub);
    tokio::spawn(async move {
        loop {
            let job = {
                let mut st = lock(&h.hw.st);
                let owner = st.buzzer.owner;
                st.buzzer.player.take().map(|j| (j, owner))
            };
            let Some((job, owner)) = job else {
                h.hw.buzzer_wake.notified().await;
                continue;
            };
            h.publish("hardware").await;
            let player = begin(&h, owner, &job.what).await;
            let deadline = tokio::time::Instant::now() + Duration::from_millis(u64::from(job.ms) + 150);
            let cut = loop {
                tokio::select! {
                    () = tokio::time::sleep_until(deadline) => break None,
                    () = h.hw.buzzer_wake.notified() => {
                        let cut = lock(&h.hw.st).buzzer.player.cut();
                        if cut.is_some() {
                            break cut;
                        }
                    }
                }
            };
            if let Some(cut) = cut {
                // an interruption plays the next sound at once, which replaces this one on ESPHome
                if cut == Cut::Stop || owner == Owner::Linux {
                    halt(&h, owner, player).await;
                } else if let Some(p) = player {
                    p.abort();
                }
            }
            lock(&h.hw.st).buzzer.player.ended();
            h.publish("hardware").await;
        }
    });
}

/// Play a preset or one of the user's melodies by name.
pub(crate) fn melody_text(st: &Inner, name: &str) -> Option<String> {
    smhub_model::rtttl::preset(name).map(str::to_owned).or_else(|| st.settings.sounds.melodies.iter().find(|m| m.name == name).map(|m| m.rtttl.clone()))
}
