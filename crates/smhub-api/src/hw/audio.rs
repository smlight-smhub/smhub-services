//! The speaker on the 3.5 mm socket (docs/peripherals.md, "Speaker"). It plays the buzzer's
//! melodies under the buzzer's rules; the daemon makes the samples and sets their volume.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use smhub_model::pcm::{self, Stream};
use smhub_model::rtttl::Melody;
use smhub_model::{Error, Result};
use tokio::io::AsyncWriteExt;
use tokio::time::Instant;

use super::note;
use super::queue::{Job, Outcome, Player, Prio};
use crate::state::{AppState, lock};

/// Sound handed to the player at a time: 50 ms.
const PIECE: usize = pcm::RATE as usize / 20 * pcm::FRAME;
/// Between two sounds: the converter fades out for about 45 ms and takes no start meanwhile.
const GAP: Duration = Duration::from_millis(80);
/// A player that has not ended this long after its sound is stopped.
const OVERTIME: Duration = Duration::from_secs(5);

pub const NO_SOCKET: &str = "this hub has no 3.5 mm socket";
const NO_CARD: &str = "this version of the hub's system has no driver for the 3.5 mm socket";

#[derive(Debug, Default)]
pub struct Audio {
    player: Player<Arc<Melody>>,
    /// Why the last sound did not play.
    error: Option<String>,
}

/// The `audio` resource.
pub fn state_json(hub: &AppState) -> Value {
    let available = hub.sys.model().audio && hub.sys.sound_card();
    let st = lock(&hub.hw.st);
    let a = &st.audio;
    json!({
        "available": available,
        "right_only": smhub_model::hardware::SOCKET_RIGHT_ONLY,
        "playing": a.player.now(),
        "queue": a.player.queue,
        "error": a.error,
    })
}

/// The socket and its driver are there, or why not.
pub fn require(hub: &AppState) -> Result<()> {
    if !hub.sys.model().audio {
        Err(Error::Unavailable(NO_SOCKET.into()))
    } else if !hub.sys.sound_card() {
        Err(Error::Unavailable(NO_CARD.into()))
    } else {
        Ok(())
    }
}

/// Play a melody on the speaker. The melody is checked first; then the rules decide.
pub async fn melody(hub: &AppState, label: &str, rtttl: &str, prio: Prio, by: &str) -> Result<Outcome> {
    let m = smhub_model::rtttl::parse(rtttl).map_err(|e| Error::invalid("rtttl", e))?;
    require(hub)?;
    let ms = m.duration_ms();
    let outcome = if prio <= Prio::Event && super::events_quiet(hub).await {
        Outcome::dropped("quiet", ms)
    } else {
        let mut st = lock(&hub.hw.st);
        if st.settings.audio.mute { Outcome::dropped("muted", ms) } else { st.audio.player.offer(label, Arc::new(m), ms, prio, by) }
    };
    hub.hw.audio_wake.notify_one();
    note(hub, "speaker", label, by, outcome.reason.unwrap_or(outcome.result));
    hub.publish_later(&["audio"]);
    Ok(outcome)
}

/// Stop the sound that plays; with `clear`, also what waits.
pub fn stop(hub: &AppState, clear: bool) {
    lock(&hub.hw.st).audio.player.stop(clear);
    hub.hw.audio_wake.notify_one();
    hub.publish_later(&["audio"]);
}

/// What a program that failed said, its first line. `aplay` puts its name before it.
fn said(prog: &str, stderr: &[u8], status: std::process::ExitStatus) -> Option<String> {
    let text = String::from_utf8_lossy(stderr);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("failed");
    let line = line.strip_prefix(prog).map_or(line, |l| l.trim_start_matches([':', ' ']));
    (!status.success()).then(|| format!("{prog}: {line}").chars().take(200).collect())
}

/// Hand a melody to `aplay`, at the volume set now, and wait until it has played.
async fn feed(hub: &AppState, melody: &Melody) -> Result<()> {
    let mut child = hub.sys.speaker_open()?;
    let mut input = child.stdin.take().ok_or_else(|| Error::internal("aplay has no input"))?;
    let mut stream = Stream::melody(melody);
    let mut piece = vec![0u8; PIECE];
    loop {
        let volume = lock(&hub.hw.st).settings.audio.volume;
        let n = stream.fill(&mut piece, pcm::gain(volume));
        // a player that ended early says why on its error output
        if n == 0 || input.write_all(piece.get(..n).unwrap_or_default()).await.is_err() {
            break;
        }
    }
    drop(input);
    let out = child.wait_with_output().await?;
    said("aplay", &out.stderr, out.status).map_or(Ok(()), |e| Err(Error::Unavailable(e)))
}

