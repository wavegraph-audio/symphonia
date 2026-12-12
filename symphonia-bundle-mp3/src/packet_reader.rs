// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use symphonia_core::audio::AudioSpec;
use symphonia_core::codecs::audio::AudioCodecId;
use symphonia_core::errors::{Error, Result, decode_error, limit_error};
use symphonia_core::io::{ReadAt, skip_id3v2};
use symphonia_core::packet::PacketRef;
use symphonia_core::units::{Duration, Timestamp};

use crate::common::FrameHeader;
use crate::header::{self, MPEG_HEADER_LEN};
use crate::tags::{try_read_info_tag, try_read_vbri_tag};

/// Reads MPEG audio packets from a file using caller-owned packet storage.
///
/// Skips leading ID3v2 and trailing ID3v1 tags, and reads Xing/LAME or VBRI information
/// from the first frame. Frame offsets advance only after a successful read.
/// Seeking within Layer III requires decoding earlier packets to restore the bit reservoir.
pub struct MpaPacketReader<R> {
    source: R,
    start: u64,
    end: u64,
    offset: u64,
    decoded: u64,
    delay: u64,
    duration: Option<u64>,
    codec: AudioCodecId,
    spec: AudioSpec,
}

impl<R: ReadAt> MpaPacketReader<R> {
    /// Open a file and inspect its first frame. The scratch size required is at most
    /// `MpaFrameInfo::MAX_FRAME_LEN` bytes. To keep the source on error, pass it by mutable reference.
    pub fn try_new(mut source: R, scratch: &mut [u8]) -> Result<Self> {
        let mut end = source.len();
        if end >= 128 {
            let mut id = [0; 3];
            source.read_exact_at(end - 128, &mut id)?;
            if &id == b"TAG" {
                end -= 128;
            }
        }

        let mut start = skip_id3v2(&mut source)?;
        let (header, packet) = read_frame(&mut source, start, end, scratch)?;
        let mut delay = 0;
        let mut padding = 0;
        let mpeg_frames = if let Some(tag) = try_read_info_tag(packet, &header) {
            start += packet.len() as u64;
            if let Some(lame) = tag.lame {
                delay = u64::from(lame.enc_delay);
                padding = u64::from(lame.enc_padding);
            }
            tag.num_frames
        }
        else if let Some(tag) = try_read_vbri_tag(packet, &header) {
            start += packet.len() as u64;
            Some(tag.num_mpeg_frames)
        }
        else {
            None
        };
        let duration = mpeg_frames.map(|n| {
            (u64::from(n) * u64::from(header.num_frames())).saturating_sub(delay + padding)
        });
        Ok(Self {
            source,
            start,
            end,
            offset: start,
            decoded: 0,
            delay,
            duration,
            codec: header.codec(),
            spec: header.spec(),
        })
    }

    /// Audio codec advertised by the first frame.
    pub fn codec(&self) -> AudioCodecId {
        self.codec
    }

    /// Sample rate and channel layout advertised by the first frame.
    pub fn spec(&self) -> &AudioSpec {
        &self.spec
    }

    /// Playable PCM frames per channel when supplied by Xing/LAME or VBRI.
    pub fn duration_frames(&self) -> Option<u64> {
        self.duration
    }

    /// Rewind to the first audio packet. Also reset the associated frame decoder before replay.
    pub fn rewind(&mut self) {
        self.offset = self.start;
        self.decoded = 0;
    }

    /// Read the next complete packet. A capacity error can be retried with a larger buffer.
    pub fn next_packet<'a>(&mut self, scratch: &'a mut [u8]) -> Result<Option<PacketRef<'a>>> {
        if self.offset == self.end {
            return Ok(None);
        }
        let (header, data) = read_frame(&mut self.source, self.offset, self.end, scratch)?;
        if header.codec() != self.codec || header.spec() != self.spec {
            return decode_error("mpa: stream configuration changed");
        }
        let frames = u64::from(header.num_frames());
        let pts = Timestamp::new(
            i64::try_from(self.decoded)
                .map_err(|_| Error::LimitError("mpa: timestamp overflow"))?
                - self.delay as i64,
        );
        let trim_start = self.delay.saturating_sub(self.decoded).min(frames);
        let mut valid = frames - trim_start;
        if let Some(duration) = self.duration {
            let played = self.decoded.saturating_sub(self.delay);
            valid = valid.min(duration.saturating_sub(played));
        }
        let mut packet = PacketRef::new(0, pts, Duration::new(valid), data);
        packet.trim_start = Duration::new(trim_start);
        packet.trim_end = Duration::new(frames - trim_start - valid);
        self.offset += data.len() as u64;
        self.decoded += frames;
        Ok(Some(packet))
    }
}

fn read_frame<'a>(
    source: &mut impl ReadAt,
    offset: u64,
    end: u64,
    scratch: &'a mut [u8],
) -> Result<(FrameHeader, &'a [u8])> {
    let remaining = end.saturating_sub(offset);
    if remaining < MPEG_HEADER_LEN as u64 {
        return decode_error("mpa: truncated frame header");
    }
    let mut bytes = [0; MPEG_HEADER_LEN];
    source.read_exact_at(offset, &mut bytes)?;
    let header = header::parse_synced_header(u32::from_be_bytes(bytes))?;
    let len = MPEG_HEADER_LEN + header.frame_size;
    if len as u64 > remaining {
        return decode_error("mpa: truncated frame");
    }
    let Some(packet) = scratch.get_mut(..len)
    else {
        return limit_error("mpa: packet buffer too small");
    };
    packet[..MPEG_HEADER_LEN].copy_from_slice(&bytes);
    source.read_exact_at(offset + MPEG_HEADER_LEN as u64, &mut packet[MPEG_HEADER_LEN..])?;
    Ok((header, packet))
}

impl<R: ReadAt> symphonia_core::packet::PacketReader for MpaPacketReader<R> {
    fn next_packet<'a>(&mut self, buf: &'a mut [u8]) -> Result<Option<PacketRef<'a>>> {
        self.next_packet(buf)
    }
}
