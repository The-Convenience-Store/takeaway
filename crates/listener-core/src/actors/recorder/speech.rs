use std::path::Path;

use takeaway_audio_utils::Source;
use takeaway_mp3::StereoStreamEncoder;

const WINDOW_MS: u32 = 30;
// -70 dBFS: well below quiet speech, well above what silence and the recorder's masked mic
// decode to. Erring loud keeps audio; it never drops it.
const SPEECH_RMS: f32 = 0.0003;
const PAD_WINDOWS: usize = 17;
// Silent stretches up to ~2 s stay; longer ones are cut down to the pads.
const BRIDGE_WINDOWS: usize = 34;
// Samples a stretch is shifted by after one more trip through the recorder's encoder and our
// decoder, measured by `roundtrip_delay_is_measured`.
const ROUNDTRIP_DELAY: f64 = 1681.;

#[derive(Debug)]
pub enum Speech {
    /// Nobody is heard anywhere in the chunk.
    Silent,
    /// Too little silence to be worth cutting; send the chunk as it is.
    Unchanged,
    Trimmed(SpeechMap),
}

/// Kept stretches of a trimmed copy, so times in it map back to the original chunk.
#[derive(Debug)]
pub struct SpeechMap {
    rate: f64,
    /// `(original start, trimmed start, length)` in samples, ordered.
    kept: Vec<(usize, usize, usize)>,
    removed: usize,
}

impl SpeechMap {
    pub fn original_seconds(&self, seconds: f64) -> f64 {
        let at = seconds * self.rate - ROUNDTRIP_DELAY;
        let (original, trimmed, _) = self
            .kept
            .iter()
            .rev()
            .find(|(_, trimmed, _)| *trimmed as f64 <= at)
            .unwrap_or(&self.kept[0]);
        ((at + *original as f64 - *trimmed as f64) / self.rate).max(0.)
    }

    pub fn removed_seconds(&self) -> f64 {
        self.removed as f64 / self.rate
    }
}

