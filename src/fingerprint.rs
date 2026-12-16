use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use md5::{Digest, Md5};

use crate::error::CliError;

const FIRST_BLOCK_BYTES: u64 = 100 * 1024;
const SAMPLE_BLOCK_BYTES: u64 = 25 * 1024;

/// Computes digiKam's `uniqueHash` v3 (`DImg::createUniqueHashV3`) from a seekable reader and declared byte length.
pub fn compute_unique_hash_v3_from_reader<R: Read + Seek>(
    reader: &mut R,
    file_size: u64,
) -> Result<(String, u64), CliError> {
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
                sample_stride
                    .saturating_mul(block_idx)
                    .saturating_add(head_len)
            };
            let offset = target_offset.min(file_size - read_len);

            reader.seek(SeekFrom::Start(offset))?;
            let slice = &mut buf[..read_len as usize];
            let mut total_read = 0usize;
            while total_read < slice.len() {
                let n = reader.read(&mut slice[total_read..])?;
                if n == 0 {
                    break;
                }
                total_read += n;
            }
            if total_read > 0 {
                hasher.update(&slice[..total_read]);
            }
            if offset.saturating_add(total_read as u64) >= file_size {
                break;
            }
        }
    }

    let digest = format!("{:x}", hasher.finalize());
    Ok((digest, file_size))
}

/// Computes digiKam's `uniqueHash` v3 (`DImg::createUniqueHashV3`) from an in-memory byte slice.
pub fn compute_unique_hash_v3_bytes(bytes: &[u8]) -> (String, u64) {
    let mut cursor = Cursor::new(bytes);
    compute_unique_hash_v3_from_reader(&mut cursor, bytes.len() as u64)
        .expect("in-memory Cursor read/seek cannot fail")
}

/// Computes digiKam's `uniqueHash` v3 (`DImg::createUniqueHashV3`) alongside file byte length.
pub fn compute_unique_hash_v3_with_size(path: &Path) -> Result<(String, u64), CliError> {
    let mut file = File::open(path)?;
    let file_size = file.metadata()?.len();
    compute_unique_hash_v3_from_reader(&mut file, file_size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn unique_hash_v3_bytes_covers_zero_and_boundary_sizes() {
        // 0 bytes -> MD5 of empty input
        let (h0, s0) = compute_unique_hash_v3_bytes(&[]);
        assert_eq!(s0, 0);
        assert_eq!(h0, "d41d8cd98f00b204e9800998ecf8427e");

        // Exactly 100 KiB -> matches full-buffer MD5
        let data_100k = vec![0xABu8; 100 * 1024];
        let (h100, s100) = compute_unique_hash_v3_bytes(&data_100k);
        assert_eq!(s100, 100 * 1024);
        assert_eq!(h100, format!("{:x}", Md5::digest(&data_100k)));

        // Boundary sizes around 100 KiB, 125 KiB, 225 KiB, and >225 KiB
        for size in [
            1usize,
            100 * 1024 - 1,
            100 * 1024 + 1,
            125 * 1024,
            225 * 1024 - 1,
            225 * 1024,
            225 * 1024 + 1,
            300 * 1024,
        ] {
            let buf: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            let (hash, len) = compute_unique_hash_v3_bytes(&buf);
            assert_eq!(len, size as u64);
            assert_eq!(hash.len(), 32);
        }
    }

    #[test]
    fn unique_hash_v3_reader_handles_truncated_stream_and_max_declared_size() {
        let mut short_cursor = Cursor::new(b"hello".as_slice());
        let (h_trunc, s_trunc) =
            compute_unique_hash_v3_from_reader(&mut short_cursor, 500 * 1024).unwrap();
        assert_eq!(s_trunc, 500 * 1024);
        assert_eq!(h_trunc.len(), 32);

        let mut empty_cursor = Cursor::new([0u8; 0].as_slice());
        let (h_max, s_max) =
            compute_unique_hash_v3_from_reader(&mut empty_cursor, u64::MAX).unwrap();
        assert_eq!(s_max, u64::MAX);
        assert_eq!(h_max.len(), 32);
    }
}
