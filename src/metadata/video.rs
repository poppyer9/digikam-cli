use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};

use crate::metadata::{detect_media_format, ExtractedMetadata};

fn read_u32_be<R: Read>(r: &mut R) -> Option<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).ok()?;
    Some(u32::from_be_bytes(b))
}

fn read_u64_be<R: Read>(r: &mut R) -> Option<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b).ok()?;
    Some(u64::from_be_bytes(b))
}

fn mp4_mac_epoch_to_iso(secs_since_1904: u64) -> Option<String> {
    if secs_since_1904 == 0 {
        return None;
    }
    let secs = i64::try_from(secs_since_1904).ok()?;
    let delta = Duration::try_seconds(secs)?;
    let epoch_1904: DateTime<Utc> = Utc.with_ymd_and_hms(1904, 1, 1, 0, 0, 0).single()?;
    let dt = epoch_1904.checked_add_signed(delta)?;
    Some(dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

fn parse_mvhd<R: Read + Seek>(f: &mut R, start: u64, end: u64, out: &mut ExtractedMetadata) {
    let len = end.saturating_sub(start);
    if len < 20 || f.seek(SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut vf = [0u8; 4];
    if f.read_exact(&mut vf).is_err() {
        return;
    }
    let version = vf[0];
    if version == 0 && len >= 20 {
        let ctime = read_u32_be(f).unwrap_or(0) as u64;
        let _mtime = read_u32_be(f).unwrap_or(0);
        let timescale = read_u32_be(f).unwrap_or(0) as u64;
        let duration = read_u32_be(f).unwrap_or(0) as u64;
        if out.creation_date.is_none() {
            out.creation_date = mp4_mac_epoch_to_iso(ctime);
        }
        if timescale > 0 && duration > 0 {
            let ms = (u128::from(duration) * 1000) / u128::from(timescale);
            out.duration_ms = Some(ms.to_string());
        }
    } else if version == 1 && len >= 32 {
        let ctime = read_u64_be(f).unwrap_or(0);
        let _mtime = read_u64_be(f).unwrap_or(0);
        let timescale = read_u32_be(f).unwrap_or(0) as u64;
        let duration = read_u64_be(f).unwrap_or(0);
        if out.creation_date.is_none() {
            out.creation_date = mp4_mac_epoch_to_iso(ctime);
        }
        if timescale > 0 && duration > 0 {
            let ms = (u128::from(duration) * 1000) / u128::from(timescale);
            out.duration_ms = Some(ms.to_string());
        }
    }
}

fn parse_tkhd<R: Read + Seek>(f: &mut R, start: u64, end: u64, out: &mut ExtractedMetadata) {
    if f.seek(SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut vf = [0u8; 4];
    if f.read_exact(&mut vf).is_err() {
        return;
    }
    let version = vf[0];
    let wh_offset = if version == 1 { 88 } else { 76 };
    let Some(seek_pos) = start.checked_add(wh_offset) else {
        return;
    };
    if end.saturating_sub(start) < wh_offset + 8 || f.seek(SeekFrom::Start(seek_pos)).is_err() {
        return;
    }
    let w_fixed = read_u32_be(f).unwrap_or(0);
    let h_fixed = read_u32_be(f).unwrap_or(0);
    let w = (w_fixed >> 16) as i64;
    let h = (h_fixed >> 16) as i64;
    if w > 0 && h > 0 && out.width.is_none() {
        out.width = Some(w);
        out.height = Some(h);
        out.aspect_ratio = Some(format!("{w}:{h}"));
    }
}

fn parse_mdhd<R: Read + Seek>(f: &mut R, start: u64, end: u64) -> Option<u32> {
    if end.saturating_sub(start) < 16 || f.seek(SeekFrom::Start(start)).is_err() {
        return None;
    }
    let mut vf = [0u8; 4];
    f.read_exact(&mut vf).ok()?;
    let offset = if vf[0] == 1 { 20 } else { 12 };
    let seek_pos = start.checked_add(offset)?;
    if end.saturating_sub(start) < offset + 4 || f.seek(SeekFrom::Start(seek_pos)).is_err() {
        return None;
    }
    read_u32_be(f).filter(|&ts| ts > 0)
}

fn parse_stts<R: Read + Seek>(
    f: &mut R,
    start: u64,
    end: u64,
    mdhd_timescale: Option<u32>,
    out: &mut ExtractedMetadata,
) {
    let Some(timescale) = mdhd_timescale else {
        return;
    };
    let Some(seek_pos) = start.checked_add(4) else {
        return;
    };
    if end.saturating_sub(start) < 16 || f.seek(SeekFrom::Start(seek_pos)).is_err() {
        return;
    }
    let entry_count = read_u32_be(f).unwrap_or(0);
    if entry_count == 0 {
        return;
    }
    let _sample_count = read_u32_be(f).unwrap_or(0);
    let sample_delta = read_u32_be(f).unwrap_or(0);
    if sample_delta > 0 && out.frame_rate.is_none() && out.video_codec.is_some() {
        let fps = (timescale as f64) / (sample_delta as f64);
        if (1.0..=240.0).contains(&fps) {
            out.frame_rate = Some(format!("{fps:.2}"));
        }
    }
}

fn parse_stsd<R: Read + Seek>(f: &mut R, start: u64, end: u64, out: &mut ExtractedMetadata) {
    let Some(seek_pos) = start.checked_add(8) else {
        return;
    };
    if end.saturating_sub(start) < 16 || f.seek(SeekFrom::Start(seek_pos)).is_err() {
        return;
    }
    let _entry_size = read_u32_be(f).unwrap_or(0);
    let mut fourcc = [0u8; 4];
    if f.read_exact(&mut fourcc).is_ok() {
        let codec = String::from_utf8_lossy(&fourcc).trim().to_string();
        if !codec.is_empty() {
            match codec.as_str() {
                "mp4a" | "ac-3" | "ec-3" | "alac" | "opus" => {
                    if out.audio_compressor.is_none() {
                        out.audio_compressor = Some(codec);
                    }
                }
                _ => {
                    if out.video_codec.is_none() {
                        out.video_codec = Some(codec);
                    }
                }
            }
        }
    }
}

fn walk_mp4_boxes<R: Read + Seek>(
    f: &mut R,
    start: u64,
    end: u64,
    depth: usize,
    mdhd_timescale: &mut Option<u32>,
    out: &mut ExtractedMetadata,
) {
    if depth > 6 {
        return;
    }
    let mut pos = start;
    while pos.checked_add(8).is_some_and(|hdr_end| hdr_end <= end) {
        if f.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }
        let Some(size32) = read_u32_be(f) else {
            break;
        };
        let mut kind = [0u8; 4];
        if f.read_exact(&mut kind).is_err() {
            break;
        }
        let (box_size, header_len) = if size32 == 1 {
            if pos.checked_add(16).is_none_or(|hdr_end| hdr_end > end) {
                break;
            }
            let Some(size64) = read_u64_be(f) else {
                break;
            };
            (size64, 16u64)
        } else if size32 == 0 {
            (end - pos, 8u64)
        } else {
            (u64::from(size32), 8u64)
        };
        let Some(box_end) = pos.checked_add(box_size) else {
            break;
        };
        if box_size < header_len || box_end > end {
            break;
        }
        let Some(payload_start) = pos.checked_add(header_len) else {
            break;
        };

        match &kind {
            b"moov" | b"mdia" | b"minf" | b"stbl" => {
                walk_mp4_boxes(f, payload_start, box_end, depth + 1, mdhd_timescale, out);
            }
            b"trak" => {
                let mut track_ts = None;
                walk_mp4_boxes(f, payload_start, box_end, depth + 1, &mut track_ts, out);
            }
            b"mvhd" => parse_mvhd(f, payload_start, box_end, out),
            b"tkhd" => parse_tkhd(f, payload_start, box_end, out),
            b"mdhd" => *mdhd_timescale = parse_mdhd(f, payload_start, box_end),
            b"stsd" => parse_stsd(f, payload_start, box_end, out),
            b"stts" => parse_stts(f, payload_start, box_end, *mdhd_timescale, out),
            _ => {}
        }

        pos = box_end;
    }
}

/// Extracts MP4/MOV box metadata from a seekable reader of length `file_len`.
pub fn extract_video_metadata_from_reader<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    format: Option<String>,
) -> (ExtractedMetadata, bool) {
    let mut meta = ExtractedMetadata {
        format,
        ..Default::default()
    };

    if file_len < 8 {
        return (meta, false);
    }

    let mut head = [0u8; 8];
    if reader.read_exact(&mut head).is_ok()
        && matches!(&head[4..8], b"ftyp" | b"moov" | b"wide" | b"free" | b"mdat")
    {
        let mut ts = None;
        walk_mp4_boxes(reader, 0, file_len, 0, &mut ts, &mut meta);
        let parsed =
            meta.duration_ms.is_some() || meta.width.is_some() || meta.video_codec.is_some();
        return (meta, parsed);
    }

    (meta, false)
}

/// Extracts MP4/MOV box metadata from an in-memory byte slice.
pub fn extract_video_metadata_bytes(bytes: &[u8]) -> (ExtractedMetadata, bool) {
    let mut cursor = Cursor::new(bytes);
    extract_video_metadata_from_reader(&mut cursor, bytes.len() as u64, None)
}

pub fn extract_video_metadata(path: &Path) -> (ExtractedMetadata, bool) {
    let format = detect_media_format(path, true);
    let Ok(mut file) = File::open(path) else {
        return (
            ExtractedMetadata {
                format,
                ..Default::default()
            },
            false,
        );
    };
    let Ok(file_len) = file.metadata().map(|m| m.len()) else {
        return (
            ExtractedMetadata {
                format,
                ..Default::default()
            },
            false,
        );
    };
    extract_video_metadata_from_reader(&mut file, file_len, format)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn box_u32(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = len.to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn extract_video_metadata_bytes_parses_valid_and_truncated_headers() {
        assert!(!extract_video_metadata_bytes(&[]).1);
        assert!(!extract_video_metadata_bytes(b"ftyp").1);
        assert!(!extract_video_metadata_bytes(b"\x00\x00\x00\x08ftyp").1);

        // Build minimal ftyp + moov(mvhd v0 + trak(tkhd + mdia(mdhd + minf(stbl(stsd + stts)))))
        let ftyp = box_u32(b"ftyp", b"isom\x00\x00\x02\x00");
        let mut mvhd_payload = vec![0u8; 20];
        mvhd_payload[4..8].copy_from_slice(&3_800_000_000u32.to_be_bytes()); // ctime
        mvhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes()); // timescale
        mvhd_payload[16..20].copy_from_slice(&2500u32.to_be_bytes()); // duration -> 2500ms
        let mvhd = box_u32(b"mvhd", &mvhd_payload);

        let mut tkhd_payload = vec![0u8; 84];
        tkhd_payload[76..80].copy_from_slice(&(1920u32 << 16).to_be_bytes());
        tkhd_payload[80..84].copy_from_slice(&(1080u32 << 16).to_be_bytes());
        let tkhd = box_u32(b"tkhd", &tkhd_payload);

        let mut mdhd_payload = vec![0u8; 20];
        mdhd_payload[12..16].copy_from_slice(&30000u32.to_be_bytes());
        let mdhd = box_u32(b"mdhd", &mdhd_payload);

        let mut stsd_payload = vec![0u8; 16];
        stsd_payload[12..16].copy_from_slice(b"avc1");
        let stsd = box_u32(b"stsd", &stsd_payload);

        let mut stts_payload = vec![0u8; 16];
        stts_payload[4..8].copy_from_slice(&1u32.to_be_bytes()); // entry_count
        stts_payload[8..12].copy_from_slice(&60u32.to_be_bytes()); // sample_count
        stts_payload[12..16].copy_from_slice(&1000u32.to_be_bytes()); // sample_delta -> 30 fps
        let stts = box_u32(b"stts", &stts_payload);

        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&stsd);
        stbl_payload.extend_from_slice(&stts);
        let stbl = box_u32(b"stbl", &stbl_payload);
        let minf = box_u32(b"minf", &stbl);
        let mut mdia_payload = Vec::new();
        mdia_payload.extend_from_slice(&mdhd);
        mdia_payload.extend_from_slice(&minf);
        let mdia = box_u32(b"mdia", &mdia_payload);
        let mut trak_payload = Vec::new();
        trak_payload.extend_from_slice(&tkhd);
        trak_payload.extend_from_slice(&mdia);
        let trak = box_u32(b"trak", &trak_payload);
        let mut moov_payload = Vec::new();
        moov_payload.extend_from_slice(&mvhd);
        moov_payload.extend_from_slice(&trak);
        let moov = box_u32(b"moov", &moov_payload);

        let mut mp4 = Vec::new();
        mp4.extend_from_slice(&ftyp);
        mp4.extend_from_slice(&moov);

        let (meta, ok) = extract_video_metadata_bytes(&mp4);
        assert!(ok);
        assert_eq!(meta.duration_ms.as_deref(), Some("2500"));
        assert_eq!(meta.width, Some(1920));
        assert_eq!(meta.height, Some(1080));
        assert_eq!(meta.video_codec.as_deref(), Some("avc1"));
        assert_eq!(meta.frame_rate.as_deref(), Some("30.00"));
    }

    #[test]
    fn extract_video_metadata_bytes_resists_overflows_infinite_loops_and_bad_epochs() {
        // 1. Extended 64-bit size box where pos + size64 would overflow u64 and wrap backwards
        let ftyp = box_u32(b"ftyp", b"isom"); // 12 bytes -> next pos = 12
        let mut overflow_box = Vec::new();
        overflow_box.extend_from_slice(&1u32.to_be_bytes()); // size32 == 1 (64-bit extended)
        overflow_box.extend_from_slice(b"free");
        overflow_box.extend_from_slice(&(u64::MAX - 4).to_be_bytes());
        let mut data1 = ftyp.clone();
        data1.extend_from_slice(&overflow_box);
        let (_meta1, _ok1) = extract_video_metadata_bytes(&data1);

        // 2. mvhd v1 with u64::MAX ctime and u64::MAX duration (chrono & u64*1000 overflow)
        let mut mvhd_v1 = vec![0u8; 32];
        mvhd_v1[0] = 1; // version 1
        mvhd_v1[4..12].copy_from_slice(&u64::MAX.to_be_bytes()); // ctime
        mvhd_v1[20..24].copy_from_slice(&1u32.to_be_bytes()); // timescale = 1
        mvhd_v1[24..32].copy_from_slice(&u64::MAX.to_be_bytes()); // duration = u64::MAX
        let moov = box_u32(b"moov", &box_u32(b"mvhd", &mvhd_v1));
        let mut data2 = ftyp.clone();
        data2.extend_from_slice(&moov);
        let (_meta2, _ok2) = extract_video_metadata_bytes(&data2);

        // 3. Zero-sized box (size == 0) inside moov and at top level
        let mut zero_box = Vec::new();
        zero_box.extend_from_slice(&0u32.to_be_bytes());
        zero_box.extend_from_slice(b"moov");
        zero_box.extend_from_slice(&0u32.to_be_bytes());
        zero_box.extend_from_slice(b"free");
        let mut data3 = ftyp;
        data3.extend_from_slice(&zero_box);
        let (_meta3, _ok3) = extract_video_metadata_bytes(&data3);
    }
}
