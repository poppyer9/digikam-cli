use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, Duration, TimeZone, Utc};

use crate::metadata::{detect_media_format, ExtractedMetadata};

fn read_u32_be(r: &mut File) -> Option<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).ok()?;
    Some(u32::from_be_bytes(b))
}

fn read_u64_be(r: &mut File) -> Option<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b).ok()?;
    Some(u64::from_be_bytes(b))
}

fn mp4_mac_epoch_to_iso(secs_since_1904: u64) -> Option<String> {
    if secs_since_1904 == 0 {
        return None;
    }
    let epoch_1904: DateTime<Utc> = Utc.with_ymd_and_hms(1904, 1, 1, 0, 0, 0).single()?;
    let dt = epoch_1904 + Duration::seconds(secs_since_1904 as i64);
    Some(dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

fn parse_mvhd(f: &mut File, start: u64, end: u64, out: &mut ExtractedMetadata) {
    if end - start < 20 || f.seek(SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut vf = [0u8; 4];
    if f.read_exact(&mut vf).is_err() {
        return;
    }
    let version = vf[0];
    if version == 0 && end - start >= 20 {
        let ctime = read_u32_be(f).unwrap_or(0) as u64;
        let _mtime = read_u32_be(f).unwrap_or(0);
        let timescale = read_u32_be(f).unwrap_or(0) as u64;
        let duration = read_u32_be(f).unwrap_or(0) as u64;
        if out.creation_date.is_none() {
            out.creation_date = mp4_mac_epoch_to_iso(ctime);
        }
        if timescale > 0 && duration > 0 {
            let ms = (duration * 1000) / timescale;
            out.duration_ms = Some(ms.to_string());
        }
    } else if version == 1 && end - start >= 32 {
        let ctime = read_u64_be(f).unwrap_or(0);
        let _mtime = read_u64_be(f).unwrap_or(0);
        let timescale = read_u32_be(f).unwrap_or(0) as u64;
        let duration = read_u64_be(f).unwrap_or(0);
        if out.creation_date.is_none() {
            out.creation_date = mp4_mac_epoch_to_iso(ctime);
        }
        if timescale > 0 && duration > 0 {
            let ms = (duration * 1000) / timescale;
            out.duration_ms = Some(ms.to_string());
        }
    }
}

fn parse_tkhd(f: &mut File, start: u64, end: u64, out: &mut ExtractedMetadata) {
    if f.seek(SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut vf = [0u8; 4];
    if f.read_exact(&mut vf).is_err() {
        return;
    }
    let version = vf[0];
    let wh_offset = if version == 1 { 88 } else { 76 };
    if end - start < wh_offset + 8 || f.seek(SeekFrom::Start(start + wh_offset)).is_err() {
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

fn parse_mdhd(f: &mut File, start: u64, end: u64) -> Option<u32> {
    if end - start < 16 || f.seek(SeekFrom::Start(start)).is_err() {
        return None;
    }
    let mut vf = [0u8; 4];
    f.read_exact(&mut vf).ok()?;
    let offset = if vf[0] == 1 { 20 } else { 12 };
    if end - start < offset + 4 || f.seek(SeekFrom::Start(start + offset)).is_err() {
        return None;
    }
    read_u32_be(f).filter(|&ts| ts > 0)
}

fn parse_stts(
    f: &mut File,
    start: u64,
    end: u64,
    mdhd_timescale: Option<u32>,
    out: &mut ExtractedMetadata,
) {
    let Some(timescale) = mdhd_timescale else {
        return;
    };
    if end - start < 16 || f.seek(SeekFrom::Start(start + 4)).is_err() {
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

fn parse_stsd(f: &mut File, start: u64, end: u64, out: &mut ExtractedMetadata) {
    if end - start < 16 || f.seek(SeekFrom::Start(start + 8)).is_err() {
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

fn walk_mp4_boxes(
    f: &mut File,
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
    while pos + 8 <= end {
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
            if pos + 16 > end {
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
        if box_size < header_len || pos + box_size > end {
            break;
        }
        let payload_start = pos + header_len;
        let box_end = pos + box_size;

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

pub fn extract_video_metadata(path: &Path) -> (ExtractedMetadata, bool) {
    let mut meta = ExtractedMetadata {
        format: detect_media_format(path, true),
        ..Default::default()
    };

    let Ok(mut file) = File::open(path) else {
        return (meta, false);
    };
    let Ok(file_len) = file.metadata().map(|m| m.len()) else {
        return (meta, false);
    };
    if file_len < 8 {
        return (meta, false);
    }

    let mut head = [0u8; 8];
    if file.read_exact(&mut head).is_ok()
        && matches!(&head[4..8], b"ftyp" | b"moov" | b"wide" | b"free" | b"mdat")
    {
        let mut ts = None;
        walk_mp4_boxes(&mut file, 0, file_len, 0, &mut ts, &mut meta);
        let parsed = meta.duration_ms.is_some() || meta.width.is_some() || meta.video_codec.is_some();
        return (meta, parsed);
    }

    (meta, false)
}
