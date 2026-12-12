// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod boxes;
mod config;
mod gapless;
mod sample_table;

use symphonia_common::apple::audio::alac::MagicCookie;
use symphonia_common::mpeg::audio::{AudioObjectType, AudioSpecificConfig};
use symphonia_core::codecs::audio::AudioCodecId;
use symphonia_core::codecs::audio::well_known::CODEC_ID_AAC;
use symphonia_core::errors::{Error, Result, decode_error, limit_error, unsupported_error};
use symphonia_core::io::{BitReaderLtr, ReadAt, ReadBitsLtr};
use symphonia_core::packet::PacketRef;
use symphonia_core::units::{Duration, Timestamp};

use self::boxes::Span;
use self::config::Description;
use self::sample_table::{Cursor, SizeCache, Tables};

struct Track {
    id: u32,
    timescale: u32,
    description: Description,
    tables: Tables,
    edit: Option<Span>,
}

impl Track {
    fn find(src: &mut impl ReadAt, moov: Span) -> Result<Self> {
        let mut children = moov;
        while let Some((kind, track_box)) = children.next_box(src)? {
            if &kind != b"trak" {
                continue;
            }
            let mdia = track_box.child(src, b"mdia")?;
            let handler = mdia.child(src, b"hdlr")?;
            if &handler.bytes::<4>(src, 8)? != b"soun" {
                continue;
            }
            let minf = mdia.child(src, b"minf")?;
            let stbl = minf.child(src, b"stbl")?;
            let stsd = stbl.child(src, b"stsd")?;
            let Some(description) = Description::find(src, stsd)?
            else {
                continue;
            };
            config::check_data_ref(src, minf, description.data_ref)?;
            if stbl.find(src, b"ctts")?.is_some() {
                return unsupported_error("m4a: audio composition offsets");
            }
            let tkhd = track_box.child(src, b"tkhd")?.after_dates(src)?;
            let mdhd = mdia.child(src, b"mdhd")?.after_dates(src)?;
            let edit = match track_box.find(src, b"edts")? {
                Some(edts) => edts.find(src, b"elst")?,
                None => None,
            };
            return Ok(Self {
                id: tkhd.u32(src, 0)?,
                timescale: mdhd.u32(src, 0)?,
                tables: Tables::new(src, stbl, description.index)?,
                description,
                edit,
            });
        }
        unsupported_error("m4a: no AAC or ALAC audio track")
    }
}

// Round to the nearest tick to avoid systematic loss at clock boundaries.
fn rescale(value: u64, from: u32, to: u32) -> Result<u64> {
    if from == 0 || to == 0 {
        return decode_error("m4a: zero timescale");
    }
    let from = u64::from(from);
    let to = u64::from(to);
    let fraction = ((value % from) * to + from / 2) / from;
    (value / from)
        .checked_mul(to)
        .and_then(|n| n.checked_add(fraction))
        .ok_or(Error::DecodeError("m4a: duration overflow"))
}

fn edit_range(src: &mut impl ReadAt, range: Span, scale: u32, track: &Track) -> Result<(u64, u64)> {
    let count = range.u32(src, 4)?;
    if count == 0 {
        return Ok((0, track.tables.duration));
    }
    if count != 1 {
        return unsupported_error("m4a: multiple edits");
    }
    let (duration, start, rate) = match range.u32(src, 0)? {
        0 => (
            u64::from(range.u32(src, 8)?),
            i64::from(i32::from_be_bytes(range.bytes(src, 12)?)),
            range.u32(src, 16)?,
        ),
        0x01000000 => {
            (range.u64(src, 8)?, i64::from_be_bytes(range.bytes(src, 16)?), range.u32(src, 24)?)
        }
        _ => return unsupported_error("m4a: unknown edit version"),
    };
    let start = u64::try_from(start).map_err(|_| Error::Unsupported("m4a: empty edit"))?;
    if rate != 1 << 16 {
        return unsupported_error("m4a: non-unit edit rate");
    }
    let remaining =
        track.tables.duration.checked_sub(start).ok_or(Error::DecodeError("m4a: edit past end"))?;
    // A zero segment duration extends to the end of the media.
    let frames = if duration == 0 {
        remaining
    }
    else {
        rescale(duration, scale, track.timescale)?.min(remaining)
    };
    Ok((start, start + frames))
}

