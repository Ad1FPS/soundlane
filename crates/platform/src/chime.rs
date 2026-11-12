//! Short procedural mute/unmute chime.
//!
//! One sound remains: two gentle sine notes a perfect fifth apart. The rising
//! pair means "unmuted", the falling pair means "muted". Each volume is
//! rendered once into an in-memory 16-bit mono 44.1 kHz WAV buffer and played
//! through `PlaySoundW`. No asset files are involved.

use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::sync::{Mutex, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

const SAMPLE_RATE: u32 = 44_100;
const WAV_HEADER_LEN: usize = 44;
/// Peak amplitude at 100 % volume, as a fraction of full scale.
const MAX_PEAK: f32 = 0.20;

/// Rendered WAVs keyed by direction and volume. Entries are leaked once and
/// never removed, so a pointer handed to the asynchronous `PlaySoundW` stays
/// valid for the rest of the process.
type WavCache = Mutex<HashMap<(bool, u8), &'static [u8]>>;
static WAV_CACHE: OnceLock<WavCache> = OnceLock::new();

/// Plays the descending mute chime at `volume` (0..=100) without blocking.
///
/// A volume of 0 plays nothing.
pub fn play_mute_chime(volume: u8) {
    play(false, volume);
}

/// Plays the ascending unmute chime at `volume` (0..=100) without blocking.
///
/// A volume of 0 plays nothing.
pub fn play_unmute_chime(volume: u8) {
    play(true, volume);
}

/// Peak amplitude as a fraction of full scale for a chime volume in 0..=100.
///
/// The curve is quadratic so the slider feels even: volume 55 is about the old
/// quiet 0.06 level, 100 is about three times louder, and 10 is barely audible.
/// Values above 100 are clamped to 100.
pub fn chime_peak(volume: u8) -> f32 {
    let normalized = f32::from(volume.min(100)) / 100.0;
    MAX_PEAK * normalized * normalized
}

fn play(rising: bool, volume: u8) {
    if volume == 0 {
        return;
    }
    // SAFETY: `bytes` points into a leaked WAV buffer that stays alive for the
    // whole process, which is required while `PlaySoundW` reads it
    // asynchronously. The pointer is valid and NUL termination does not apply to
    // `SND_MEMORY`.
    let bytes = wav_for(rising, volume);
    unsafe {
        let _ = PlaySoundW(
            PCWSTR(bytes.as_ptr().cast()),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}

fn wav_for(rising: bool, volume: u8) -> &'static [u8] {
    let volume = volume.min(100);
    let cache = WAV_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(wav) = cache.get(&(rising, volume)) {
        return wav;
    }
    let wav: &'static [u8] =
        Box::leak(encode_wav(&soft_samples(rising, volume)).into_boxed_slice());
    cache.insert((rising, volume), wav);
    wav
}

/// Two sine notes a perfect fifth apart, each 120 ms with a 20 ms attack and an
/// exponential decay. Unmute rises (440 -> 660 Hz), mute falls (660 -> 440 Hz).
fn soft_samples(rising: bool, volume: u8) -> Vec<i16> {
    let note_len = SAMPLE_RATE as usize * 120 / 1000;
    let frequencies = if rising {
        [440.0, 660.0]
    } else {
        [660.0, 440.0]
    };
    let attack_samples = SAMPLE_RATE as f32 * 0.020;
    let mut samples = Vec::with_capacity(note_len * 2);

    for &frequency in &frequencies {
        let mut phase = 0.0_f32;
        for index in 0..note_len {
            let progress = index as f32 / (note_len - 1) as f32;
            let attack = (index as f32 / attack_samples).min(1.0);
            let attack = 0.5 - 0.5 * (PI * attack).cos();
            let decay = (-4.5 * progress).exp();
            samples.push(phase.sin() * attack * decay);
            phase += TAU * frequency / SAMPLE_RATE as f32;
        }
    }

    finish(samples, chime_peak(volume), 2, 10)
}

/// Normalises a floating-point render to the requested peak and applies
/// raised-cosine edge fades, then quantises to 16-bit samples. Both ends are
/// exactly silent; a target peak of 0 produces silence.
fn finish(samples: Vec<f32>, target_peak: f32, fade_in_ms: u32, fade_out_ms: u32) -> Vec<i16> {
    let peak = samples
        .iter()
        .fold(0.0_f32, |max, sample| max.max(sample.abs()));
    let gain = if peak > 0.0 { target_peak / peak } else { 0.0 };
    let total = samples.len();
    let fade_in = (SAMPLE_RATE as usize * fade_in_ms as usize / 1000).max(1);
    let fade_out = (SAMPLE_RATE as usize * fade_out_ms as usize / 1000).max(1);
    let scale = i16::MAX as f32;

    samples
        .into_iter()
        .enumerate()
        .map(|(index, sample)| {
            let rise = (index as f32 / fade_in as f32).min(1.0);
            let rise = 0.5 - 0.5 * (PI * rise).cos();
            let fall = ((total - 1 - index) as f32 / fade_out as f32).min(1.0);
            let fall = 0.5 - 0.5 * (PI * fall).cos();
            (sample * gain * rise * fall * scale).round() as i16
        })
        .collect()
}

fn encode_wav(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(WAV_HEADER_LEN + data_len as usize);

    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1_u16.to_le_bytes()); // mono
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2_u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16_u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());

    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_values(wav: &[u8]) -> Vec<i16> {
        wav[WAV_HEADER_LEN..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair))
            .collect()
    }

    fn u16_at(bytes: &[u8], offset: usize) -> u16 {
        u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
    }

    fn u32_at(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    }

    fn zero_crossings(samples: &[i16]) -> usize {
        samples
            .windows(2)
            .filter(|pair| (pair[0] < 0) != (pair[1] < 0))
            .count()
    }

    fn max_abs(samples: &[i16]) -> i32 {
        samples
            .iter()
            .map(|sample| i32::from(*sample).abs())
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn chime_peak_is_silent_at_zero() {
        assert_eq!(chime_peak(0), 0.0);
    }

    #[test]
    fn chime_peak_matches_the_quadratic_curve() {
        // 55 is about the old quiet 0.06 peak; 100 is the maximum 0.20.
        assert!((chime_peak(55) - 0.06).abs() < 0.001, "{}", chime_peak(55));
        assert!((chime_peak(100) - 0.20).abs() < 1e-6);
        assert!((chime_peak(10) - 0.002).abs() < 1e-6);
        assert!((chime_peak(50) - 0.05).abs() < 1e-6);
    }

    #[test]
    fn chime_peak_is_monotonic_and_clamps_above_100() {
        let mut previous = chime_peak(0);
        for volume in 1..=100 {
            let peak = chime_peak(volume);
            assert!(peak >= previous, "volume {volume} is quieter than before");
            previous = peak;
        }
        assert_eq!(chime_peak(100), chime_peak(101));
        assert_eq!(chime_peak(100), chime_peak(255));
    }

    #[test]
    fn wav_header_describes_pcm_16_bit_mono_44k() {
        for volume in [0, 55, 100] {
            for rising in [false, true] {
                let wav = wav_for(rising, volume);
                assert_eq!(&wav[0..4], b"RIFF");
                assert_eq!(u32_at(wav, 4) as usize, wav.len() - 8);
                assert_eq!(&wav[8..12], b"WAVE");
                assert_eq!(&wav[12..16], b"fmt ");
                assert_eq!(u32_at(wav, 16), 16, "fmt chunk size");
                assert_eq!(u16_at(wav, 20), 1, "PCM format");
                assert_eq!(u16_at(wav, 22), 1, "mono");
                assert_eq!(u32_at(wav, 24), SAMPLE_RATE);
                assert_eq!(u32_at(wav, 28), SAMPLE_RATE * 2, "byte rate");
                assert_eq!(u16_at(wav, 32), 2, "block align");
                assert_eq!(u16_at(wav, 34), 16, "bits per sample");
                assert_eq!(&wav[36..40], b"data");
                assert_eq!(u32_at(wav, 40) as usize, wav.len() - 44);
            }
        }
    }

    #[test]
    fn wav_length_is_two_120_ms_notes() {
        for volume in [0, 55, 100] {
            for rising in [false, true] {
                let wav = wav_for(rising, volume);
                let data_len = u32_at(wav, 40) as usize;
                assert_eq!(wav.len(), WAV_HEADER_LEN + data_len);
                let seconds = data_len as f32 / 2.0 / SAMPLE_RATE as f32;
                assert!((seconds - 0.240).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn first_and_last_samples_are_near_zero() {
        for volume in [55, 100] {
            for rising in [false, true] {
                let samples = sample_values(wav_for(rising, volume));
                assert!(samples[0].abs() <= 1, "first sample {:?}", samples[0]);
                let last = samples[samples.len() - 1];
                assert!(last.abs() <= 1, "last sample {last:?}");
            }
        }
    }

    #[test]
    fn mute_falls_and_unmute_rises() {
        // The first note of the mute pair is the higher pitch; unmute reverses
        // the pair. Count zero crossings because the exponential decay makes
        // the second note quieter regardless of pitch.
        let mute = sample_values(wav_for(false, 55));
        let middle = mute.len() / 2;
        assert!(zero_crossings(&mute[..middle]) > zero_crossings(&mute[middle..]));

        let unmute = sample_values(wav_for(true, 55));
        assert!(zero_crossings(&unmute[..middle]) < zero_crossings(&unmute[middle..]));
    }

    #[test]
    fn volume_zero_renders_silence() {
        for rising in [false, true] {
            let samples = sample_values(wav_for(rising, 0));
            assert!(samples.iter().all(|sample| *sample == 0));
        }
    }

    #[test]
    fn rendered_peak_follows_the_volume_curve() {
        for rising in [false, true] {
            for volume in [10, 55, 100] {
                let expected = chime_peak(volume) * i16::MAX as f32;
                let actual = max_abs(&sample_values(wav_for(rising, volume))) as f32;
                assert!(
                    (actual - expected).abs() <= 2.0,
                    "rising={rising} volume={volume} peak {actual} != {expected}"
                );
            }
        }
    }

    #[test]
    fn maximum_volume_stays_below_full_scale() {
        for rising in [false, true] {
            assert!(max_abs(&sample_values(wav_for(rising, 100))) < i16::MAX as i32);
        }
    }

    #[test]
    fn louder_volumes_render_louder_sounds() {
        for rising in [false, true] {
            let quiet = max_abs(&sample_values(wav_for(rising, 10)));
            let medium = max_abs(&sample_values(wav_for(rising, 55)));
            let loud = max_abs(&sample_values(wav_for(rising, 100)));
            assert!(quiet < medium && medium < loud);
        }
    }

    #[test]
    fn generated_buffers_are_deterministic() {
        for rising in [false, true] {
            for volume in [0, 55, 100] {
                assert_eq!(wav_for(rising, volume), wav_for(rising, volume));
            }
        }
    }

    #[test]
    fn mute_and_unmute_differ() {
        for volume in [55, 100] {
            assert_ne!(wav_for(false, volume), wav_for(true, volume));
        }
    }
}
