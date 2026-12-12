// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use symphonia_common::mpeg::audio::*;
use symphonia_core::audio::Channels;
use symphonia_core::codecs::audio::AudioDecoderOptions;
use symphonia_core::errors::{Error, Result, decode_error, unsupported_error};
use symphonia_core::io::*;
use symphonia_core::packet::{PacketReader, PacketRef};
use symphonia_core::units::{Duration, Timestamp};

use crate::AacFrameDecoder;

#[derive(Debug)]
#[allow(dead_code)]
pub(super) struct AdtsHeader {
    /// Audio profile.
    profile: AudioObjectType,
    /// Audio channel configuration.
    pub(super) channels: Option<Channels>,
    /// The sample rate in Hertz.
    pub(super) sample_rate: u32,
    /// The length of the ADTS frame in bytes including the sync word, header, and payload. Maximum
    /// value is 8kB.
    pub(super) frame_len: u16,
    /// An optional CRC.
    crc: Option<u16>,
}

impl AdtsHeader {
    /// The size of the an ADTS header CRC.
    pub const CRC_SIZE: u16 = 2;
    /// The size of a ADTS header including the sync word and no a CRC.
    pub const SIZE_NO_CRC: u16 = 7;
    /// The size of a ADTS header including the sync word and CRC.
    pub const SIZE_WITH_CRC: u16 = Self::SIZE_NO_CRC + Self::CRC_SIZE;

    /// Read the body of a header at the current position of the reader.
    fn read_body<B: ReadBytes>(reader: &mut B, has_crc: bool) -> Result<Self> {
        // The length of the header.
        let len = if has_crc { Self::SIZE_WITH_CRC } else { Self::SIZE_NO_CRC };

        // Read the body of the header (no sync word).
        let mut buf = [0; 7];
        reader.read_buf_exact(&mut buf[..usize::from(len - 2)])?;

        let mut bs = BitReaderLtr::new(&buf);

        // Profile (audio object type).
        let profile = match get_mpeg4_audio_object_type_by_index(bs.read_bits_leq32(2)? + 1) {
            Some(p) => p,
            None => return decode_error("adts: invalid audio object type"),
        };

        // Sample rate from sample rate index.
        let sample_rate = match get_mpeg4_audio_sample_rate_by_index(bs.read_bits_leq32(4)?) {
            Mpeg4AudioSampleRate::SampleRate(rate) => rate,
            Mpeg4AudioSampleRate::Escape => return decode_error("adts: forbidden sample rate"),
            Mpeg4AudioSampleRate::Invalid => return decode_error("adts: invalid sample rate"),
        };

        // Private bit.
        bs.ignore_bit()?;

        // Channel configuration.
        let channels = match get_mpeg4_audio_channels_by_config_index(bs.read_bits_leq32(3)?) {
            Mpeg4AudioChannels::Channels(channels) => Some(channels),
            Mpeg4AudioChannels::Escape => None,
            Mpeg4AudioChannels::Invalid => {
                return decode_error("adts: invalid channel configuration");
            }
        };

        // Originality, Home, Copyrighted ID bit, Copyright ID start bits. Only used for encoding.
        bs.ignore_bits(4)?;

        // The frame length = sync word + header + payload.
        let frame_len = bs.read_bits_leq32(13)? as u16;

        // The frame length must be large enough for the header.
        if frame_len < len {
            return decode_error("adts: invalid adts frame length");
        }

        // Buffer fullness.
        let _fullness = bs.read_bits_leq32(11)?;

        // Number of raw data blocks (AAC packets).
        let raw_data_blocks = bs.read_bits_leq32(2)? + 1;

        if raw_data_blocks > 1 {
            // TODO: Support multiple AAC packets per ADTS packet.
            return unsupported_error("adts: only 1 aac frame per adts packet is supported");
        }

        // The CRC, if the CRC is provided.
        let crc = if has_crc { Some(bs.read_bits_leq32(16)? as u16) } else { None };

        Ok(AdtsHeader { profile, channels, sample_rate, frame_len, crc })
    }

    /// Returns true if the provided word is a valid sync word.
    #[inline(always)]
    fn is_sync_word(sync: u16) -> bool {
        (sync & 0xfff6) == 0xfff0
    }

    /// Resync the reader to the next sync word.
    #[cfg(feature = "alloc")]
    fn sync<B: ReadBytes>(reader: &mut B) -> Result<u16> {
        let mut sync = 0;

        while !Self::is_sync_word(sync) {
            sync = (sync << 8) | u16::from(reader.read_u8()?);
        }

        Ok(sync)
    }

