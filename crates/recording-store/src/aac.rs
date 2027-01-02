//! AAC from Apple's own encoder, on Apple's phones and the Mac. Each packet goes out as an ADTS frame
//! with its own header, so a file cut off anywhere plays up to its last whole frame.

use std::ffi::c_void;
use std::ptr::null_mut;

use crate::{Error, SAMPLE_RATE};

static BIT_RATE: u32 = 48_000;
/// Samples in one AAC packet.
const PACKET: usize = 1024;
const HEADER: usize = 7;

const fn code(text: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*text)
}

/// What `feed` returns when there is no more sound yet, which the converter hands back. Zero
/// packets without an error would end the stream instead.
const NEEDS_MORE: i32 = i32::from_be_bytes(*b"more");

#[repr(C)]
#[derive(Default)]
struct StreamDescription {
    sample_rate: f64,
    format: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct Buffer {
    channels: u32,
    bytes: u32,
    data: *mut c_void,
}

#[repr(C)]
struct BufferList {
    count: u32,
    buffer: Buffer,
}

#[repr(C)]
#[derive(Default)]
struct PacketDescription {
    start: i64,
    variable_frames: u32,
    bytes: u32,
}

type Converter = *mut c_void;
type Feed = unsafe extern "C" fn(
    Converter,
    *mut u32,
    *mut BufferList,
    *mut *mut PacketDescription,
    *mut c_void,
) -> i32;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioConverterNew(
        source: *const StreamDescription,
        target: *const StreamDescription,
        converter: *mut Converter,
    ) -> i32;
    fn AudioConverterDispose(converter: Converter) -> i32;
    fn AudioConverterSetProperty(
        converter: Converter,
        property: u32,
        size: u32,
        data: *const c_void,
    ) -> i32;
    fn AudioConverterFillComplexBuffer(
        converter: Converter,
        feed: Feed,
        user: *mut c_void,
        packets: *mut u32,
        output: *mut BufferList,
        descriptions: *mut PacketDescription,
    ) -> i32;
}

pub struct AacEncoder(Converter);

// SAFETY: the converter is owned here alone and is not tied to the thread that made it.
unsafe impl Send for AacEncoder {}

struct Input<'a> {
    samples: &'a [f32],
    last: bool,
}

/// Gives the converter everything at hand, once.
unsafe extern "C" fn feed(
    _: Converter,
    packets: *mut u32,
    output: *mut BufferList,
    _: *mut *mut PacketDescription,
    user: *mut c_void,
) -> i32 {
    // SAFETY: `encode` passes its own `Input` as `user`, and the converter the other two.
    let (input, packets, buffer) = unsafe {
        (
            &mut *user.cast::<Input>(),
            &mut *packets,
            &mut (*output).buffer,
        )
    };
    // The converter reads these before `feed` runs again or the call that got them returns.
    let samples = std::mem::take(&mut input.samples);
    let taken = samples.len().min(*packets as usize);
    input.samples = &samples[taken..];
    buffer.channels = 1;
    buffer.bytes = (taken * size_of::<f32>()) as u32;
    buffer.data = samples.as_ptr().cast_mut().cast();
    *packets = taken as u32;
    if taken == 0 && !input.last {
        NEEDS_MORE
    } else {
        0
    }
}

fn check(status: i32) -> Result<(), Error> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!("the audio encoder failed ({status})").into())
    }
}

impl AacEncoder {
    pub fn new() -> Result<Self, Error> {
        let source = StreamDescription {
            sample_rate: f64::from(SAMPLE_RATE),
            format: code(b"lpcm"),
            flags: 1 | 8, // floats, packed
            bytes_per_packet: 4,
            frames_per_packet: 1,
            bytes_per_frame: 4,
            channels: 1,
            bits_per_channel: 32,
            reserved: 0,
        };
        let target = StreamDescription {
            sample_rate: f64::from(SAMPLE_RATE),
            format: code(b"aac "),
            frames_per_packet: PACKET as u32,
            channels: 1,
            ..StreamDescription::default()
        };
        let mut converter = null_mut();
        // SAFETY: both descriptions and `converter` live through the call.
        check(unsafe { AudioConverterNew(&source, &target, &mut converter) })?;
        let encoder = Self(converter);
        // SAFETY: the property takes one u32.
        check(unsafe {
            AudioConverterSetProperty(encoder.0, code(b"brat"), 4, (&raw const BIT_RATE).cast())
        })?;
        Ok(encoder)
    }

    pub fn encode(&mut self, samples: &[f32]) -> Result<Vec<u8>, Error> {
        self.run(samples, false)
    }

    pub fn finish(mut self) -> Result<Vec<u8>, Error> {
        self.run(&[], true)
    }

    fn run(&mut self, samples: &[f32], last: bool) -> Result<Vec<u8>, Error> {
        let mut input = Input { samples, last };
        let mut frames = Vec::new();
        // One channel's packet is never larger than this.
        let mut packet = [0_u8; 768];
        loop {
            let mut output = BufferList {
                count: 1,
                buffer: Buffer {
                    channels: 1,
                    bytes: packet.len() as u32,
                    data: packet.as_mut_ptr().cast(),
                },
            };
            let (mut packets, mut description) = (1, PacketDescription::default());
            // SAFETY: every pointer outlives the call, and `feed` gets the `Input` it expects.
            let status = unsafe {
                AudioConverterFillComplexBuffer(
                    self.0,
                    feed,
                    (&raw mut input).cast(),
                    &mut packets,
                    &mut output,
                    &mut description,
                )
            };
            if status != NEEDS_MORE {
                check(status)?;
            }
            if packets == 0 {
                return Ok(frames);
            }
            let bytes = &packet[description.start as usize..][..description.bytes as usize];
            frames.extend(header(bytes.len()));
            frames.extend(bytes);
        }
    }
}

impl Drop for AacEncoder {
    fn drop(&mut self) {
        // SAFETY: made by `AudioConverterNew` and disposed of only here.
        unsafe { AudioConverterDispose(self.0) };
    }
}

/// The ADTS header of one frame: MPEG-4 AAC-LC, 16 kHz, one channel, no checksum.
fn header(bytes: usize) -> [u8; HEADER] {
    const { assert!(SAMPLE_RATE == 16_000) };
    let length = bytes + HEADER;
    [
        0xff,
        0xf1,
        1 << 6 | 8 << 2,
        1 << 6 | (length >> 11) as u8,
        (length >> 3) as u8,
        (length << 5) as u8 | 0x1f,
        0xfc,
    ]
}