/// Reads AAC-LC or Apple Lossless packets from a self-contained, unfragmented MP4 audio track.
///
/// The first supported audio sample description is selected. Sample tables stay in the source,
/// including when the movie index follows the media. Times and trims are in PCM frames. Media
/// timescales equal to the sample rate and a single normal-rate edit are supported.
/// Without a trimming edit, AAC can also use an iTunes gapless tag.
/// Fragmented or encrypted tracks, changing sample descriptions, and external media are unsupported.
pub struct M4aReader<'config, R> {
    source: R,
    config: &'config [u8],
    track: Track,
    sample_rate: u32,
    frame_length: u32,
    cursor: Cursor,
    sizes: SizeCache,
    mdat: Span,
    start: u64,
    end: u64,
    play_from: u64,
}

impl<'config, R: ReadAt> M4aReader<'config, R> {
    /// Locate the track and read its codec initialization bytes into the supplied buffer.
    /// A standard AAC-LC configuration is typically 2-5 bytes. ALAC cookies are 24 or 48 bytes.
    pub fn new(mut source: R, config_buf: &'config mut [u8]) -> Result<Self> {
        let file = Span { start: 0, end: source.len() };
        let moov = file.child(&mut source, b"moov")?;
        if moov.find(&mut source, b"mvex")?.is_some() {
            return unsupported_error("m4a: fragmented MP4");
        }
        let track = Track::find(&mut source, moov)?;
        let config_span = track.description.config;
        if config_span.len() > config_buf.len() as u64 {
            return limit_error("m4a: codec configuration buffer too short");
        }
        let config = &mut config_buf[..config_span.len() as usize];
        source.read_exact_at(config_span.start, config)?;
        let (sample_rate, frame_length) = if track.description.codec == CODEC_ID_AAC {
            let asc = AudioSpecificConfig::read(config)?;
            if asc.object_type != AudioObjectType::Lc || asc.sbr_present || asc.ps_present {
                return unsupported_error("m4a: expected AAC-LC");
            }
            (asc.sample_rate, asc.samples as u32)
        }
        else {
            let cookie = MagicCookie::read(config)?;
            (cookie.sample_rate, cookie.frame_length)
        };
        if track.timescale == 0 || track.timescale != sample_rate {
            return unsupported_error("m4a: media timescale differs from sample rate");
        }
        let (start, end) = match track.edit {
            Some(edit) => {
                let mvhd = moov.child(&mut source, b"mvhd")?.after_dates(&mut source)?;
                let scale = mvhd.u32(&mut source, 0)?;
                edit_range(&mut source, edit, scale, &track)?
            }
            None => (0, track.tables.duration),
        };
        let (start, end) = if start == 0
            && end == track.tables.duration
            && track.description.codec == CODEC_ID_AAC
        {
            match gapless::itunes_range(&mut source, moov, end) {
                Ok(Some(range)) => range,
                Ok(None) | Err(Error::DecodeError(_)) => (start, end),
                Err(err) => return Err(err),
            }
        }
        else {
            (start, end)
        };
        Ok(Self {
            source,
            config,
            track,
            sample_rate,
            frame_length,
            cursor: Cursor::default(),
            sizes: SizeCache::new(),
            mdat: Span::default(),
            start,
            end,
            play_from: start,
        })
    }

    /// Codec of the selected audio track.
    pub fn codec(&self) -> AudioCodecId {
        self.track.description.codec
    }

