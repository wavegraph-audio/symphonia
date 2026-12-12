// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::ops::Range;

use symphonia_core::audio::{AudioSpec, Channels};
use symphonia_core::codecs::audio::AudioCodecId;
use symphonia_core::codecs::audio::well_known::*;
use symphonia_core::errors::{Error, Result, SeekErrorKind, decode_error, unsupported_error};
use symphonia_core::io::{BufReader, ReadAt, ReadBytes};
use symphonia_core::packet::PacketRef;
use symphonia_core::units::{Duration, Timestamp};

#[derive(Clone, Copy)]
enum Form {
    #[cfg(feature = "wav")]
    Wave,
    #[cfg(feature = "aiff")]
    Aiff { compressed: bool },
}

impl Form {
    fn chunk_len(self, bytes: [u8; 4]) -> u64 {
        u64::from(match self {
            #[cfg(feature = "wav")]
            Self::Wave => u32::from_le_bytes(bytes),
            #[cfg(feature = "aiff")]
            Self::Aiff { .. } => u32::from_be_bytes(bytes),
        })
    }
}

struct Format {
    codec: AudioCodecId,
    spec: AudioSpec,
    frame_bytes: usize,
    frames: Option<u32>,
}

/// Reads the PCM audio track of a RIFF WAVE, AIFF, or AIFF-C file. Packet storage belongs to
/// the caller. Non-audio chunks are skipped using their offsets, including chunks before the
/// audio data. Timestamps, durations, and seek positions are in sample frames.
pub struct PcmFileReader<R> {
    source: R,
    format: Format,
    data_start: u64,
    frame_count: u64,
    position: u64,
}

impl<R: ReadAt> PcmFileReader<R> {
    /// Open a finite source at its file header. Recognized forms depend on the `wav` and
    /// `aiff` features. The audio payload stays in the source.
    pub fn try_new(mut source: R) -> Result<Self> {
        let mut file = [0u8; 12];
        source.read_exact_at(0, &mut file)?;
        let form = match (&file[..4], &file[8..]) {
            #[cfg(feature = "wav")]
            (b"RIFF", b"WAVE") => Form::Wave,
            #[cfg(feature = "aiff")]
            (b"FORM", b"AIFF") => Form::Aiff { compressed: false },
            #[cfg(feature = "aiff")]
            (b"FORM", b"AIFC") => Form::Aiff { compressed: true },
            _ => return unsupported_error("riff: unsupported PCM file form"),
        };
        let end = 8 + form.chunk_len([file[4], file[5], file[6], file[7]]);
        if end < 12 || end > source.len() {
            return decode_error("riff: invalid file length");
        }

        let mut format = None;
        let mut data = None;
        let mut offset = 12;
        while (format.is_none() || data.is_none()) && end - offset >= 8 {
            let mut chunk = [0u8; 8];
            source.read_exact_at(offset, &mut chunk)?;
            let len = form.chunk_len([chunk[4], chunk[5], chunk[6], chunk[7]]);
            let start = offset + 8;
            if len > end - start {
                return decode_error("riff: chunk exceeds enclosing form");
            }
            // The pad byte belongs to the form and is outside the chunk's length.
            let chunk_end = start + len;
            offset = (chunk_end + (len & 1)).min(end);

            match (form, &chunk[..4]) {
                #[cfg(feature = "wav")]
                (Form::Wave, b"fmt ") => {
                    let mut buf = [0; 40];
                    let prefix = &mut buf[..len.min(40) as usize];
                    source.read_exact_at(start, prefix)?;
                    format = Some(wave_format(prefix)?);
                }
                #[cfg(feature = "wav")]
                (Form::Wave, b"data") => data = Some(start..chunk_end),
                #[cfg(feature = "aiff")]
                (Form::Aiff { compressed }, b"COMM") => {
                    let mut buf = [0; 22];
                    let prefix = &mut buf[..len.min(22) as usize];
                    source.read_exact_at(start, prefix)?;
                    format = Some(aiff_format(prefix, compressed)?);
                }
                #[cfg(feature = "aiff")]
                (Form::Aiff { .. }, b"SSND") => {
                    if len < 8 {
                        return decode_error("aiff: short SSND chunk");
                    }
                    let mut sound = [0; 4];
                    source.read_exact_at(start, &mut sound)?;
                    let skip = u64::from(u32::from_be_bytes(sound));
                    if skip > len - 8 {
                        return decode_error("aiff: invalid SSND offset");
                    }
                    // The second word specifies storage device alignment. Samples start at
                    // the indicated offset and are contiguous regardless of that alignment.
                    data = Some(start + 8 + skip..chunk_end);
                }
                _ => (),
            }
        }
        let format = format.ok_or(Error::DecodeError("riff: missing PCM format"))?;
        let Range { start, end } = data.ok_or(Error::DecodeError("riff: missing audio data"))?;
        let bytes = end - start;
        let frame_bytes = format.frame_bytes as u64;
        let frame_count = if let Some(frames) = format.frames {
            // SSND may contain trailing block alignment bytes beyond COMM's sample count.
            if u64::from(frames) > bytes / frame_bytes {
                return decode_error("aiff: fewer samples than declared");
            }
            u64::from(frames)
        }
        else {
            if bytes % frame_bytes != 0 {
                return decode_error("wav: incomplete sample frame");
            }
            bytes / frame_bytes
        };
        Ok(Self { source, format, data_start: start, frame_count, position: 0 })
    }

