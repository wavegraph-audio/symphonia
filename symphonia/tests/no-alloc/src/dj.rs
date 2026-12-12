// End-to-end tests for a firmware consumer of the facade, from container bytes to PCM.
use symphonia::core::codecs::audio::{AudioDecoderOptions, AudioFrameDecoder};
use symphonia::core::errors::Result;
use symphonia::core::packet::PacketReader;
use symphonia::default::codecs::{
    AacFrameDecoder, AlacFrameDecoder, FlacFrameDecoder, PcmFrameDecoder,
};
use symphonia::default::formats::{AdtsFrameReader, FlacPacketReader, M4aReader, PcmFileReader};

mod vorbis;

const OPTIONS: AudioDecoderOptions = AudioDecoderOptions::DEFAULT;

/// Caller-owned fixture storage, sized for the largest encoded packet and decoded frame in
/// the test files.
pub struct Workspace {
    packet: [u8; 14_499],
    pcm: [[i32; 4096]; 2],
    aac: AacFrameDecoder,
    vorbis: vorbis::Storage,
}

impl Workspace {
    pub const fn new() -> Self {
        Self {
            packet: [0; 14_499],
            pcm: [[0; 4096]; 2],
            aac: AacFrameDecoder::new(),
            vorbis: vorbis::Storage::new(),
        }
    }
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

pub fn run(buffers: &mut Workspace, float_pcm: &mut [[f32; 1152]; 2]) -> Result<()> {
    let packet = &mut buffers.packet[..];

    const WAV: &[u8] =
        include_bytes!("../../../../symphonia-format-riff/tests/fixtures/stereo.wav");
    const AIFF: &[u8] =
        include_bytes!("../../../../symphonia-format-riff/tests/fixtures/stereo.aiff");
    for file in [WAV, AIFF] {
        let mut reader = PcmFileReader::try_new(file)?;
        let mut decoder = PcmFrameDecoder::<i32>::try_new(reader.codec(), reader.spec().clone())?;
        assert_eq!(
            lossless(&mut reader, &mut decoder, &mut packet[..16], &mut buffers.pcm)?,
            (5, 0x76a7ad6d)
        );
    }

    const FLAC: &[u8] =
        include_bytes!("../../../../symphonia-bundle-flac/tests/data/mid-side.flac");
    let mut reader = FlacPacketReader::try_new(FLAC)?;
    let mut decoder = FlacFrameDecoder::try_new(reader.stream_info(), &OPTIONS.verify(true))?;
    assert_eq!(lossless(&mut reader, &mut decoder, packet, &mut buffers.pcm)?, (487, 0x0e20d53d));
    assert_eq!(decoder.finalize().verify_ok, Some(true));

    const ALAC: &[u8] = include_bytes!("../../../../symphonia-codec-alac/tests/data/stereo.m4a");
    let mut config = [0; 64];
    let mut reader = M4aReader::new(ALAC, &mut config)?;
    let mut decoder = AlacFrameDecoder::try_new(reader.config(), &OPTIONS)?;
    assert_eq!(lossless(&mut reader, &mut decoder, packet, &mut buffers.pcm)?, (4381, 0xa8e9942d));

    // FFmpeg's decoded samples and squared sample sums, with the MP4 edit applied.
    const AAC_MP4: &[u8] =
        include_bytes!("../../../../symphonia-format-isomp4/tests/data/stereo-aac.mp4");
    let mut reader = M4aReader::new(AAC_MP4, &mut config)?;
    buffers.aac.configure(reader.config(), &OPTIONS)?;
    let stats = lossy(&mut reader, &mut buffers.aac, packet, float_pcm)?;
    stats.check(8160, [389.21, 217.81], [-0.23301, 0.30086]);

    const ADTS: &[u8] = include_bytes!("../../../../symphonia-codec-aac/tests/data/stereo.aac");
    let mut reader = AdtsFrameReader::new(ADTS)?;
    reader.configure_decoder(&mut buffers.aac, &OPTIONS)?;
    let stats = lossy(&mut reader, &mut buffers.aac, packet, float_pcm)?;
    stats.check(6144, [35.22, 133.14], [-0.18133, 0.26983]);

    vorbis::run(&mut buffers.vorbis, packet, float_pcm)
}

fn read_frames<D: AudioFrameDecoder, const N: usize>(
    reader: &mut impl PacketReader,
    decoder: &mut D,
    packet: &mut [u8],
    pcm: &mut [[D::Sample; N]; 2],
    mut visit: impl FnMut([D::Sample; 2]),
) -> Result<usize> {
    let mut frames = 0;
    while let Some(encoded) = reader.next_packet(packet)? {
        let valid = decoder.decode_into(&encoded, pcm)?;
        frames += valid.len();
        for i in valid {
            visit([pcm[0][i], pcm[1][i]]);
        }
    }
    Ok(frames)
}

fn lossless(
    reader: &mut impl PacketReader,
    decoder: &mut impl AudioFrameDecoder<Sample = i32>,
    packet: &mut [u8],
    pcm: &mut [[i32; 4096]; 2],
) -> Result<(usize, u32)> {
    // FNV-1a over interleaved signed, left-aligned PCM32 words from the reference decoder.
    let mut hash = 0x811c9dc5_u32;
    let frames = read_frames(reader, decoder, packet, pcm, |frame| {
        for sample in frame {
            hash = (hash ^ sample as u32).wrapping_mul(16_777_619);
        }
    })?;
    Ok((frames, core::hint::black_box(hash)))
}

#[derive(Default)]
struct PcmStats {
    frames: usize,
    energy: [f32; 2],
    sample: [f32; 2],
}

impl PcmStats {
    fn add(&mut self, frame: [f32; 2]) {
        if self.frames == 1607 {
            self.sample = frame;
        }
        for (sum, x) in self.energy.iter_mut().zip(frame) {
            *sum += x * x;
        }
        self.frames += 1;
    }

    fn check(self, frames: usize, energy: [f32; 2], sample: [f32; 2]) {
        let stats = core::hint::black_box(self);
        assert_eq!(stats.frames, frames);
        for ch in 0..2 {
            assert!((stats.energy[ch] - energy[ch]).abs() < energy[ch] * 0.01);
            assert!((stats.sample[ch] - sample[ch]).abs() < 0.003);
        }
    }
}

fn lossy(
    reader: &mut impl PacketReader,
    decoder: &mut impl AudioFrameDecoder<Sample = f32>,
    packet: &mut [u8],
    pcm: &mut [[f32; 1152]; 2],
) -> Result<PcmStats> {
    let mut stats = PcmStats::default();
    read_frames(reader, decoder, packet, pcm, |frame| stats.add(frame))?;
    Ok(stats)
}
