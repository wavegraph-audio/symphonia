// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use symphonia_core::codecs::audio::AudioCodecId;
use symphonia_core::codecs::audio::well_known::{CODEC_ID_AAC, CODEC_ID_ALAC};
use symphonia_core::errors::{Error, Result, decode_error, unsupported_error};
use symphonia_core::io::ReadAt;

use super::boxes::Span;

pub(super) struct Description {
    pub index: u32,
    pub codec: AudioCodecId,
    pub config: Span,
    pub data_ref: u16,
}

impl Description {
    pub fn find(src: &mut impl ReadAt, stsd: Span) -> Result<Option<Self>> {
        let data = stsd.version_zero(src)?;
        let count = data.u32(src, 0)?;
        let mut entries = data.skip(4)?;
        for i in 0..count {
            let (kind, entry) =
                entries.next_box(src)?.ok_or(Error::DecodeError("m4a: missing sample entry"))?;
            let codec = match &kind {
                b"mp4a" => CODEC_ID_AAC,
                b"alac" => CODEC_ID_ALAC,
                _ => continue,
            };
            let data_ref = u16::from_be_bytes(entry.bytes(src, 6)?);
            let version = u16::from_be_bytes(entry.bytes(src, 8)?);
            let children = entry.skip(match version {
                0 => 28,
                1 => 44,
                2 => 64,
                _ => return unsupported_error("m4a: unknown audio sample entry version"),
            })?;
            let name = if codec == CODEC_ID_AAC { b"esds" } else { b"alac" };
            let config_box = match children.find(src, name)? {
                Some(data) => Some(data),
                None => match children.find(src, b"wave")? {
                    Some(wave) => wave.find(src, name)?,
                    None => None,
                },
            };
            let Some(config_box) = config_box
            else {
                continue;
            };
            let body = config_box.version_zero(src)?;
            let config = if codec == CODEC_ID_AAC {
                let Some(asc) = audio_specific_config(src, body)?
                else {
                    continue;
                };
                asc
            }
            else {
                if !matches!(body.len(), 24 | 48) {
                    return decode_error("m4a: invalid ALAC cookie length");
                }
                body
            };
            return Ok(Some(Self { index: i + 1, codec, config, data_ref }));
        }
        Ok(None)
    }
}

// ISO/IEC 14496-1 descriptor lengths use one to four 7-bit groups, most significant first.
fn descriptor(src: &mut impl ReadAt, mut list: Span, wanted: u8) -> Result<Span> {
    while list.len() != 0 {
        let tag = list.bytes::<1>(src, 0)?[0];
        let mut size = 0;
        let mut ended = false;
        list = list.skip(1)?;
        for _ in 0..4 {
            let byte = list.bytes::<1>(src, 0)?[0];
            list = list.skip(1)?;
            size = (size << 7) | u64::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                ended = true;
                break;
            }
        }
        if !ended || size > list.len() {
            return decode_error("m4a: invalid descriptor size");
        }
        let data = Span { start: list.start, end: list.start + size };
        if tag == wanted {
            return Ok(data);
        }
        list.start = data.end;
    }
    decode_error("m4a: missing audio descriptor")
}

fn audio_specific_config(src: &mut impl ReadAt, data: Span) -> Result<Option<Span>> {
    let es = descriptor(src, data, 3)?;
    let flags = es.bytes::<1>(src, 2)?[0];
    let mut children = es.skip(if flags & 0x80 != 0 { 5 } else { 3 })?;
    if flags & 0x40 != 0 {
        let url_len = children.bytes::<1>(src, 0)?[0];
        children = children.skip(1 + u64::from(url_len))?;
    }
    if flags & 0x20 != 0 {
        children = children.skip(2)?;
    }
    let config = descriptor(src, children, 4)?;
    let [object_type, stream] = config.bytes(src, 0)?;
    // MPEG-4 Audio and MPEG-2 AAC-LC use the same AudioSpecificConfig.
    if !matches!(object_type, 0x40 | 0x67) || stream >> 2 != 5 {
        return Ok(None);
    }
    Ok(Some(descriptor(src, config.skip(13)?, 5)?))
}

pub(super) fn check_data_ref(src: &mut impl ReadAt, minf: Span, selected: u16) -> Result<()> {
    let dinf = minf.child(src, b"dinf")?;
    let dref = dinf.child(src, b"dref")?.version_zero(src)?;
    if selected == 0 || u32::from(selected) > dref.u32(src, 0)? {
        return decode_error("m4a: invalid data reference");
    }
    let mut entries = dref.skip(4)?;
    for _ in 1..selected {
        entries.next_box(src)?.ok_or(Error::DecodeError("m4a: missing data reference"))?;
    }
    if let Some((kind, value)) = entries.next_box(src)? {
        if matches!(&kind, b"url " | b"alis") && value.u32(src, 0)? & 1 != 0 {
            return Ok(());
        }
    }
    unsupported_error("m4a: external media data")
}