    /// Audio codec for the interleaved samples.
    pub fn codec(&self) -> AudioCodecId {
        self.format.codec
    }

    /// Sample rate and channels in the audio data.
    pub fn spec(&self) -> &AudioSpec {
        &self.format.spec
    }

    /// Total number of sample frames.
    pub fn duration_frames(&self) -> u64 {
        self.frame_count
    }

    /// Number of bytes needed to store one complete interleaved sample frame.
    pub fn frame_bytes(&self) -> usize {
        self.format.frame_bytes
    }

    /// Set the position of the next packet. Seeking to the end is permitted.
    pub fn seek(&mut self, frame: u64) -> Result<()> {
        if frame > self.frame_count {
            return Err(Error::SeekError(SeekErrorKind::OutOfRange));
        }
        self.position = frame;
        Ok(())
    }

    /// Read as many whole frames as fit in `buf`. A buffer too short for one frame or
    /// an I/O error leaves the position unchanged. Returns `None` at the end of the track.
    pub fn next_packet<'a>(&mut self, buf: &'a mut [u8]) -> Result<Option<PacketRef<'a>>> {
        let remaining = self.frame_count - self.position;
        if remaining == 0 {
            return Ok(None);
        }
        let frame_bytes = self.format.frame_bytes;
        let frames = remaining.min((buf.len() / frame_bytes) as u64);
        if frames == 0 {
            return Err(Error::LimitError("riff: packet buffer smaller than one PCM frame"));
        }
        let packet = &mut buf[..frames as usize * frame_bytes];
        self.source.read_exact_at(self.data_start + self.position * frame_bytes as u64, packet)?;
        let pts = Timestamp::new(self.position as i64);
        self.position += frames;
        Ok(Some(PacketRef::new(0, pts, Duration::new(frames), packet)))
    }
}

#[cfg(feature = "wav")]
fn wave_format(prefix: &[u8]) -> Result<Format> {
    use symphonia_core::audio::Position;

    let mut r = BufReader::new(prefix);
    let mut tag = r.read_u16()?;
    let count = r.read_u16()?;
    let rate = r.read_u32()?;
    let _average_byte_rate = r.read_u32()?;
    let frame_bytes = r.read_u16()?;
    let bits = r.read_u16()?;
    if count == 0 || rate == 0 {
        return decode_error("wav: invalid PCM format");
    }

    let channels = if tag == 0xfffe {
        if r.read_u16()? != 22 {
            return decode_error("wav: invalid extensible format length");
        }
        let valid = r.read_u16()?;
        let mask = r.read_u32()?;
        let mut guid = [0u8; 16];
        r.read_buf_exact(&mut guid)?;
        if guid[2..] != [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71] {
            return unsupported_error("wav: unsupported extensible PCM subtype");
        }
        tag = u16::from_le_bytes([guid[0], guid[1]]);
        if valid > bits || (tag == 3 && valid != bits) {
            return decode_error("wav: invalid number of significant bits");
        }
        if mask == 0 {
            map_wave_channel_count(count)?
        }
        else {
            let positions = Position::from_wave_channel_mask(mask)
                .filter(|p| p.bits().count_ones() == u32::from(count))
                .ok_or(Error::DecodeError("wav: invalid channel mask"))?;
            Channels::Positioned(positions)
        }
    }
    else {
        map_wave_channel_count(count)?
    };
    let codec = match (tag, bits) {
        (1, 8) => CODEC_ID_PCM_U8,
        (1, 16) => CODEC_ID_PCM_S16LE,
        (1, 24) => CODEC_ID_PCM_S24LE,
        (1, 32) => CODEC_ID_PCM_S32LE,
        (3, 32) => CODEC_ID_PCM_F32LE,
        (3, 64) => CODEC_ID_PCM_F64LE,
        (6, 8) => CODEC_ID_PCM_ALAW,
        (7, 8) => CODEC_ID_PCM_MULAW,
        _ => return unsupported_error("wav: unsupported PCM encoding"),
    };
    if u32::from(count) * u32::from(bits / 8) != u32::from(frame_bytes) {
        return decode_error("wav: PCM block alignment does not match sample width and channels");
    }
    Ok(Format {
        codec,
        spec: AudioSpec::new(rate, channels),
        frame_bytes: usize::from(frame_bytes),
        frames: None,
    })
}

