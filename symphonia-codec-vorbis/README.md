# Symphonia Vorbis Codec

[<img alt="Docs.rs" src="https://img.shields.io/badge/docs.rs-symphonia_codec_vorbis-brightgreen?style=for-the-badge" height="22"/>](https://docs.rs/wavegraph-symphonia-codec-vorbis)

Vorbis decoder for Project Symphonia.

> [!NOTE]
> This crate is part of Symphonia. Please use the [`wavegraph-symphonia`](https://crates.io/crates/wavegraph-symphonia) crate instead of this one directly.

## Decoding without an allocator

`VorbisFrameDecoder` supports mono and stereo Vorbis I. Keep the setup packet
alive while decoding. Use `VorbisBufferSizes::parse` on the identification
packet for the DSP buffer lengths, and `VorbisBook::storage_requirements` on
the setup packet for the descriptor and Huffman node counts. All lengths are
in elements. The compact codebooks support used symbol indices through
32,766. A stream that exceeds the provided storage returns a limit error.

Pass the buffers in a `VorbisWorkspace` to `VorbisFrameDecoder::try_new`.
The same workspace can be reused for a new track once the decoder is dropped.
`AudioFrameDecoder::decode_into` returns the valid sample range for every
output plane. Keep the decoder between packets to preserve the overlap.

## License

Symphonia is provided under the MPL v2.0 license. Please refer to the LICENSE file for more details.

## Contributing

Symphonia is a free and open-source project that welcomes contributions! To get started, please read our [Contribution Guidelines](https://github.com/pdeljanov/Symphonia/blob/main/CONTRIBUTING.md).
