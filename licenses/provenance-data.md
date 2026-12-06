# Test data provenance

Every recording and transcript in `crates/data/src` comes from one meeting of the
[AMI Meeting Corpus](https://groups.inf.ed.ac.uk/ami/corpus/): **IS1008a**, a 15-minute,
four-person AMI scenario meeting. The doubletalk pair in `crates/aec/data/inputs` is made from
the same meeting. None of it ships in the app: `takeaway-data` is only a dev-dependency, and
`crates/audio-mock`, the one crate that depends on it normally, is itself only a dev-dependency
of the desktop app.

## Licence and attribution

The AMI Meeting Corpus signals, transcripts and manual annotations are licensed under the
[Creative Commons Attribution 4.0 International licence (CC BY 4.0)](https://creativecommons.org/licenses/by/4.0/),
as stated on the [AMI licence page](https://groups.inf.ed.ac.uk/ami/corpus/license.shtml) and in
`LICENCE.txt` inside the annotations archive. The AMI pages name no attribution text beyond
crediting the AMI project, so we credit it as:

> Contains material from the AMI Meeting Corpus by the AMI project, meeting IS1008a, licensed
> under CC BY 4.0 (https://creativecommons.org/licenses/by/4.0/). Modified as described in
> `licenses/provenance-data.md`.

Reference: J. Carletta (2006), "Announcing the AMI Meeting Corpus", The ELRA Newsletter 11(1),
pp. 3-5.

## Source files

Downloaded from the official AMI site on 2026-12-04:

<!-- check-clean:allow-start sha256 checksums of the downloaded test recordings -->

| File                          | URL                                                                                              | Bytes      | SHA-256                                                            |
| ----------------------------- | ------------------------------------------------------------------------------------------------ | ---------- | ------------------------------------------------------------------ |
| `IS1008a.Mix-Headset.wav`     | https://groups.inf.ed.ac.uk/ami/AMICorpusMirror/amicorpus/IS1008a/audio/IS1008a.Mix-Headset.wav | 30,204,093 | `75ae8796ca2177fa0c77055de2fe2f95325b412dc7152a9b32c76c9884a3d382` |
| `IS1008a.Headset-0.wav`       | https://groups.inf.ed.ac.uk/ami/AMICorpusMirror/amicorpus/IS1008a/audio/IS1008a.Headset-0.wav   | 30,202,641 | `0c7a76c6cf1ef4073810e2792710ba65c516a301202ac348186b107d532a6572` |
| `IS1008a.Headset-2.wav`       | https://groups.inf.ed.ac.uk/ami/AMICorpusMirror/amicorpus/IS1008a/audio/IS1008a.Headset-2.wav   | 30,202,641 | `9e5a87d306ccd52966bf343b4a9649efe4b05badc0a8a0925feecff559b8c54d` |
| `ami_public_manual_1.6.2.zip` | https://groups.inf.ed.ac.uk/ami/AMICorpusAnnotations/ami_public_manual_1.6.2.zip                | 22,887,865 | `b56e5babb2496b8795deeeda7e71178d7fbc9963f94276cf2a3f4b56ebbc9f9d` |

<!-- check-clean:allow-end -->

Only `words/IS1008a.{A,B,C,D}.words.xml` and `corpusResources/meetings.xml` from the annotations
were used. AMI speaker letters: A on `Headset-0`, B on `Headset-1`, C on `Headset-2`, D on
`Headset-3`. All audio is 16 kHz, 16-bit mono.

## Fixtures

Times are seconds into IS1008a.

| Fixture                               | Window          | Speakers                   | Contents                                                                                                                                                       |
| ------------------------------------- | --------------- | -------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `english_1`                           | 371.80 – 533.40 | C, A                       | Mix-Headset clip in every format, six resampled parts, `transcription.json`, `diarization.json`, synthesized `deepgram.json` and `soniox.json`                 |
| `english_2`                           | 745.00 – 775.00 | B, A                       | Mix-Headset clip, `transcription.json`, `diarization.json`                                                                                                     |
| `english_3`                           | 70.00 – 134.70  | A, B, D, C                 | Mix-Headset clip, `words.json`, synthesized `raw.json`                                                                                                         |
| `english_4`                           | 664.60 – 715.85 | A (159 words), D (2 words) | `words.json`, synthesized `raw.json` (no audio)                                                                                                                |
| `english_5`                           | 0 – 931         | all four                   | `words.json`, synthesized `raw.json` for the whole meeting (no audio)                                                                                          |
| `english_6`                           | 745.00 – 775.00 | B, A                       | `words.json`: first 100 words of the `english_2` window with timings and confidence left `null` (no audio)                       |
| `english_7`                           | 312.20 – 345.90 | C                          | `words.json`, synthesized `raw.json` with `utterances` (no audio)                                                                                              |
| `english_8`                           | 580.00 – 680.00 | A, D                       | `words.json` (no audio)                                                                                                                                        |
| `english_9`                           | 740.00 – 820.00 | B, A                       | `words.json` (no audio)                                                                                                                                        |
| `english_10`                          | 436.60 – 548.90 | A, C                       | `audio_mic.mp3` = Headset-0 (A), `audio_spk.mp3` = Headset-2 (C), `audio.mp3` = the two as stereo (left mic, right speaker), synthesized `pyannote.json`        |
| `crates/aec/data/inputs` (doubletalk) | see below       | A, C                       | `doubletalk_lpb_sample.wav` (far end) and `doubletalk_mic_sample.wav` (near end plus synthetic echo)                                                           |

## What was changed

**Trimmed.** Each clip is cut from the source WAV at the window above with ffmpeg; sample rate and
bit depth are unchanged. Windows start and end in pauses where the annotations allow it.

**Converted.** `english_1/audio.wav` was re-encoded with ffmpeg 8.1 (metadata stripped,
`-fflags +bitexact`): MP3 32 kb/s; AAC 32 kb/s in `.mp4`, `.m4a` and raw ADTS `.aac`; FLAC;
Opus 24 kb/s in Ogg (`.opus`) and WebM (`.webm`), which decode at 48 kHz; big-endian PCM `.aiff`;
little-endian PCM `.caf`; Vorbis quality 1 in `.ogg`. The `.ogg` has two identical channels
because ffmpeg's built-in Vorbis encoder only writes stereo. `english_10` MP3s are 24 kb/s mono
and 48 kb/s stereo.

**Resampled.** `english_1/audio_part{1..6}_{8000,16000,22050,32000,44100,48000}hz.wav` were made by
`scripts/resamples.sh english_1/audio.wav`: six equal 26.93 s slices, each resampled to its rate.

**Mixed with a synthetic echo.** For the AEC pair, the far end (`doubletalk_lpb_sample.wav`) is
Headset-2 at 403.00 – 413.67, where C talks alone. The near end is Headset-0 at 460.00 – 470.67,
where A talks. The microphone track (`doubletalk_mic_sample.wav`) is that near end plus an echo
computed from the far end: a 250 Hz high-pass and mild `tanh` distortion standing in for a small
loudspeaker, a 40 ms delay with decaying early reflections, scaled to about 2 dB below the near
talker, plus white noise at -65 dBFS. The two talkers were not on a call; the echo is synthetic,
and the 40 ms lag is what `crates/audio-sync/tests/e2e.rs` expects to measure. AEC outputs and
snapshots in `crates/aec/data` are regenerated from these inputs by the crate's own tests
(`UPDATE_SNAPSHOTS=1`).

**JSON built from the annotations.** Text, word times and speaker labels come from AMI's manual
word annotations. Words lying wholly inside a window are kept, with times relative to the window
start; punctuation tokens are attached to the preceding word. Speakers are numbered in order of
first appearance in the window (`speaker0`/`SPEAKER_00`/index 0 is whoever talks first; Soniox
numbering starts at 1). The annotations carry no confidence, so every confidence is `1.0`.

- `transcription.json`: one entry per word, in milliseconds.
- `diarization.json`: one speaker's words less than 0.5 s apart are joined into turns, then cut into
  500 ms slices. Overlapping speech appears under both speakers.
- `words.json`: one entry per word in the shape the replaced fixtures used.

**Synthesized provider responses.** `english_1/deepgram.json`, `english_1/soniox.json`,
`english_{3,4,5,7}/raw.json` and `english_10/pyannote.json` are **not real output from Deepgram,
Soniox or pyannote.** They were generated from the AMI annotations in those services' response
shapes, so code that parses those shapes has data to read. They parse as
`speech_interface::stream::StreamResponse` and `speech_interface::batch::Response`. Their
model names read `synthesized-from-ami-annotations`; request ids and UUIDs are deterministic
placeholders; `created` is fixed; `raw.json`'s `sha256` is the SHA-256 of the window's PCM samples
in `IS1008a.Mix-Headset.wav`, not of an uploaded file. The live files cover the first 30 s of
`english_1`: Deepgram-style interim results every second and Soniox-style interim results per
word, each followed by a final, with `speech_final` at pauses of 0.8 s or more or a change of
speaker.

## Other test audio

`crates/audio-norm/tests/data/opus-120ms-packets.ogg` and `opus-5.1.webm` contain no speech: they
are 440 Hz tones encoded with ffmpeg's libopus (the 5.1 file carries the tone on one channel).