/// Finds speech in a recorded stereo chunk (mic and system channels) and, when it holds long
/// silences, writes a copy without them to `target`. `expected_ms` is the chunk's length; audio
/// that decodes shorter is an error so a damaged file is never judged silent.
pub fn trim_silence(source: &Path, target: &Path, expected_ms: u64) -> std::io::Result<Speech> {
    let decoder = takeaway_audio_utils::source_from_path(source).map_err(std::io::Error::other)?;
    let rate = u32::from(decoder.sample_rate());
    let channels = u16::from(decoder.channels()) as usize;
    let samples: Vec<f32> = decoder.collect();
    let frames = samples.len() / channels;
    if frames as u64 * 1000 / rate as u64 + 250 < expected_ms {
        return Err(std::io::Error::other(
            "Chunk decoded shorter than it was recorded",
        ));
    }
    let window = (rate * WINDOW_MS / 1000) as usize;
    let active: Vec<bool> = samples
        .chunks(window * channels)
        .map(|block| {
            (0..channels).any(|channel| {
                let heard = block.iter().skip(channel).step_by(channels);
                let energy: f32 = heard.clone().map(|sample| sample * sample).sum();
                energy / heard.count() as f32 > SPEECH_RMS * SPEECH_RMS
            })
        })
        .collect();
    let mut kept: Vec<(usize, usize)> = Vec::new();
    for (index, _) in active.iter().enumerate().filter(|(_, heard)| **heard) {
        let (start, end) = (
            index.saturating_sub(PAD_WINDOWS),
            (index + 1 + PAD_WINDOWS).min(active.len()),
        );
        match kept.last_mut() {
            Some(last) if start <= last.1 + BRIDGE_WINDOWS => last.1 = end,
            _ => kept.push((start, end)),
        }
    }
    if kept.is_empty() {
        return Ok(Speech::Silent);
    }
    let removed = active.len() - kept.iter().map(|(start, end)| end - start).sum::<usize>();
    if channels != 2 || removed < BRIDGE_WINDOWS {
        return Ok(Speech::Unchanged);
    }
    let mut encoder = StereoStreamEncoder::new(rate).map_err(std::io::Error::other)?;
    let mut bytes = Vec::new();
    let mut map = Vec::with_capacity(kept.len());
    let mut written = 0;
    for (start, end) in kept {
        let (start, end) = (start * window, (end * window).min(frames));
        let stretch = &samples[start * 2..end * 2];
        let left: Vec<f32> = stretch.iter().step_by(2).copied().collect();
        let right: Vec<f32> = stretch.iter().skip(1).step_by(2).copied().collect();
        encoder
            .encode_f32(&left, &right, &mut bytes)
            .map_err(std::io::Error::other)?;
        map.push((start, written, end - start));
        written += end - start;
    }
    encoder.flush(&mut bytes).map_err(std::io::Error::other)?;
    std::fs::write(target, bytes)?;
    Ok(Speech::Trimmed(SpeechMap {
        rate: rate as f64,
        kept: map,
        removed: frames - written,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 16_000;

    fn encode(path: &Path, mic: &[f32], system: &[f32]) {
        let mut encoder = StereoStreamEncoder::new(RATE).unwrap();
        let mut bytes = Vec::new();
        encoder.encode_f32(mic, system, &mut bytes).unwrap();
        encoder.flush(&mut bytes).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn decode(path: &Path) -> Vec<f32> {
        takeaway_audio_utils::source_from_path(path)
            .unwrap()
            .collect::<Vec<f32>>()
            .chunks(2)
            .map(|frame| frame[0].abs().max(frame[1].abs()))
            .collect()
    }

    fn speech() -> Vec<f32> {
        let reader =
            hound::WavReader::open(takeaway_data::english_1::AUDIO_PART2_16000HZ_PATH).unwrap();
        assert_eq!(reader.spec().sample_rate, RATE);
        reader
            .into_samples::<i16>()
            .map(|sample| sample.unwrap() as f32 / i16::MAX as f32)
            .collect()
    }

    fn seconds(value: f64) -> usize {
        (value * RATE as f64) as usize
    }

    /// Mic speech at 2-12 s and 40-48 s, the remote side's speech at 25-29 s, silence elsewhere.
    fn meeting(gain: f32) -> (Vec<f32>, Vec<f32>) {
        let speech: Vec<f32> = speech().into_iter().map(|sample| sample * gain).collect();
        let (mut mic, mut system) = (vec![0.; seconds(60.)], vec![0.; seconds(60.)]);
        mic[seconds(2.)..seconds(12.)].copy_from_slice(&speech[..seconds(10.)]);
        mic[seconds(40.)..seconds(48.)].copy_from_slice(&speech[seconds(10.)..seconds(18.)]);
        system[seconds(25.)..seconds(29.)].copy_from_slice(&speech[seconds(18.)..seconds(22.)]);
        (mic, system)
    }

    #[test]
    fn roundtrip_delay_is_measured() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("click.mp3");
        let mut mic = vec![0.; seconds(1.)];
        mic[seconds(0.5)] = 0.9;
        encode(&path, &mic, &vec![0.; mic.len()]);
        let decoded = decode(&path);
        let peak = (0..decoded.len())
            .max_by(|a, b| decoded[*a].total_cmp(&decoded[*b]))
            .unwrap();
        assert!(
            (peak as f64 - seconds(0.5) as f64 - ROUNDTRIP_DELAY).abs() <= 8.,
            "peak moved by {}",
            peak - seconds(0.5)
        );
    }

    #[test]
    fn silent_chunk_is_silent() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("chunk.mp3");
        encode(&source, &vec![0.; seconds(60.)], &vec![0.; seconds(60.)]);
        let speech = trim_silence(&source, &dir.path().join("speech.mp3"), 60_000).unwrap();
        assert!(matches!(speech, Speech::Silent), "{speech:?}");
    }

    #[test]
    fn short_or_broken_audio_errors_instead_of_reading_as_silence() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("chunk.mp3");
        encode(&source, &vec![0.; seconds(10.)], &vec![0.; seconds(10.)]);
        let target = dir.path().join("speech.mp3");
        assert!(trim_silence(&source, &target, 60_000).is_err());
        std::fs::write(&source, b"not audio").unwrap();
        assert!(trim_silence(&source, &target, 1_000).is_err());
    }

    #[test]
    fn steady_speech_is_sent_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("chunk.mp3");
        let speech = &speech()[..seconds(20.)];
        encode(&source, speech, &vec![0.; speech.len()]);
        let result = trim_silence(&source, &dir.path().join("speech.mp3"), 20_000).unwrap();
        assert!(matches!(result, Speech::Unchanged), "{result:?}");
    }

    #[test]
    fn long_silences_are_cut_and_times_map_back() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("chunk.mp3");
        let target = dir.path().join("speech.mp3");
        let (mut mic, mut system) = meeting(1.);
        let clicks = [3.0, 11.5, 26.25, 41.0, 47.5];
        for (index, at) in clicks.iter().enumerate() {
            let track = if index == 2 { &mut system } else { &mut mic };
            track[seconds(*at)] = 1.;
        }
        encode(&source, &mic, &system);

        let started = std::time::Instant::now();
        let Speech::Trimmed(map) = trim_silence(&source, &target, 60_000).unwrap() else {
            panic!("expected a trimmed copy");
        };
        eprintln!(
            "60 s chunk: {:.1} s of silence cut in {:?}",
            map.removed_seconds(),
            started.elapsed()
        );
        assert!(
            (30.0..=35.1).contains(&map.removed_seconds()),
            "{}",
            map.removed_seconds()
        );

        let original = decode(&source);
        let trimmed = decode(&target);
        assert!(trimmed.len() < original.len() / 2);
        let peak = |audio: &[f32], around: usize| {
            let range = around.saturating_sub(seconds(0.02))..(around + seconds(0.02));
            range
                .clone()
                .max_by(|a, b| audio[*a].total_cmp(&audio[*b]))
                .unwrap()
        };
        let mut search = 0;
        for at in clicks {
            let in_original = peak(&original, seconds(at) + ROUNDTRIP_DELAY as usize);
            let in_trimmed = (search..trimmed.len())
                .find(|index| trimmed[*index] > 0.8)
                .unwrap_or_else(|| panic!("click at {at} s was cut"));
            search = in_trimmed + seconds(0.1);
            let mapped = map.original_seconds(in_trimmed as f64 / RATE as f64);
            let expected = in_original as f64 / RATE as f64;
            assert!(
                (mapped - expected).abs() < 0.002,
                "click at {at} s mapped to {mapped}, expected {expected}"
            );
        }
    }

    #[test]
    fn quiet_speech_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("chunk.mp3");
        let target = dir.path().join("speech.mp3");
        // Peaks near -40 dBFS: a soft talker far from the mic.
        let gain = 0.01;
        let (mic, system) = meeting(gain);
        encode(&source, &mic, &system);
        let Speech::Trimmed(map) = trim_silence(&source, &target, 60_000).unwrap() else {
            panic!("expected a trimmed copy");
        };
        let delay = ROUNDTRIP_DELAY as usize;
        for (index, sample) in mic
            .iter()
            .zip(&system)
            .map(|(a, b)| a.abs().max(b.abs()))
            .enumerate()
        {
            // Anything above -60 dBFS before the gain is speech, not room tone.
            if sample > gain * 0.001 {
                let at = index + delay;
                assert!(
                    map.kept
                        .iter()
                        .any(|(from, _, len)| (*from..from + len).contains(&at)),
                    "speech at {:.2} s was cut",
                    index as f64 / RATE as f64
                );
            }
        }
    }
}
