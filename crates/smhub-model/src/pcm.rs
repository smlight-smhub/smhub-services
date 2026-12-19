//! Sound for the 3.5 mm socket: melodies turned into samples, and the volume. The socket's
//! converter takes 48 kHz, 16 bit, stereo and nothing else, and has no volume of its own, so
//! both are done here. No sound file is stored anywhere. Every sound of the hub passes
//! [`Stream::fill`], which also keeps the left output silent on today's boards.

use crate::hardware::SOCKET_RIGHT_ONLY;
use crate::rtttl::{Melody, Note};

/// Frames per second.
pub const RATE: u32 = 48_000;
/// Bytes of one frame: two channels of 16 bits, little endian.
pub const FRAME: usize = 4;
/// Silence before each sound: the converter fades in for about 45 ms when a stream starts, which
/// would swallow the first note.
const LEAD_MS: u32 = 60;
/// Loudest sample of a melody at full volume, as a share of full scale.
const PEAK: f32 = 0.5;
/// One period of the tone, interpolated.
const TABLE: usize = 512;

/// Amplitude for a volume of 0 to 100: the cube, which sounds even from quiet to loud (50 is
/// 18 dB below 100).
pub fn gain(volume: u32) -> f32 {
    let v = volume.min(100) as f32 / 100.0;
    v * v * v
}

fn frames(ms: u32) -> usize {
    (u64::from(ms) * u64::from(RATE) / 1000) as usize
}

/// A bell-like tone: the note with a little of its octave and twelfth.
fn tone_table() -> Vec<f32> {
    let wave = |i: usize| {
        let x = i as f32 / TABLE as f32 * std::f32::consts::TAU;
        x.sin() + 0.35 * (2.0 * x).sin() + 0.12 * (3.0 * x).sin()
    };
    let top = (0..TABLE).map(|i| wave(i).abs()).fold(f32::EPSILON, f32::max);
    (0..=TABLE).map(|i| wave(i % TABLE) / top * PEAK).collect()
}

/// A melody as a stream of frames, made piece by piece as the player takes them.
#[derive(Debug)]
pub struct Stream {
    notes: Vec<Note>,
    table: Vec<f32>,
    /// Frames of silence left before the first note.
    lead: usize,
    /// The note, and the frame within it.
    note: usize,
    at: usize,
    /// Where the note's tone is in its period, and how far it has faded.
    phase: f32,
    decay: f32,
    /// The volume at the end of the last buffer.
    gain: Option<f32>,
}

impl Stream {
    pub fn melody(m: &Melody) -> Self {
        Self { notes: m.notes.clone(), table: tone_table(), lead: frames(LEAD_MS), note: 0, at: 0, phase: 0.0, decay: 1.0, gain: None }
    }

    /// The next frame at full volume, `None` at the end.
    fn next(&mut self) -> Option<f32> {
        if self.lead > 0 {
            self.lead -= 1;
            return Some(0.0);
        }
        loop {
            let n = self.notes.get(self.note)?;
            let len = frames(n.ms);
            if self.at >= len {
                self.note += 1;
                self.at = 0;
                self.phase = 0.0;
                self.decay = 1.0;
                continue;
            }
            let i = self.at;
            self.at += 1;
            if n.hz == 0 {
                return Some(0.0);
            }
            let pos = self.phase * TABLE as f32;
            let k = (pos as usize).min(TABLE - 1);
            let (a, b) = (self.table.get(k).copied()?, self.table.get(k + 1).copied()?);
            let wave = a + (b - a) * (pos - k as f32);
            self.phase = (self.phase + n.hz as f32 / RATE as f32).fract();
            // a soft start (5 ms) and end (12 ms), so that no note clicks, and a fading tone
            let start = (i as f32 / frames(5) as f32).min(1.0);
            let end = ((len - i) as f32 / frames(12) as f32).min(1.0);
            self.decay *= 0.999_88;
            return Some(wave * start * end * (0.35 + 0.65 * self.decay));
        }
    }

