//! The speaker and the microphone on the 3.5 mm socket (docs/peripherals.md, "Speaker and
//! microphone"). The speaker plays the buzzer's melodies under the buzzer's rules; the daemon
//! makes the samples and sets their volume. The microphone is on only while somebody shows its
//! level or records the test, and what it hears never leaves the hub: the API gives a level and
//! plays the recording on the speaker, nothing else.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use smhub_model::pcm::{self, Stream};
use smhub_model::rtttl::Melody;
use smhub_model::time::{now_unix, rfc3339};
use smhub_model::{Error, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;

use super::note;
use super::queue::{Job, Outcome, Player, Prio};
use crate::state::{AppState, lock};

/// How long the level is shown before the microphone goes off by itself.
const LISTEN: Duration = Duration::from_secs(60);
/// The test recording.
const RECORD_MS: u32 = 5_000;
/// A recording is kept this long, in memory only.
const KEEP: Duration = Duration::from_secs(300);
/// Sound handed to the player at a time: 50 ms.
const PIECE: usize = pcm::RATE as usize / 20 * pcm::FRAME;
/// Sound read from the microphone at a time: 100 ms, one level.
const BLOCK: usize = pcm::RATE as usize / 10 * pcm::FRAME;
/// The first blocks after the microphone goes on: its converter settles.
const SETTLE: usize = 2;
/// A level is sent to the pages every second block: five a second.
const SEND_EVERY: usize = 2;
/// Between two sounds: the converter fades out for about 45 ms and takes no start meanwhile.
const GAP: Duration = Duration::from_millis(80);
/// A player that has not ended this long after its sound is stopped.
const OVERTIME: Duration = Duration::from_secs(5);

pub const NO_SOCKET: &str = "this hub has no 3.5 mm socket";
const NO_CARD: &str = "this version of the hub's system has no driver for the 3.5 mm socket";

/// What the speaker plays.
#[derive(Debug, Clone)]
pub enum Sound {
    Melody(Arc<Melody>),
    Recording(Arc<Vec<i16>>),
}

impl Sound {
    fn stream(&self) -> Stream {
        match self {
            Self::Melody(m) => Stream::melody(m),
            Self::Recording(s) => Stream::samples(Arc::clone(s)),
        }
    }
}

/// The microphone while it is on.
#[derive(Debug)]
struct Mic {
    until: Instant,
    /// The same as the clock shows it, for the page.
    until_unix: i64,
    level: Option<f32>,
    /// The test recording, as far as it is.
    rec: Option<Vec<i16>>,
}

#[derive(Debug)]
struct Recording {
    id: u64,
    at: i64,
    samples: Arc<Vec<i16>>,
}

#[derive(Debug, Default)]
pub struct Audio {
    player: Player<Sound>,
    mic: Option<Mic>,
    mic_task: Option<tokio::task::JoinHandle<()>>,
    recording: Option<Recording>,
    recordings: u64,
    /// Why the last sound did not play, or the microphone did not open.
    error: Option<String>,
}

fn record_frames() -> usize {
    RECORD_MS as usize * pcm::RATE as usize / 1000
}

fn samples_ms(n: usize) -> u32 {
    u32::try_from(n as u64 * 1000 / u64::from(pcm::RATE)).unwrap_or(u32::MAX)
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
        "mic": {
            "on": a.mic.is_some(),
            "until": a.mic.as_ref().map(|m| rfc3339(m.until_unix)),
            "level_db": a.mic.as_ref().and_then(|m| m.level).map(|l| f64::from((l * 10.0).round()) / 10.0),
            "recorded_ms": a.mic.as_ref().and_then(|m| m.rec.as_ref()).map(|r| samples_ms(r.len())),
        },
        "record_ms": RECORD_MS,
        "recording": a.recording.as_ref().map(|r| json!({ "at": rfc3339(r.at), "ms": samples_ms(r.samples.len()) })),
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
    let ms = m.duration_ms();
    request(hub, label, Sound::Melody(Arc::new(m)), ms, prio, by).await
}

/// Play the test recording on the speaker.
pub async fn play_recording(hub: &AppState, by: &str) -> Result<Outcome> {
    require(hub)?;
    let samples = lock(&hub.hw.st).audio.recording.as_ref().map(|r| Arc::clone(&r.samples));
    let samples = samples.ok_or_else(|| Error::not_found("a recording"))?;
    let ms = samples_ms(samples.len());
    request(hub, "recording", Sound::Recording(samples), ms, Prio::Person, by).await
}

async fn request(hub: &AppState, label: &str, sound: Sound, ms: u32, prio: Prio, by: &str) -> Result<Outcome> {
    require(hub)?;
    let outcome = if prio <= Prio::Event && super::events_quiet(hub).await {
        Outcome::dropped("quiet", ms)
    } else {
        let mut st = lock(&hub.hw.st);
        if st.settings.audio.mute { Outcome::dropped("muted", ms) } else { st.audio.player.offer(label, sound, ms, prio, by) }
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

/// What a program that failed said, its first line. The ALSA programs put their name before it.
fn said(prog: &str, stderr: &[u8], status: std::process::ExitStatus) -> Option<String> {
    let text = String::from_utf8_lossy(stderr);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("failed");
    let line = line.strip_prefix(prog).map_or(line, |l| l.trim_start_matches([':', ' ']));
    (!status.success()).then(|| format!("{prog}: {line}").chars().take(200).collect())
}

/// Hand a sound to `aplay`, at the volume set now, and wait until it has played.
async fn feed(hub: &AppState, sound: &Sound) -> Result<()> {
    let mut child = hub.sys.speaker_open()?;
    let mut input = child.stdin.take().ok_or_else(|| Error::internal("aplay has no input"))?;
    let mut stream = sound.stream();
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
async fn play(hub: &AppState, job: &Job<Sound>) -> Result<()> {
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

/// The player, and the gain the user chose: the converter starts each boot at 0 dB.
pub fn start(hub: &AppState) {
    if !hub.sys.model().audio {
        return;
    }
    let h = Arc::clone(hub);
    tokio::spawn(async move {
        let gain = lock(&h.hw.st).settings.audio.mic_gain;
        if gain > 0 && h.sys.sound_card() {
            if let Err(e) = h.sys.mic_gain(gain).await {
                tracing::warn!("microphone gain: {e}");
            }
        }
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

/// Turn the microphone on: to show its level for a while, or for the test recording. Asking
/// again while the level shows makes it last longer.
pub fn listen(hub: &AppState, record: bool, by: &str) -> Result<()> {
    require(hub)?;
    let now = Instant::now();
    let (until, secs) = if record { (now, RECORD_MS / 1000) } else { (now + LISTEN, 60) };
    let until_unix = now_unix() + i64::from(secs);
    let fresh = {
        let mut st = lock(&hub.hw.st);
        let a = &mut st.audio;
        if record && a.mic.as_ref().is_some_and(|m| m.rec.is_some()) {
            return Err(Error::Busy("a recording is being made".into()));
        }
        a.error = None;
        let fresh = a.mic.is_none();
        let mic = a.mic.get_or_insert(Mic { until, until_unix, level: None, rec: None });
        mic.until = mic.until.max(until);
        mic.until_unix = mic.until_unix.max(until_unix);
        if record {
            mic.rec = Some(Vec::with_capacity(record_frames()));
            a.recording = None;
        }
        if fresh {
            a.mic_task = Some(tokio::spawn(hear_and_tell(Arc::clone(hub))));
        }
        fresh
    };
    if fresh || record {
        note(hub, "mic", "", by, if record { "recording" } else { "started" });
    }
    hub.publish_later(&["audio"]);
    Ok(())
}

/// The microphone's task: it ends by itself, or is aborted by [`mic_off`].
async fn hear_and_tell(hub: AppState) {
    let r = hear(&hub).await;
    if let Err(e) = &r {
        tracing::warn!("microphone: {e}");
        note(&hub, "mic", "", "hub", "failed");
    }
    {
        let mut st = lock(&hub.hw.st);
        st.audio.mic = None;
        if let Err(e) = r {
            st.audio.error = Some(e.message().to_owned());
        }
    }
    hub.publish("audio").await;
}

/// Turn the microphone off; an unfinished recording is dropped.
pub fn mic_off(hub: &AppState) {
    {
        let mut st = lock(&hub.hw.st);
        if let Some(t) = st.audio.mic_task.take() {
            // dropping the task drops `arecord`, which closes the microphone
            t.abort();
        }
        st.audio.mic = None;
    }
    hub.publish_later(&["audio"]);
}

/// Forget the recording, or only this one.
pub fn forget_recording(hub: &AppState, id: Option<u64>) {
    {
        let mut st = lock(&hub.hw.st);
        if id.is_none_or(|i| st.audio.recording.as_ref().is_some_and(|r| r.id == i)) {
            st.audio.recording = None;
        }
    }
    hub.publish_later(&["audio"]);
}

/// Read the microphone until its time is over and the recording, if one is made, is complete.
async fn hear(hub: &AppState) -> Result<()> {
    let mut child = hub.sys.mic_open()?;
    let mut sound = child.stdout.take().ok_or_else(|| Error::internal("arecord has no output"))?;
    let mut block = vec![0u8; BLOCK];
    let mut left: Vec<i16> = Vec::with_capacity(BLOCK / pcm::FRAME);
    for n in 0usize.. {
        match tokio::time::timeout(Duration::from_secs(3), sound.read_exact(&mut block)).await {
            Ok(Ok(_)) => {}
            Ok(Err(_)) => {
                let out = child.wait_with_output().await?;
                return Err(Error::Unavailable(said("arecord", &out.stderr, out.status).unwrap_or_else(|| "arecord: ended".into())));
            }
            Err(_) => return Err(Error::Unavailable("arecord: no sound arrives".into())),
        }
        if n < SETTLE {
            continue;
        }
        left.clear();
        // the left channel is the microphone, the right one a copy of the right output
        left.extend(block.chunks_exact(pcm::FRAME).filter_map(|f| Some(i16::from_le_bytes([*f.first()?, *f.get(1)?]))));
        let (recorded, done) = {
            let mut st = lock(&hub.hw.st);
            let a = &mut st.audio;
            let Some(m) = a.mic.as_mut() else { return Ok(()) };
            m.level = Some(pcm::level_db(&left));
            if let Some(r) = m.rec.as_mut() {
                let room = record_frames().saturating_sub(r.len());
                r.extend(left.iter().take(room));
            }
            let recorded = match m.rec.take_if(|r| r.len() >= record_frames()) {
                Some(samples) => {
                    a.recordings += 1;
                    a.recording = Some(Recording { id: a.recordings, at: now_unix(), samples: Arc::new(samples) });
                    Some(a.recordings)
                }
                None => None,
            };
            (recorded, m.rec.is_none() && Instant::now() >= m.until)
        };
        if let Some(id) = recorded {
            let h = Arc::clone(hub);
            tokio::spawn(async move {
                tokio::time::sleep(KEEP).await;
                forget_recording(&h, Some(id));
            });
        }
        if done {
            break;
        }
        if recorded.is_some() || n % SEND_EVERY == 0 {
            hub.publish("audio").await;
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::hw::{Output, patch_settings};

    /// A hub of this model under a fresh folder, with stand-ins for the ALSA programs: `aplay`
    /// keeps what it was given, `arecord` gives out `mic.raw` again and again, `alsactl` keeps
    /// the state file and prints it.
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
        std::fs::create_dir_all(root.join("run"))?;
        let r = root.display();
        for (name, body) in [
            ("aplay", format!("echo \"$*\" >> {r}/aplay.args\ncat >> {r}/played.raw")),
            ("arecord", format!("while :; do cat {r}/mic.raw || exit 1; done")),
            ("alsactl", format!("while [ \"$1\" != -f ]; do shift; done\nif [ \"$2\" = - ]; then cat {r}/mixer; else cp \"$2\" {r}/mixer; fi")),
        ] {
            crate::testing::script(&bin.join(name), &format!("#!/bin/sh\n{body}\n"))?;
        }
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
        assert!(refused(play_recording(&hub, "t").await.map(|_| ())));
        assert!(refused(listen(&hub, false, "t")));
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
        // the settings can still be changed; the gain is set when the driver is there
        assert!(patch_settings(&hub, &json!({"audio": {"mic_gain": 10}})).await.is_ok());
        assert!(!root.join("mixer").exists());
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

    #[tokio::test]
    async fn the_microphone_is_the_left_channel_and_its_recording_plays() -> Result<()> {
        let (root, hub) = hub("mic", "essential", true)?;
        start(&hub);
        // left: a tone at a tenth of full scale (-20 dB); right, the echo reference: full scale
        let raw: Vec<u8> = (0..48_000)
            .flat_map(|i| {
                let x = (i as f32 * 0.13).sin();
                let (l, r) = ((x * 3_276.7) as i16, (x * 32_767.0) as i16);
                [l.to_le_bytes(), r.to_le_bytes()].concat()
            })
            .collect();
        std::fs::write(root.join("mic.raw"), raw)?;
        listen(&hub, false, "t")?;
        let v = until(&hub, |v| !v["mic"]["level_db"].is_null()).await;
        let level = v["mic"]["level_db"].as_f64().unwrap_or(0.0);
        assert!((level + 20.0).abs() < 0.3, "{level}");
        mic_off(&hub);
        assert_eq!(state_json(&hub)["mic"], json!({"on": false, "until": null, "level_db": null, "recorded_ms": null}));

        assert!(matches!(play_recording(&hub, "t").await, Err(Error::NotFound(_))));
        listen(&hub, true, "t")?;
        assert!(matches!(listen(&hub, true, "t"), Err(Error::Busy(_))));
        let v = until(&hub, |v| !v["recording"].is_null() && v["mic"]["on"] == json!(false)).await;
        assert_eq!(v["recording"]["ms"], json!(RECORD_MS));
        assert_eq!(v["mic"]["on"], json!(false), "the microphone goes off after the recording");
        patch_settings(&hub, &json!({"audio": {"volume": 100}})).await?;
        assert_eq!(play_recording(&hub, "t").await?.result, "playing");
        until(&hub, |v| !v["playing"].is_null()).await;
        until(&hub, |v| v["playing"].is_null()).await;
        let f = frames(&root);
        let top = f.iter().map(|x| i32::from(x[1]).abs()).max().unwrap_or(0);
        assert!((3_200..=3_300).contains(&top), "{top}");
        assert!(f.iter().all(|x| x[0] == 0), "a recording does not reach the left output either");
        forget_recording(&hub, None);
        assert!(state_json(&hub)["recording"].is_null());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn the_gain_is_set_when_changed_and_at_start() -> Result<()> {
        let (root, hub) = hub("gain", "essential", true)?;
        start(&hub);
        assert!(!root.join("mixer").exists(), "0 dB is what the converter starts with");
        patch_settings(&hub, &json!({"audio": {"mic_gain": 24}})).await?;
        assert!(std::fs::read_to_string(root.join("mixer"))?.contains("value.0 12\n"));
        std::fs::remove_file(root.join("mixer"))?;
        patch_settings(&hub, &json!({"audio": {"volume": 20}})).await?;
        assert!(!root.join("mixer").exists(), "only when it changes");
        start(&hub);
        for _ in 0..100 {
            if root.join("mixer").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(root.join("mixer").exists(), "again after a restart of the hub");
        // a gain the converter does not take is not saved
        crate::testing::script(&root.join("bin/alsactl"), "#!/bin/sh\necho 'no such control' >&2\nexit 0\n")?;
        let r = patch_settings(&hub, &json!({"audio": {"mic_gain": 30}})).await;
        assert!(matches!(r, Err(Error::Unavailable(m)) if m == "alsactl: no such control"));
        assert_eq!(lock(&hub.hw.st).settings.audio.mic_gain, 24);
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
