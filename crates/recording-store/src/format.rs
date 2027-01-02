use std::fs::File;
use std::path::Path;

#[cfg(feature = "mp3-mono")]
use takeaway_mp3::MonoStreamEncoder;
#[cfg(feature = "mp3")]
use takeaway_mp3::StereoStreamEncoder;

use crate::Error;

/// Encoding stays on the writer thread; encoded segments are handed to the
/// persistence thread, which owns every audio file.
pub(crate) enum Encoder {
    #[cfg(feature = "mp3")]
    Mp3(StereoStreamEncoder),
    #[cfg(feature = "mp3-mono")]
    Mp3Mono(MonoStreamEncoder),
    #[cfg(target_vendor = "apple")]
    Aac(crate::aac::AacEncoder),
}

impl Encoder {
    pub(crate) fn new(format: Format) -> Result<Self, Error> {
        Ok(match format {
            #[cfg(feature = "mp3")]
            Format::Mp3 => Self::Mp3(StereoStreamEncoder::new(crate::SAMPLE_RATE)?),
            #[cfg(feature = "mp3-mono")]
            Format::Mp3Mono => Self::Mp3Mono(MonoStreamEncoder::new(crate::SAMPLE_RATE)?),
            #[cfg(target_vendor = "apple")]
            Format::Aac => Self::Aac(crate::aac::AacEncoder::new()?),
        })
    }

    pub(crate) fn encode(&mut self, mic: &[f32], speaker: &[f32]) -> Result<Vec<u8>, Error> {
        match self {
            #[cfg(feature = "mp3")]
            Self::Mp3(encoder) => {
                let mut bytes = Vec::new();
                encoder.encode_f32(mic, speaker, &mut bytes)?;
                Ok(bytes)
            }
            #[cfg(feature = "mp3-mono")]
            Self::Mp3Mono(encoder) => {
                let mut bytes = Vec::new();
                encoder.encode_f32(
                    &takeaway_audio_utils::mix_audio_f32(mic, speaker),
                    &mut bytes,
                )?;
                Ok(bytes)
            }
            #[cfg(target_vendor = "apple")]
            Self::Aac(encoder) => {
                encoder.encode(&takeaway_audio_utils::mix_audio_f32(mic, speaker))
            }
        }
    }

    pub(crate) fn finish(self) -> Result<Vec<u8>, Error> {
        match self {
            #[cfg(feature = "mp3")]
            Self::Mp3(mut encoder) => {
                let mut bytes = Vec::new();
                encoder.flush(&mut bytes)?;
                Ok(bytes)
            }
            #[cfg(feature = "mp3-mono")]
            Self::Mp3Mono(mut encoder) => {
                let mut bytes = Vec::new();
                encoder.flush(&mut bytes)?;
                Ok(bytes)
            }
            #[cfg(target_vendor = "apple")]
            Self::Aac(encoder) => encoder.finish(),
        }
    }
}

/// How the sound is saved. Files are cut off by a crash, so both formats play up to the cut.
#[derive(Clone, Copy)]
pub enum Format {
    /// Stereo, the microphone on the left.
    #[cfg(feature = "mp3")]
    Mp3,
    /// Both sources mixed into one channel, as MP3.
    #[cfg(feature = "mp3-mono")]
    Mp3Mono,
    /// Both sources mixed into one channel, from Apple's encoder.
    #[cfg(target_vendor = "apple")]
    Aac,
}

impl Format {
    pub(crate) fn extension(self) -> &'static str {
        match self {
            #[cfg(feature = "mp3")]
            Self::Mp3 => "mp3",
            #[cfg(feature = "mp3-mono")]
            Self::Mp3Mono => "mp3",
            #[cfg(target_vendor = "apple")]
            Self::Aac => "aac",
        }
    }
}

/// The extension of an unfinished piece, whose name doesn't say: an ADTS frame has layer bits 00,
/// an MP3 frame 01.
pub(crate) fn extension_of(path: &Path) -> std::io::Result<&'static str> {
    let mut start = [0; 2];
    std::io::Read::read_exact(&mut File::open(path)?, &mut start)?;
    Ok(if start[0] == 0xff && start[1] & 0xf6 == 0xf0 {
        "aac"
    } else {
        "mp3"
    })
}

/// The media type of a piece, told by its first bytes.
pub fn content_type(path: &Path) -> std::io::Result<&'static str> {
    Ok(match extension_of(path)? {
        "aac" => "audio/aac",
        _ => "audio/mpeg",
    })
}
