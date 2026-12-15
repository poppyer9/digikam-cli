use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use md5::{Digest, Md5};

use crate::error::CliError;

const FIRST_BLOCK_SIZE: u64 = 100 * 1024;
const NEXT_BLOCK_SIZE: u64 = 25 * 1024;

/// Computes digiKam's `uniqueHash` v3 (`DImg::createUniqueHashV3`) alongside file byte length.
pub fn compute_unique_hash_v3_with_size(path: &Path) -> Result<(String, u64), CliError> {
    let mut file = File::open(path)?;
    let file_size = file.metadata()?.len();

    let fsize = file_size.min(FIRST_BLOCK_SIZE);
    let bsize = file_size - fsize;
    let block = bsize.min(NEXT_BLOCK_SIZE);
    let step = (bsize - block) / 5 + 1;

    let mut hasher = Md5::new();
    if fsize > 0 {
        let mut buf = vec![0u8; fsize as usize];
        for sp in 0..6u64 {
            let rsize = if sp == 0 { fsize } else { block };
            let rstep = if sp == 0 { 0 } else { step * sp + fsize };
            let offset = rstep.min(file_size - rsize);

            file.seek(SeekFrom::Start(offset))?;
            let slice = &mut buf[..rsize as usize];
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

pub fn compute_unique_hash_v3(path: &Path) -> Result<String, CliError> {
    Ok(compute_unique_hash_v3_with_size(path)?.0)
}
