#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = digikam_cli::fingerprint::compute_unique_hash_v3_bytes(data);
});