/// Play one sound to its end, or until it is stopped or interrupted.
async fn play(hub: &AppState, job: &Job<Arc<Melody>>) -> Result<()> {
    let end = Instant::now() + Duration::from_millis(u64::from(job.ms)) + OVERTIME;
    let playing = feed(hub, &job.what);
    tokio::pin!(playing);
    loop {
        // leaving this function drops the player, which ends it
        tokio::select! {
            r = &mut playing => return r,
            () = tokio::time::sleep_until(end) => return Err(Error::Unavailable("aplay: did not end".into())),
            () = hub.hw.audio_wake.notified() => {
                if lock(&hub.hw.st).audio.player.cut().is_some() {
                    return Ok(());
                }
            }
        }
    }
}

/// The player.
pub fn start(hub: &AppState) {
    if !hub.sys.model().audio {
        return;
    }
    let h = Arc::clone(hub);
    tokio::spawn(async move {
        loop {
            let job = lock(&h.hw.st).audio.player.take();
            let Some(job) = job else {
                h.hw.audio_wake.notified().await;
                continue;
            };
            h.publish("audio").await;
            let r = play(&h, &job).await;
            if let Err(e) = &r {
                tracing::warn!("speaker: {e}");
                note(&h, "speaker", job.label.clone(), &job.by, "failed");
            }
            {
                let mut st = lock(&h.hw.st);
                st.audio.error = r.err().map(|e| e.message().to_owned());
                st.audio.player.ended();
            }
            h.publish("audio").await;
            tokio::time::sleep(GAP).await;
        }
    });
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::hw::{Output, patch_settings};

    /// A hub of this model under a fresh folder, with a stand-in for `aplay` that keeps what it
    /// was given.
    fn hub(tag: &str, model: &str, card: bool) -> Result<(std::path::PathBuf, AppState)> {
        let root = std::env::temp_dir().join(format!("smhub-audio-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let eeprom = root.join("sys/bus/i2c/devices/1-0050");
        std::fs::create_dir_all(&eeprom)?;
        let mut e = vec![0u8; 46];
        e[0] = 1;
        e[1..=model.len()].copy_from_slice(model.as_bytes());
        std::fs::write(eeprom.join("eeprom"), e)?;
        if card {
            let d = root.join("sys/class/sound/card0");
            std::fs::create_dir_all(&d)?;
            std::fs::write(d.join("id"), "SMHUB\n")?;
        }
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin)?;
        let r = root.display();
        crate::testing::script(&bin.join("aplay"), &format!("#!/bin/sh\necho \"$*\" >> {r}/aplay.args\ncat >> {r}/played.raw\n"))?;
        let up = smhub_store::Upgrade { zigbee_adapter: "zstack", rtos_key: "" };
        let store = smhub_store::Store::open(&root.join("backend.db"), &root.join("smhubd.db"), &up)?;
        let sys = Arc::new(smhub_sys::Sys::new(&root, Some(bin.as_path())));
        let hub = crate::state::Hub::new(sys, store, crate::state::Config { version: "test".into(), upload_dir: root.join("up") });
        Ok((root, hub))
    }

    /// Wait until the state says so, at most five seconds.
    async fn until(hub: &AppState, f: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..250 {
            let v = state_json(hub);
            if f(&v) {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        state_json(hub)
    }

    fn frames(root: &std::path::Path) -> Vec<[i16; 2]> {
        let raw = std::fs::read(root.join("played.raw")).unwrap_or_default();
        raw.chunks_exact(4).map(|f| [i16::from_le_bytes([f[0], f[1]]), i16::from_le_bytes([f[2], f[3]])]).collect()
    }

    const BEEP: &str = "Beep:d=32,o=5,b=200:e";

    #[tokio::test]
    async fn a_nano_refuses_everything() -> Result<()> {
        // even with a sound card of that name
        let (root, hub) = hub("nano", "nanomg24", true)?;
        start(&hub);
        let refused = |r: Result<()>| matches!(r, Err(Error::Unavailable(m)) if m == NO_SOCKET);
        assert!(refused(require(&hub)));
        assert!(refused(melody(&hub, "beep", BEEP, Prio::Person, "t").await.map(|_| ())));
        assert!(refused(patch_settings(&hub, &json!({"audio": {"volume": 10}})).await.map(|_| ())));
        assert!(refused(patch_settings(&hub, &json!({"button2": {"short": {"action": "play_sound", "preset": "beep", "output": "speaker"}}})).await.map(|_| ())));
        assert!(patch_settings(&hub, &json!({"leds": {"all_off": false}})).await.is_ok());
        // settings read and sent back as they are change nothing: that is no reason to refuse
        let all = crate::hw::settings_json(&hub);
        assert!(all.get("audio").is_some() && patch_settings(&hub, &all).await.is_ok());
        assert_eq!(state_json(&hub)["available"], json!(false));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    /// The page is listed where the hub has the socket and its OS the driver, and nowhere else:
    /// not for an OS version, which promises neither.
    #[tokio::test]
    async fn the_feature_is_the_socket_and_its_driver() -> Result<()> {
        for (tag, model, card, want) in [("f1", "essential", true, true), ("f2", "premium", true, true), ("f3", "essential", false, false), ("f4", "nanomg24", true, false)] {
            let (root, hub) = hub(tag, model, card)?;
            let f = crate::resources::features(&hub).await;
            assert_eq!(f["audio"], json!(want), "{model}, card: {card}");
            assert_eq!(f["audio"], state_json(&hub)["available"], "{model}: the page and the commands agree");
            let _ = std::fs::remove_dir_all(&root);
        }
        Ok(())
    }

    #[tokio::test]
    async fn an_os_without_the_driver_says_so() -> Result<()> {
        let (root, hub) = hub("nocard", "premium", false)?;
        start(&hub);
        assert_eq!(state_json(&hub)["available"], json!(false));
        let r = melody(&hub, "beep", BEEP, Prio::Person, "t").await;
        assert!(matches!(r, Err(Error::Unavailable(m)) if m == NO_CARD));
        // the settings can still be changed
        assert!(patch_settings(&hub, &json!({"audio": {"volume": 10}})).await.is_ok());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn the_speaker_plays_on_the_right_at_the_volume_and_not_while_muted() -> Result<()> {
        let (root, hub) = hub("play", "essential", true)?;
        start(&hub);
        let out = melody(&hub, "one", BEEP, Prio::Person, "t").await?;
        assert_eq!(out.result, "playing");
        let out = melody(&hub, "two", BEEP, Prio::Event, "t").await?;
        assert_ne!(out.result, "dropped");
        until(&hub, |v| v["playing"].is_null() && v["queue"] == json!([])).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        until(&hub, |v| v["playing"].is_null()).await;
        let all = frames(&root);
        let one = all.len() / 2;
        assert!(one > 4_000, "{one} frames each");
        assert!(all.iter().all(|f| f[0] == 0), "nothing reaches the left output");
        let top = |f: &[[i16; 2]], ch: usize| f.iter().map(|x| i32::from(x[ch]).abs()).max().unwrap_or(0);
        assert!(top(&all[..one], 1) > 1_000 && top(&all[one..], 1) > 1_000, "both sounds are on the right one");
        let half = top(&all, 1);
        let args = std::fs::read_to_string(root.join("aplay.args")).unwrap_or_default();
        assert!(args.starts_with("-D hw:SMHUB,0 -q -t raw -f S16_LE -c 2 -r 48000 "), "{args}");

        patch_settings(&hub, &json!({"audio": {"volume": 100}})).await?;
        std::fs::remove_file(root.join("played.raw"))?;
        melody(&hub, "loud", BEEP, Prio::Person, "t").await?;
        until(&hub, |v| !v["playing"].is_null()).await;
        until(&hub, |v| v["playing"].is_null()).await;
        let loud = frames(&root);
        assert!(loud.iter().all(|f| f[0] == 0), "nor at full volume");
        let full = top(&loud, 1);
        assert!((7..=9).contains(&(full / half)), "50 is 18 dB below 100: {half} {full}");

        patch_settings(&hub, &json!({"audio": {"mute": true}})).await?;
        let out = melody(&hub, "muted", BEEP, Prio::Person, "t").await?;
        assert_eq!(out.reason, Some("muted"));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn events_follow_their_switch_and_the_quiet_rules() -> Result<()> {
        let (root, hub) = hub("events", "essential", true)?;
        start(&hub);
        let played = || lock(&hub.hw.st).activity.iter().filter(|a| a.kind == "speaker").map(|a| (a.detail.clone(), a.result.clone())).collect::<Vec<_>>();
        crate::hw::event(&hub, "failed");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(played().is_empty(), "every event is off at first");
        patch_settings(&hub, &json!({"audio": {"events": {"failed": true}}})).await?;
        crate::hw::event(&hub, "failed");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(played(), vec![("error".to_owned(), "playing".to_owned())]);
        stop(&hub, true);
        // "Mute hub sounds" is for the events on both, and not for what a person plays
        patch_settings(&hub, &json!({"sounds": {"mute": true}, "audio": {"events": {"crashed": true}}})).await?;
        crate::hw::event(&hub, "crashed");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(played().first().map(|p| p.1.clone()).as_deref(), Some("quiet"));
        assert_ne!(melody(&hub, "beep", BEEP, Prio::Person, "t").await?.result, "dropped");
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn stopping_ends_the_player() -> Result<()> {
        let (root, hub) = hub("stop", "essential", true)?;
        crate::testing::script(&root.join("bin/aplay"), "#!/bin/sh\nexec sleep 30\n")?;
        start(&hub);
        melody(&hub, "long", "t:d=1,o=5,b=60:a,a", Prio::Person, "t").await?;
        assert!(!until(&hub, |v| !v["playing"].is_null()).await["playing"].is_null());
        let asked = std::time::Instant::now();
        stop(&hub, true);
        assert!(until(&hub, |v| v["playing"].is_null()).await["playing"].is_null());
        assert!(asked.elapsed() < Duration::from_secs(2));
        // a player that fails says why, and the next one that works clears it
        crate::testing::script(&root.join("bin/aplay"), "#!/bin/sh\necho 'aplay: main:850: audio open error: Device or resource busy' >&2\nexit 1\n")?;
        melody(&hub, "busy", BEEP, Prio::Person, "t").await?;
        let v = until(&hub, |v| !v["error"].is_null()).await;
        assert_eq!(v["error"], json!("aplay: main:850: audio open error: Device or resource busy"));
        crate::testing::script(&root.join("bin/aplay"), "#!/bin/sh\ncat > /dev/null\n")?;
        melody(&hub, "free", BEEP, Prio::Person, "t").await?;
        assert!(until(&hub, |v| v["error"].is_null()).await["error"].is_null());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    /// The hardware starts after the apps, which takes seconds while a package is being installed.
    /// A change made before that must keep everything that was saved.
    #[tokio::test]
    async fn a_change_before_the_hardware_has_started_keeps_the_rest() -> Result<()> {
        let (root, hub) = hub("early", "essential", true)?;
        let saved = r#"{"button":{"long":{"action":"call_url","url":"http://10.0.0.5/x"},"feedback":true},"leds":{"all_off":true},"sounds":{"melodies":[{"name":"a","rtttl":"a:d=4:c"}]}}"#.to_owned();
        hub.store.run(move |db| db.set_hub_setting("hardware", &saved)).await?;
        crate::hw::load(&hub).await;
        patch_settings(&hub, &json!({"audio": {"volume": 41}})).await?;
        crate::hw::start(&hub).await;
        let now = hub.store.run(|db| db.hub_setting("hardware")).await?.unwrap_or_default();
        for v in [serde_json::from_str::<Value>(&now)?, crate::hw::settings_json(&hub)] {
            assert_eq!((&v["audio"]["volume"], &v["leds"]["all_off"], &v["button"]["feedback"]), (&json!(41), &json!(true), &json!(true)));
            assert_eq!((&v["button"]["long"]["url"], &v["sounds"]["melodies"][0]["name"]), (&json!("http://10.0.0.5/x"), &json!("a")));
        }
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    /// Packages 2.2.0-1 and 2.2.1-1 saved `mic_gain` with the speaker's settings. The rest of them
    /// must survive the update, and the next change leaves the old value out.
    #[tokio::test]
    async fn settings_saved_with_a_microphone_gain_keep_the_rest() -> Result<()> {
        let (root, hub) = hub("saved", "essential", true)?;
        let old = r#"{"sounds":{"events":{"crashed":true},"mute":true},"button":{"short":{"action":"play_sound","preset":"chime","code":null,"url":null,"output":"both"}},"audio":{"volume":35,"mute":true,"mic_gain":24,"events":{"update_done":false,"failed":true,"crashed":false,"backup_done":true,"started":false,"power":false}}}"#;
        hub.store.run(move |db| db.set_hub_setting("hardware", old)).await?;
        crate::hw::load(&hub).await;
        crate::hw::start(&hub).await;
        let check = |v: &Value, volume: u32| {
            assert_eq!(v["audio"], json!({"volume": volume, "mute": true, "events": {"update_done": false, "failed": true, "crashed": false, "backup_done": true, "started": false, "power": false}}));
            assert_eq!((&v["sounds"]["mute"], &v["sounds"]["events"]["crashed"]), (&json!(true), &json!(true)));
            assert_eq!(v["button"]["short"]["output"], json!("both"));
        };
        check(&crate::hw::settings_json(&hub), 35);
        check(&patch_settings(&hub, &json!({"audio": {"volume": 40}})).await?, 40);
        // a page from before the update may still send it: it changes nothing
        check(&patch_settings(&hub, &json!({"audio": {"mic_gain": 30}})).await?, 40);
        let saved = hub.store.run(|db| db.hub_setting("hardware")).await?.unwrap_or_default();
        assert!(!saved.contains("mic_gain"), "{saved}");
        check(&serde_json::from_str(&saved)?, 40);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn a_button_names_its_output() {
        let o = |s: &str| serde_json::from_str::<Output>(s).ok();
        assert_eq!(o("\"both\""), Some(Output::Both));
        assert_eq!(o("\"loudspeaker\""), None);
    }
}
