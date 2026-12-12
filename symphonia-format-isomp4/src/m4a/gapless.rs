// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use symphonia_core::errors::Result;
use symphonia_core::io::ReadAt;

use super::boxes::Span;

// Older iTunes AAC files store encoder delay, padding, and the original sample count in an
// iTunSMPB freeform metadata entry. Read only those fields, even for files with large cover art.
pub(super) fn itunes_range(
    src: &mut impl ReadAt,
    moov: Span,
    media_frames: u64,
) -> Result<Option<(u64, u64)>> {
    let parent = moov.find(src, b"udta")?.unwrap_or(moov);
    let Some(meta) = parent.find(src, b"meta")?
    else {
        return Ok(None);
    };
    // QuickTime also permits the metadata container without ISO full-box fields.
    let children = if meta.u32(src, 0)? == 0 { meta.skip(4)? } else { meta };
    let Some(mut list) = children.find(src, b"ilst")?
    else {
        return Ok(None);
    };
    while let Some((kind, freeform)) = list.next_box(src)? {
        if &kind != b"----" {
            continue;
        }
        let Some(namespace) = freeform.find(src, b"mean")?
        else {
            continue;
        };
        let Some(name) = freeform.find(src, b"name")?
        else {
            continue;
        };
        if namespace.len() != 20
            || name.len() != 12
            || &namespace.bytes::<16>(src, 4)? != b"com.apple.iTunes"
            || &name.bytes::<8>(src, 4)? != b"iTunSMPB"
        {
            continue;
        }
        let Some(data) = freeform.find(src, b"data")?
        else {
            continue;
        };
        if data.len() < 8 {
            continue;
        }
        let data = data.skip(8)?;
        let mut text = [0; 64];
        let n = data.len().min(text.len() as u64) as usize;
        src.read_exact_at(data.start, &mut text[..n])?;
        let mut words = text[..n].split(u8::is_ascii_whitespace).filter(|s| !s.is_empty());
        let _reserved = words.next();
        let mut field = || {
            let word = core::str::from_utf8(words.next()?).ok()?;
            u64::from_str_radix(word, 16).ok()
        };
        if let (Some(delay), Some(padding), Some(frames)) = (field(), field(), field()) {
            if let Some(end) = delay.checked_add(frames) {
                // stts may have already shortened the final packet. Ignore stale tags whose
                // range is inconsistent with the sample table.
                if frames != 0 && end <= media_frames && media_frames - end <= padding {
                    return Ok(Some((delay, end)));
                }
            }
        }
    }
    Ok(None)
}
