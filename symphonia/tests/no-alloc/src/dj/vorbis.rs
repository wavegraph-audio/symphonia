use super::{OPTIONS, PcmStats};
use symphonia::core::codecs::audio::AudioFrameDecoder;
use symphonia::core::errors::Result;
use symphonia::core::packet::PacketRef;
use symphonia::core::units::{Duration, Timestamp};
use symphonia::default::codecs::{
    Complex32, VorbisBook, VorbisFrameDecoder, VorbisSetupStorage, VorbisWorkspace,
};
use symphonia::default::formats::OggPacketReader;

pub(super) struct Storage {
    setup: VorbisSetupStorage<2>,
    nodes: [[u16; 2]; 3481],
    samples: [f32; 13440],
    transform: [Complex32; 1344],
    partitions: [u8; 2048],
}

impl Storage {
    pub(super) const fn new() -> Self {
        Self {
            setup: VorbisSetupStorage::new(),
            nodes: [[0; 2]; 3481],
            samples: [0.0; 13440],
            transform: [Complex32::new(0.0, 0.0); 1344],
            partitions: [0; 2048],
        }
    }
}

pub(super) fn run(
    storage: &mut Storage,
    bytes: &mut [u8],
    pcm: &mut [[f32; 1152]; 2],
) -> Result<()> {
    let mut books = [VorbisBook::EMPTY; 42];
    let work = VorbisWorkspace {
        setup: &mut storage.setup,
        books: &mut books,
        nodes: &mut storage.nodes,
        samples: &mut storage.samples,
        transform: &mut storage.transform,
        partitions: &mut storage.partitions,
    };
    const FILE: &[u8] =
        include_bytes!("../../../../../symphonia-codec-vorbis/tests/data/stereo.ogg");
    let mut reader = OggPacketReader::new(FILE);
    let mut id = [0; 30];
    reader.next_packet(&mut id)?.expect("Vorbis identification");
    assert!(reader.skip_packet()?);
    let (setup, audio) = bytes.split_at_mut(4140);
    let setup = reader.next_packet(setup)?.expect("Vorbis setup");
    let mut decoder = VorbisFrameDecoder::try_new(&id, setup.data, work, OPTIONS)?;
    let mut cursor = reader.vorbis_pcm_cursor(|first| decoder.block_size(first))?;
    let mut stats = PcmStats::default();
    while let Some(ogg) = reader.next_packet(audio)? {
        let packet = PacketRef::new(0, Timestamp::ZERO, Duration::ZERO, ogg.data);
        let decoded = decoder.decode_into(&packet, pcm)?;
        for i in cursor.trim(&ogg, decoded) {
            stats.add([pcm[0][i], pcm[1][i]]);
        }
    }
    // Reference from libvorbisfile, including the final Ogg granule.
    stats.check(13230, [268.32, 150.15], [0.07366, -0.07244]);
    Ok(())
}
