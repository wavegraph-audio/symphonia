# Symphonia AAC Codec

[<img alt="Docs.rs" src="https://img.shields.io/badge/docs.rs-symphonia_codec_aac-brightgreen?style=for-the-badge" height="22"/>](https://docs.rs/wavegraph-symphonia-codec-aac)

Advanced Audio Coding (AAC) decoder for Project Symphonia.

> [!NOTE]
> This crate is part of Symphonia. Please use the [`wavegraph-symphonia`](https://crates.io/crates/wavegraph-symphonia) crate instead of this one directly.

## Support

This decoder implements the low-complexity (LC) profile as defined in ISO/IEC 14496-3.

## Attribution

Symphonia's AAC decoder was ported and relicensed from the [NihAV](https://nihav.org/) project with permission from the original author, Kostya Shishkov. The first commit with the original decoder is `3aeeb22`.

## License

Symphonia is provided under the MPL v2.0 license. Please refer to the LICENSE file for more details.

## Contributing

Symphonia is a free and open-source project that welcomes contributions! To get started, please read our [Contribution Guidelines](https://github.com/pdeljanov/Symphonia/blob/main/CONTRIBUTING.md).

## Decoding without an allocator

Disable default features to use `AacFrameDecoder` for mono or stereo 1,024-sample AAC-LC.
`AacFrameDecoder::new()` can initialize static storage. Use `configure` with the track's
MPEG-4 AudioSpecificConfig, or `AdtsFrameReader::configure_decoder` for an ADTS file.
Keep the decoder across packets for overlap and noise history. Supply one 1,024-sample
`f32` output plane per channel and use the range returned by `AudioFrameDecoder::decode_into`.
`AdtsFrameReader` needs at most 8,184 caller-supplied bytes per compressed packet.