    /// Fill `buf` with whole frames at this volume (see [`gain`]) and return the bytes written;
    /// 0 at the end. A changed volume is reached over the length of the buffer, without a click.
    /// The left output gets silence while [`SOCKET_RIGHT_ONLY`] says so.
    pub fn fill(&mut self, buf: &mut [u8], gain: f32) -> usize {
        let from = self.gain.unwrap_or(gain);
        let count = (buf.len() / FRAME).max(1) as f32;
        self.gain = Some(gain);
        let mut n = 0;
        for (i, frame) in buf.chunks_exact_mut(FRAME).enumerate() {
            let Some(v) = self.next() else { break };
            let g = from + (gain - from) * (i as f32 / count);
            let s = ((v * g * 32_767.0).round() as i16).to_le_bytes();
            let (left, right) = frame.split_at_mut(FRAME / 2);
            left.copy_from_slice(if SOCKET_RIGHT_ONLY { &[0, 0] } else { &s });
            right.copy_from_slice(&s);
            n += FRAME;
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtttl;

    fn all(mut s: Stream, gain: f32) -> Vec<[i16; 2]> {
        let mut out = Vec::new();
        let mut buf = [0u8; 4800];
        loop {
            let n = s.fill(&mut buf, gain);
            if n == 0 {
                return out;
            }
            out.extend(buf[..n].chunks_exact(FRAME).map(|f| [i16::from_le_bytes([f[0], f[1]]), i16::from_le_bytes([f[2], f[3]])]));
        }
    }

    fn melody(text: &str) -> Melody {
        rtttl::parse(text).unwrap_or(Melody { name: String::new(), notes: Vec::new() })
    }

    #[test]
    fn a_melody_has_its_length_and_its_note() {
        // a5 (880 Hz) for 500 ms, a rest, the same again
        let m = melody("t:d=4,o=5,b=120:a,p,a");
        let pcm = all(Stream::melody(&m), 1.0);
        assert_eq!(pcm.len(), frames(LEAD_MS) + frames(m.duration_ms()));
        let lead = frames(LEAD_MS);
        assert!(pcm[..lead].iter().all(|f| *f == [0, 0]), "the lead is silent");
        assert!(pcm[lead + frames(500)..lead + frames(1000)].iter().all(|f| *f == [0, 0]), "the rest is silent");
        // rising zero crossings of the first note: the pitch
        let note = &pcm[lead..lead + frames(500)];
        let ups = note.windows(2).filter(|w| w[0][1] <= 0 && w[1][1] > 0).count();
        assert!((435..=445).contains(&ups), "{ups} periods in 500 ms of 880 Hz");
        let top = note.iter().map(|f| i32::from(f[1]).abs()).max().unwrap_or(0);
        assert!((14_000..=16_400).contains(&top), "{top}");
        // it starts and ends softly
        assert!(note[0][1].abs() < 50 && note[note.len() - 1][1].abs() < 50);
    }

    /// Not one sample other than silence may go to the left output, at full volume.
    #[test]
    fn the_left_output_stays_silent() {
        for (id, text) in rtttl::PRESETS {
            let pcm = all(Stream::melody(&melody(text)), 1.0);
            assert!(pcm.iter().all(|f| f[0] == 0), "{id} on the left output");
            assert!(pcm.iter().any(|f| f[1] != 0), "{id} on the right output");
        }
    }

    #[test]
    fn the_volume_changes_without_a_step() {
        assert!(gain(0) == 0.0 && gain(100) == 1.0 && gain(50) == 0.125);
        // the same tone twice: once as it is, once turned down between two buffers
        let tone = melody("t:d=1,o=5,b=60:a");
        let (mut plain, mut turned) = (Stream::melody(&tone), Stream::melody(&tone));
        let mut buf = vec![0u8; 9600];
        let mut read = |s: &mut Stream, gain: f32| {
            s.fill(&mut buf, gain);
            buf.chunks_exact(FRAME).map(|f| f32::from(i16::from_le_bytes([f[2], f[3]]))).collect::<Vec<_>>()
        };
        // past the silence at the start and the soft start
        for _ in 0..3 {
            assert_eq!(read(&mut plain, 1.0), read(&mut turned, 1.0));
        }
        let (a, b) = (read(&mut plain, 1.0), read(&mut turned, 0.1));
        // the second volume is reached over this buffer, evenly
        let mut seen = 0;
        for (i, (a, b)) in a.iter().zip(&b).enumerate().filter(|(_, (a, _))| a.abs() > 2_000.0) {
            let want = 1.0 - 0.9 * i as f32 / 2400.0;
            assert!((b / a - want).abs() < 0.002, "frame {i}: {} for {want}", b / a);
            seen += 1;
        }
        assert!(seen > 1_000, "{seen} frames loud enough to tell");
        let (a, b) = (read(&mut plain, 1.0), read(&mut turned, 0.1));
        assert!(a.iter().zip(&b).all(|(a, b)| (b - a * 0.1).abs() <= 1.0), "and kept from then on");
    }
}
