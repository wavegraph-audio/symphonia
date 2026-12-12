// See data/README.md for fixture and reference PCM provenance.
use symphonia_codec_vorbis::{
    Complex32, VorbisBook, VorbisBufferSizes, VorbisFrameDecoder, VorbisSetupStorage,
    VorbisWorkspace,
};
use symphonia_core::codecs::audio::{AudioDecoderOptions, AudioFrameDecoder};
use symphonia_core::errors::{Error, Result};
use symphonia_core::packet::PacketRef;
use symphonia_core::units::{Duration, Timestamp};
use symphonia_format_ogg::OggPacketReader;
const STEREO_REFERENCE: &[i16] = &[
    -50, 4949, 5658, -4624, -5907, 4080, 477, -3134, 5530, 1969, -5988, -641, 707, -821, 5251,
    2162, -6198, -3326, 1095, 4254, 5017, -4818, -6298, 4960, 1485, -4657, 4751, 3997, -6338,
    -2926, 1815, 1671, 4480, -307, -6473, -1114, 2184, 2483, 4222, -3659, -6512, 4406, 2503, -4860,
    3936, 4938, -6594, -4588, 2795, 3809, 3651, -2775, -6600, 1469, 3194, -63, 3280, -1418, -6631,
    2674, 3486, -3800, 2979, 4538, -6567, -4868, 3817, 4840, 2695, -4427, -6538, 3591, 4087, -2481,
    2329, 1200, -6505, 200, 4393, -1661, 1964, 2997, -6408, -3944, 4642, 4614, 1621, -4936, -6351,
    4898, 4874, -4342, 1267, 3450, -6222, -2263, 5193, 907, 907, 564, -6080, -1932, 5392, 3194,
    516, -4175, -5883, 4768, 5513, -4979, 203, 4781, -5740, -4184, 5736, 3191, -237, -1988, -5532,
    642, 5935, 762, -564, -2167, -5288, 3367, 5985, -4131, -845, 4874, -5020, -4940, 6144, 4649,
    -1320, -3841,
];
const MONO_REFERENCE: &[i16] = &[
    -78, -319, 2164, 5892, 1911, -5799, -54, -82, 5685, -4418, -3337, 3309, 5513, -235, -153, 995,
    -5543, 56, 3816, -4523, -20, -79, -5789, -2194, 2377, 3498, 2040, -2607, 81, -71, 1795, -3421,
    1975, 2325, -5937, -11, 186, 4536, 3600, -191, -5577, -285, 50, -38, 5186,
];

#[test]
fn stereo_ogg() -> Result<()> {
    verify(include_bytes!("data/stereo.ogg"), 2, 13_230, STEREO_REFERENCE)
}

#[test]
fn mono_short_blocks() -> Result<()> {
    verify(include_bytes!("data/mono.ogg"), 1, 8_820, MONO_REFERENCE)
}

fn verify(file: &[u8], channels: usize, frames: usize, reference: &[i16]) -> Result<()> {
    let mut reader = OggPacketReader::new(file);
    let mut id = [0; 30];
    reader.next_packet(&mut id)?.expect("identification");
    assert!(reader.skip_packet()?);
    assert!(matches!(reader.next_packet(&mut [0; 7]), Err(Error::LimitError(_))));
    let mut setup_packet = [0; 8192];
    let header = reader.next_packet(&mut setup_packet)?.expect("setup");
    let sizes = VorbisBufferSizes::parse(&id)?;
    let (nbooks, nodes) = VorbisBook::storage_requirements(header.data)?;
    let mut node_buffer = vec![[0; 2]; nodes];
    let mut books = vec![VorbisBook::EMPTY; nbooks];
    let mut storage = VorbisSetupStorage::<4>::new();
    let mut samples = vec![0.0; sizes.samples];
    let mut transform = vec![Complex32::new(0.0, 0.0); sizes.transform];
    let mut partitions = vec![0; sizes.partitions];
    for pass in 0..2 {
        let len = nodes - usize::from(pass == 0);
        let workspace = VorbisWorkspace {
            setup: &mut storage,
            books: &mut books,
            nodes: &mut node_buffer[..len],
            samples: &mut samples,
            transform: &mut transform,
            partitions: &mut partitions,
        };
        let decoder =
            VorbisFrameDecoder::try_new(&id, header.data, workspace, AudioDecoderOptions::DEFAULT);
        if pass == 0 {
            assert!(matches!(decoder, Err(Error::LimitError(_))));
            continue;
        }
        let mut decoder = decoder?;
        let mut pcm = [[0.0; 1024]; 2];
        let mut result = Vec::new();
        let mut cursor = reader.vorbis_pcm_cursor(|first| decoder.block_size(first))?;
        let mut buffer = [0; 1024];
        while let Some(packet) = reader.next_packet(&mut buffer)? {
            let audio = PacketRef::new(0, Timestamp::ZERO, Duration::ZERO, packet.data);
            let err = decoder.decode_into(&audio, &mut [[0.0; 1]; 2]);
            assert!(matches!(err, Err(Error::LimitError(_))));
            let valid = decoder.decode_into(&audio, &mut pcm)?;
            for i in cursor.trim(&packet, valid) {
                for p in &pcm[..channels] {
                    result.push(p[i]);
                }
            }
        }
        assert_eq!(result.len(), frames * channels);
        assert!(result.iter().all(|v| v.is_finite()));
        for (frame, expected) in
            result.chunks_exact(channels).step_by(197).zip(reference.chunks_exact(channels))
        {
            for (&actual, &golden) in frame.iter().zip(expected) {
                assert!(((actual * 32768.0) - f32::from(golden)).abs() < 1.5);
            }
        }
    }
    Ok(())
}
