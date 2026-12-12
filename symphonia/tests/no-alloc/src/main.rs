#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::default::codecs::MpaFrameDecoder;

fn run() {
    static mut DECODER: MpaFrameDecoder = MpaFrameDecoder::mp3(AudioDecoderOptions::DEFAULT);
    static mut PCM: [[f32; 1152]; 2] = [[0.0; 1152]; 2];

    let decoder = &raw mut DECODER;
    let pcm = &raw mut PCM;
    // Both entry points call this once on a single thread, before enabling any interrupts.
    let (decoder, pcm) = unsafe { (&mut *decoder, &mut *pcm) };
    let result = symphonia_no_alloc_test::decode(decoder, pcm).expect("decode MP3");
    assert_eq!(core::hint::black_box(result), (9216, 0x4c89f551));
    #[cfg(feature = "dj")]
    {
        use symphonia_no_alloc_test::dj::{self, Workspace};
        static mut WORK: Workspace = Workspace::new();
        let work = &raw mut WORK;
        // The workspace has the same single owner as the PCM planes.
        dj::run(unsafe { &mut *work }, pcm).expect("decode DJ fixtures");
    }
}

#[cfg(not(target_os = "none"))]
fn main() {
    run();
}

#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    run();
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(target_os = "none")]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
