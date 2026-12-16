#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = digikam_cli::metadata::video::extract_video_metadata_bytes(data);
});
