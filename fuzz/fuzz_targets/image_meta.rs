#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = digikam_cli::metadata::image::extract_image_metadata_bytes(data);
});