    /// Read a header from the current position of the reader.
    pub(super) fn read_no_resync<B: ReadBytes>(reader: &mut B) -> Result<Self> {
        let sync = reader.read_be_u16()?;

        if !Self::is_sync_word(sync) {
            return decode_error("adts: invalid frame sync word");
        }

        // "Protection absent" set to 0 if CRC is present.
        Self::read_body(reader, sync & 1 == 0)
    }

    /// Resync the reader if required, and read a header.
    #[cfg(feature = "alloc")]
    pub(super) fn read<B: ReadBytes>(reader: &mut B) -> Result<Self> {
        let sync = AdtsHeader::sync(reader)?;

        // "Protection absent" set to 0 if CRC is present.
        Self::read_body(reader, sync & 1 == 0)
    }

    /// Get the length of the header including the sync word.
    #[inline]
    pub(super) fn header_len(&self) -> u16 {
        Self::SIZE_NO_CRC + if self.crc.is_some() { Self::CRC_SIZE } else { 0 }
    }

    /// Get the length of the payload.
    #[inline]
    pub(super) fn payload_len(&self) -> u16 {
        self.frame_len - self.header_len()
    }
}

/// Reads AAC-LC packets from ADTS into caller-owned storage.
pub struct AdtsFrameReader<R> {
    source: R,
    first: AdtsHeader,
    start: u64,
    offset: u64,
    next_ts: Timestamp,
}

impl<R: ReadAt> AdtsFrameReader<R> {
    /// Open an ADTS source at its first audio frame, skipping leading ID3v2 tags.
    pub fn new(mut source: R) -> Result<Self> {
        let start = skip_id3v2(&mut source)?;
        let first = Self::header_at(&mut source, start)?;
        if first.profile != AudioObjectType::Lc
            || !first.channels.as_ref().is_some_and(|c| (1..=2).contains(&c.count()))
        {
            return unsupported_error("adts: expected mono or stereo AAC-LC");
        }
        Ok(Self { source, first, start, offset: start, next_ts: Timestamp::ZERO })
    }

    /// Configure a decoder in place from the first ADTS header.
    pub fn configure_decoder(
        &self,
        decoder: &mut AacFrameDecoder,
        opts: &AudioDecoderOptions,
    ) -> Result<()> {
        decoder.configure_lc(self.first.sample_rate, self.first.channels.clone(), opts)
    }

    /// Rewind to the first audio packet. Reset the decoder before replaying it.
    pub fn rewind(&mut self) {
        self.offset = self.start;
        self.next_ts = Timestamp::ZERO;
    }

    fn header_at(source: &mut R, offset: u64) -> Result<AdtsHeader> {
        let mut bytes = [0_u8; 9];
        source.read_exact_at(offset, &mut bytes[..7])?;
        if bytes[1] & 1 == 0 {
            source.read_exact_at(offset.checked_add(7).ok_or_else(eof_error)?, &mut bytes[7..])?;
        }
        let header = AdtsHeader::read_no_resync(&mut BufReader::new(&bytes))?;
        if header.payload_len() == 0 {
            return decode_error("adts: empty packet");
        }
        if offset.checked_add(u64::from(header.frame_len)).is_none_or(|end| end > source.len()) {
            return Err(eof_error().into());
        }
        Ok(header)
    }

    /// Read the next raw AAC packet. A capacity error leaves the packet available to retry.
    /// The maximum packet size for a single ADTS frame is 8,184 bytes.
    pub fn next_packet<'a>(&mut self, scratch: &'a mut [u8]) -> Result<Option<PacketRef<'a>>> {
        if self.offset == self.source.len() {
            return Ok(None);
        }
        let header = Self::header_at(&mut self.source, self.offset)?;
        if header.profile != self.first.profile
            || header.channels != self.first.channels
            || header.sample_rate != self.first.sample_rate
        {
            return unsupported_error("adts: signal configuration changed");
        }
        let data = scratch
            .get_mut(..usize::from(header.payload_len()))
            .ok_or(Error::LimitError("adts: packet buffer too small"))?;
        self.source.read_exact_at(self.offset + u64::from(header.header_len()), data)?;
        let duration = Duration::new(1024);
        let packet = PacketRef::new(0, self.next_ts, duration, data);
        self.next_ts = self
            .next_ts
            .checked_add(duration)
            .ok_or(Error::LimitError("adts: timestamp overflow"))?;
        self.offset += u64::from(header.frame_len);
        Ok(Some(packet))
    }
}

impl<R: ReadAt> PacketReader for AdtsFrameReader<R> {
    fn next_packet<'a>(&mut self, buf: &'a mut [u8]) -> Result<Option<PacketRef<'a>>> {
        AdtsFrameReader::next_packet(self, buf)
    }
}