    /// AudioSpecificConfig (AAC) or magic cookie (ALAC) to pass to the decoder.
    pub fn config(&self) -> &'config [u8] {
        self.config
    }

    /// Sample rate and packet timebase denominator.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Number of PCM frames on the presentation timeline, including the effects of the edit.
    pub fn num_frames(&self) -> u64 {
        self.end - self.start
    }

    /// Size of the next encoded packet. Returns `None` at end of presentation.
    pub fn next_packet_len(&mut self) -> Result<Option<usize>> {
        if self.cursor.index == self.track.tables.count() || self.cursor.timestamp >= self.end {
            return Ok(None);
        }
        let size =
            self.track.tables.packet_size(&mut self.source, &mut self.sizes, self.cursor.index)?;
        Ok(Some(usize::try_from(size).map_err(|_| Error::LimitError("m4a: packet too large"))?))
    }

    fn check_mdat(&mut self, offset: u64, size: u64) -> Result<()> {
        let end =
            offset.checked_add(size).ok_or(Error::DecodeError("m4a: invalid packet offset"))?;
        if self.mdat.start <= offset && end <= self.mdat.end {
            return Ok(());
        }
        let mut file = Span { start: 0, end: self.source.len() };
        while let Some((kind, data)) = file.next_box(&mut self.source)? {
            if &kind == b"mdat" && data.start <= offset && end <= data.end {
                self.mdat = data;
                return Ok(());
            }
        }
        decode_error("m4a: packet lies outside media data")
    }

    /// Read one packet into caller storage. The cursor only advances on success.
    /// Pass every returned packet to the decoder, including fully trimmed preroll packets.
    pub fn next_packet<'buf>(&mut self, buffer: &'buf mut [u8]) -> Result<Option<PacketRef<'buf>>> {
        let Some(size) = self.next_packet_len()?
        else {
            return Ok(None);
        };
        let data =
            buffer.get_mut(..size).ok_or(Error::LimitError("m4a: packet buffer too short"))?;
        let mut cur = self.cursor;
        self.track.tables.prepare(&mut self.source, &mut cur)?;
        self.check_mdat(cur.offset, size as u64)?;
        self.source.read_exact_at(cur.offset, data)?;

        // An AAC access unit produces a full transform block even when stts shortens the last
        // packet. ALAC signals the length of partial (usually final) frames in its element header.
        let native = if self.codec() == CODEC_ID_AAC {
            self.frame_length
        }
        else {
            alac_packet_frames(data, self.frame_length)?
        };
        if cur.delta > native {
            return decode_error("m4a: packet duration exceeds decoded frame length");
        }
        let trim_start = self.play_from.saturating_sub(cur.timestamp).min(u64::from(cur.delta));
        let valid_end = self.end.saturating_sub(cur.timestamp).min(u64::from(cur.delta));
        let valid = valid_end.saturating_sub(trim_start);
        let pts = Timestamp::new(cur.timestamp as i64 - self.start as i64);
        let mut packet = PacketRef::new(self.track.id, pts, Duration::new(valid), data);
        packet.trim_start = Duration::new(trim_start);
        packet.trim_end = Duration::new(u64::from(native) - trim_start - valid);
        cur.consumed(size as u32);
        self.cursor = cur;
        Ok(Some(packet))
    }

    /// Position the next packet for playback starting at the given presented PCM frame.
    /// Reset the codec before decoding after a seek. AAC includes one preceding access unit for
    /// overlap history and trims all output before the requested frame.
    /// AAC perceptual noise substitution restarts at the decoder's reset seed. Its noise samples
    /// can differ from uninterrupted playback of the same frames.
    pub fn seek_to_frame(&mut self, frame: u64) -> Result<()> {
        if frame > self.num_frames() {
            return decode_error("m4a: seek past presentation");
        }
        let target = self.start + frame;
        let index = if target == self.end {
            self.track.tables.count()
        }
        else {
            let packet = self.track.tables.packet_at(&mut self.source, target)?;
            if self.codec() == CODEC_ID_AAC { packet.saturating_sub(1) } else { packet }
        };
        let cur = self.track.tables.seek(&mut self.source, &mut self.sizes, index)?;
        self.cursor = cur;
        self.play_from = target;
        Ok(())
    }

    /// Recover the underlying source.
    pub fn into_inner(self) -> R {
        self.source
    }
}

fn alac_packet_frames(data: &[u8], max: u32) -> Result<u32> {
    let mut bits = BitReaderLtr::new(data);
    if !matches!(bits.read_bits_leq32(3)?, 0 | 1 | 3) {
        return unsupported_error("m4a: expected ALAC audio element");
    }
    bits.ignore_bits(4 + 12)?;
    let partial = bits.read_bool()?;
    bits.ignore_bits(3)?;
    let frames = if partial { bits.read_bits_leq32(32)? } else { max };
    if frames == 0 || frames > max {
        return decode_error("m4a: invalid ALAC frame length");
    }
    Ok(frames)
}

impl<R: ReadAt> symphonia_core::packet::PacketReader for M4aReader<'_, R> {
    fn next_packet<'a>(&mut self, buf: &'a mut [u8]) -> Result<Option<PacketRef<'a>>> {
        self.next_packet(buf)
    }
}
