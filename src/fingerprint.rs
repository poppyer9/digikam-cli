use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use md5::{Digest, Md5};

use crate::error::CliError;

const FIRST_BLOCK_BYTES: u64 = 100 * 1024;
const SAMPLE_BLOCK_BYTES: u64 = 25 * 1024;

/// Computes digiKam's `uniqueHash` v3 (`DImg::createUniqueHashV3`) alongside file byte length.
pub fn compute_unique_hash_v3_with_size(path: &Path) -> Result<(String, u64), CliError> {
    let mut file = File::open(path)?;
    let file_size = file.metadata()?.len();

    let head_len = file_size.min(FIRST_BLOCK_BYTES);
    let tail_len = file_size - head_len;
    let sample_len = tail_len.min(SAMPLE_BLOCK_BYTES);
    let sample_stride = (tail_len - sample_len) / 5 + 1;

    let mut hasher = Md5::new();
    if head_len > 0 {
        let mut buf = vec![0u8; head_len as usize];
        for block_idx in 0..6u64 {
            let read_len = if block_idx == 0 { head_len } else { sample_len };
            let target_offset = if block_idx == 0 {
                0
            } else {
                sample_stride * block_idx + head_len
            };
            let offset = target_offset.min(file_size - read_len);

            file.seek(SeekFrom::Start(offset))?;
            let slice = &mut buf[..read_len as usize];
            let mut total_read = 0usize;
            while total_read < slice.len() {
                let n = file.read(&mut slice[total_read..])?;
                if n == 0 {
                    break;
                }
                total_read += n;
            }
            if total_read > 0 {
                hasher.update(&slice[..total_read]);
            }
            if offset + (total_read as u64) >= file_size {
                break;
            }
        }
    }

    let digest = format!("{:x}", hasher.finalize());
    Ok((digest, file_size))
}