#[cfg(feature = "aiff")]
fn aiff_format(prefix: &[u8], compressed: bool) -> Result<Format> {
    let mut r = BufReader::new(prefix);
    let count = r.read_be_u16()?;
    let frames = r.read_be_u32()?;
    let bits = r.read_be_u16()?;
    let rate = read_sample_rate(&mut r)?.get();
    let channels = map_aiff_channel_count(count)?;
    let mut compression = if compressed { r.read_quad_bytes()? } else { *b"NONE" };
    compression.make_ascii_lowercase();
    let (codec, sample_bytes) = match (&compression, bits) {
        (b"none" | b"twos" | b"sowt", 1..=8) => (CODEC_ID_PCM_S8, 1),
        (b"none" | b"twos", 9..=16) => (CODEC_ID_PCM_S16BE, 2),
        (b"none" | b"twos", 17..=24) | (b"in24", 24) => (CODEC_ID_PCM_S24BE, 3),
        (b"none" | b"twos", 25..=32) | (b"in32", 32) => (CODEC_ID_PCM_S32BE, 4),
        (b"sowt", 9..=16) => (CODEC_ID_PCM_S16LE, 2),
        (b"sowt", 17..=24) => (CODEC_ID_PCM_S24LE, 3),
        (b"sowt", 25..=32) | (b"23ni", 32) => (CODEC_ID_PCM_S32LE, 4),
        (b"fl32", 32) => (CODEC_ID_PCM_F32BE, 4),
        (b"fl64", 64) => (CODEC_ID_PCM_F64BE, 8),
        (b"raw ", 8) => (CODEC_ID_PCM_U8, 1),
        (b"ulaw", _) => (CODEC_ID_PCM_MULAW, 1),
        (b"alaw", _) => (CODEC_ID_PCM_ALAW, 1),
        _ => return unsupported_error("aiff: unsupported PCM encoding"),
    };
    Ok(Format {
        codec,
        spec: AudioSpec::new(rate, channels),
        frame_bytes: usize::from(count) * sample_bytes,
        frames: Some(frames),
    })
}

#[cfg(feature = "wav")]
pub(super) fn map_wave_channel_count(count: u16) -> Result<Channels> {
    use symphonia_core::audio::Position;
    (1..)
        .contains(&count)
        .then(|| Position::from_count(u32::from(count)))
        .flatten()
        .map(Channels::Positioned)
        .ok_or(Error::DecodeError("riff: invalid channel count"))
}

#[cfg(feature = "aiff")]
pub(super) fn map_aiff_channel_count(count: u16) -> Result<Channels> {
    use symphonia_core::audio::layouts;
    let channels = match count {
        0 => return decode_error("aiff: invalid channel count"),
        1 => layouts::CHANNEL_LAYOUT_MONO,
        2 => layouts::CHANNEL_LAYOUT_STEREO,
        3 => layouts::CHANNEL_LAYOUT_3P0,
        // Channel layouts consisting of more than 3 channels are poorly defined, or have
        // conflicting definitions. Treat these cases as discrete channels.
        _ => Channels::Discrete(count),
    };
    Ok(channels)
}

#[cfg(feature = "aiff")]
pub(super) fn read_sample_rate<B: ReadBytes>(reader: &mut B) -> Result<core::num::NonZero<u32>> {
    use core::num::NonZero;
    use extended::Extended;
    let mut buf: [u8; 10] = [0; 10];
    reader.read_buf_exact(&mut buf)?;

    let sample_rate_f64 = Extended::from_be_bytes(buf).to_f64();

    // Do not allow infinite or NaN sample rates.
    if sample_rate_f64.is_infinite() || sample_rate_f64.is_nan() {
        return decode_error("aiff: sample rate is not a real number");
    }

    // Do not allow a 0 Hz sample rates.
    let sample_rate = match NonZero::new(sample_rate_f64 as u32) {
        Some(sample_rate) => sample_rate,
        _ => return decode_error("aiff: sample rate cannot be 0"),
    };

    Ok(sample_rate)
}

impl<R: ReadAt> symphonia_core::packet::PacketReader for PcmFileReader<R> {
    fn next_packet<'a>(&mut self, buf: &'a mut [u8]) -> Result<Option<PacketRef<'a>>> {
        self.next_packet(buf)
    }
}
