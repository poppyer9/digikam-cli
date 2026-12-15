use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use exif::{Context, In, Reader, Tag, Value};

use crate::metadata::xmp::{clean_tag_path, parse_xmp_str};
use crate::metadata::{
    detect_media_format, format_gps_dms_string, is_raw_extension, normalize_exif_datetime,
    ExtractedMetadata,
};

fn field_string(exif_data: &exif::Exif, tag: Tag) -> Option<String> {
    let field = exif_data.get_field(tag, In::PRIMARY)?;
    match &field.value {
        Value::Ascii(items) => {
            let bytes = items.first()?;
            let s = String::from_utf8_lossy(bytes)
                .trim_matches(char::from(0))
                .trim()
                .to_string();
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        }
        _ => {
            let s = field.display_value().to_string();
            let trimmed = s.trim().trim_matches('"').to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        }
    }
}

fn field_u32(exif_data: &exif::Exif, tag: Tag) -> Option<i64> {
    let field = exif_data.get_field(tag, In::PRIMARY)?;
    field.value.get_uint(0).map(i64::from)
}

fn field_rational_f64(exif_data: &exif::Exif, tag: Tag) -> Option<f64> {
    let field = exif_data.get_field(tag, In::PRIMARY)?;
    match &field.value {
        Value::Rational(vals) => vals.first().filter(|r| r.denom != 0).map(exif::Rational::to_f64),
        Value::SRational(vals) => vals
            .first()
            .filter(|r| r.denom != 0)
            .map(exif::SRational::to_f64),
        _ => None,
    }
}

fn field_gps_dms(exif_data: &exif::Exif, coord_tag: Tag, ref_tag: Tag, neg_ref: char) -> Option<f64> {
    let field = exif_data.get_field(coord_tag, In::PRIMARY)?;
    let Value::Rational(vals) = &field.value else {
        return None;
    };
    if vals.len() < 3 || vals[0].denom == 0 || vals[1].denom == 0 || vals[2].denom == 0 {
        return None;
    }
    let deg = vals[0].to_f64() + vals[1].to_f64() / 60.0 + vals[2].to_f64() / 3600.0;
    let ref_ch = field_string(exif_data, ref_tag)
        .and_then(|s| s.chars().next())
        .map(|c| c.to_ascii_uppercase());
    if ref_ch == Some(neg_ref) {
        Some(-deg)
    } else {
        Some(deg)
    }
}

fn parse_iptc_iim(data: &[u8], out: &mut ExtractedMetadata) {
    let mut i = 0usize;
    while i + 5 <= data.len() {
        if data[i] != 0x1C {
            i += 1;
            continue;
        }
        let record = data[i + 1];
        let dataset = data[i + 2];
        let len = u16::from_be_bytes([data[i + 3], data[i + 4]]) as usize;
        let val_start = i + 5;
        let val_end = val_start.saturating_add(len);
        if val_end > data.len() {
            break;
        }
        if record == 2 {
            let text = String::from_utf8_lossy(&data[val_start..val_end])
                .trim()
                .to_string();
            if !text.is_empty() {
                match dataset {
                    5 if out.title.is_none() => out.title = Some(text),
                    25 => {
                        if let Some(tp) = clean_tag_path(&text) {
                            if !out.tag_paths.contains(&tp) {
                                out.tag_paths.push(tp);
                            }
                        }
                    }
                    105 if out.headline.is_none() => out.headline = Some(text),
                    120 if out.comment.is_none() => out.comment = Some(text),
                    _ => {}
                }
            }
        }
        i = val_end;
    }
}

fn parse_photoshop_app13(payload: &[u8], out: &mut ExtractedMetadata) {
    const PS_HEADER: &[u8] = b"Photoshop 3.0\0";
    if !payload.starts_with(PS_HEADER) {
        return;
    }
    let mut pos = PS_HEADER.len();
    while pos + 12 <= payload.len() {
        if &payload[pos..pos + 4] != b"8BIM" {
            break;
        }
        let res_id = u16::from_be_bytes([payload[pos + 4], payload[pos + 5]]);
        let name_len = payload[pos + 6] as usize;
        let padded_name = (1 + name_len + 1) & !1;
        let size_pos = pos + 6 + padded_name;
        if size_pos + 4 > payload.len() {
            break;
        }
        let res_size = u32::from_be_bytes([
            payload[size_pos],
            payload[size_pos + 1],
            payload[size_pos + 2],
            payload[size_pos + 3],
        ]) as usize;
        let data_start = size_pos + 4;
        let data_end = data_start.saturating_add(res_size);
        if data_end > payload.len() {
            break;
        }
        if res_id == 0x0404 {
            parse_iptc_iim(&payload[data_start..data_end], out);
        }
        pos = data_end + (res_size & 1);
    }
}

/// Extracts embedded XMP (APP1) and IPTC-IIM (APP13) from JPEG segments without loading the full file.
fn extract_jpeg_segments(path: &Path, out: &mut ExtractedMetadata) {
    let Ok(mut file) = File::open(path) else {
        return;
    };
    let mut header = [0u8; 2];
    if file.read_exact(&mut header).is_err() || header != [0xFF, 0xD8] {
        return;
    }
    const XMP_PREFIX: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
    let mut marker = [0u8; 2];
    while file.read_exact(&mut marker).is_ok() {
        if marker[0] != 0xFF {
            break;
        }
        let m = marker[1];
        if m == 0xD9 || m == 0xDA {
            break;
        }
        if m == 0x00 || (0xD0..=0xD8).contains(&m) {
            continue;
        }
        let mut len_buf = [0u8; 2];
        if file.read_exact(&mut len_buf).is_err() {
            break;
        }
        let seg_len = u16::from_be_bytes(len_buf) as usize;
        if seg_len < 2 {
            break;
        }
        let payload_len = seg_len - 2;
        if (m == 0xE1 || m == 0xED) && payload_len <= 1024 * 1024 {
            let mut payload = vec![0u8; payload_len];
            if file.read_exact(&mut payload).is_err() {
                break;
            }
            if m == 0xE1 && payload.starts_with(XMP_PREFIX) {
                let xml = String::from_utf8_lossy(&payload[XMP_PREFIX.len()..]);
                out.overlay(parse_xmp_str(&xml));
            } else if m == 0xED {
                parse_photoshop_app13(&payload, out);
            }
        } else {
            let mut reader = BufReader::new(&file);
            if std::io::copy(&mut (&mut reader).take(payload_len as u64), &mut std::io::sink())
                .is_err()
            {
                break;
            }
        }
    }
}

/// Extracts embedded XMP from PNG `iTXt` chunk (`XML:com.adobe.xmp`).
fn extract_png_embedded_xmp(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut sig = [0u8; 8];
    file.read_exact(&mut sig).ok()?;
    if &sig != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    const XMP_KEY: &[u8] = b"XML:com.adobe.xmp\0";
    let mut hdr = [0u8; 8];
    while file.read_exact(&mut hdr).is_ok() {
        let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        let kind = &hdr[4..8];
        if kind == b"IEND" {
            break;
        }
        if kind == b"iTXt" && len <= 1024 * 1024 {
            let mut data = vec![0u8; len];
            file.read_exact(&mut data).ok()?;
            let mut crc = [0u8; 4];
            file.read_exact(&mut crc).ok()?;
            if data.starts_with(XMP_KEY) && data.len() > XMP_KEY.len() + 2 {
                // Skip compression flag (1), compression method (1), language tag\0, translated keyword\0
                let rest = &data[XMP_KEY.len()..];
                let compressed = rest[0] != 0;
                if !compressed {
                    let after_lang = rest[2..].splitn(2, |&b| b == 0).nth(1)?;
                    let xml_bytes = after_lang.splitn(2, |&b| b == 0).nth(1)?;
                    return Some(String::from_utf8_lossy(xml_bytes).into_owned());
                }
            }
        } else {
            let mut reader = BufReader::new(&file);
            std::io::copy(&mut (&mut reader).take((len as u64) + 4), &mut std::io::sink()).ok()?;
        }
    }
    None
}

pub fn extract_image_metadata(path: &Path) -> (ExtractedMetadata, bool) {
    let mut meta = ExtractedMetadata {
        format: detect_media_format(path, false),
        ..Default::default()
    };

    let mut native_ok = false;

    if let Ok(dims) = imagesize::size(path) {
        meta.width = Some(dims.width as i64);
        meta.height = Some(dims.height as i64);
        native_ok = true;
    }

    if let Ok(file) = File::open(path) {
        let mut reader = BufReader::new(file);
        if let Ok(exif_data) = Reader::new().read_from_container(&mut reader) {
            native_ok = true;
            meta.make = field_string(&exif_data, Tag::Make);
            meta.model = field_string(&exif_data, Tag::Model);
            meta.lens = field_string(&exif_data, Tag::LensModel);
            meta.orientation =
                field_u32(&exif_data, Tag::Orientation).filter(|o| (1..=8).contains(o));
            meta.aperture = field_rational_f64(&exif_data, Tag::FNumber);
            meta.focal_length = field_rational_f64(&exif_data, Tag::FocalLength);
            meta.focal_length_35 =
                field_u32(&exif_data, Tag::FocalLengthIn35mmFilm).map(|v| v as f64);
            meta.exposure_time = field_rational_f64(&exif_data, Tag::ExposureTime);
            meta.exposure_program = field_u32(&exif_data, Tag::ExposureProgram);
            meta.exposure_mode = field_u32(&exif_data, Tag::ExposureMode);
            meta.sensitivity = field_u32(&exif_data, Tag::PhotographicSensitivity);
            meta.flash = field_u32(&exif_data, Tag::Flash);
            meta.white_balance = field_u32(&exif_data, Tag::WhiteBalance);
            meta.metering_mode = field_u32(&exif_data, Tag::MeteringMode);

            if meta.width.is_none() {
                meta.width = field_u32(&exif_data, Tag::PixelXDimension)
                    .or_else(|| field_u32(&exif_data, Tag::ImageWidth));
            }
            if meta.height.is_none() {
                meta.height = field_u32(&exif_data, Tag::PixelYDimension)
                    .or_else(|| field_u32(&exif_data, Tag::ImageLength));
            }

            if let Some(raw_orig) = field_string(&exif_data, Tag::DateTimeOriginal)
                .or_else(|| field_string(&exif_data, Tag::DateTime))
            {
                meta.creation_date = normalize_exif_datetime(&raw_orig);
            }
            if let Some(raw_dig) = field_string(&exif_data, Tag::DateTimeDigitized) {
                meta.digitization_date = normalize_exif_datetime(&raw_dig);
            }

            if let Some(lat) = field_gps_dms(&exif_data, Tag::GPSLatitude, Tag::GPSLatitudeRef, 'S')
            {
                meta.latitude_number = Some(lat);
                meta.latitude = Some(format_gps_dms_string(lat, 'N', 'S'));
            }
            if let Some(lon) =
                field_gps_dms(&exif_data, Tag::GPSLongitude, Tag::GPSLongitudeRef, 'W')
            {
                meta.longitude_number = Some(lon);
                meta.longitude = Some(format_gps_dms_string(lon, 'E', 'W'));
            }
            if let Some(alt) = field_rational_f64(&exif_data, Tag::GPSAltitude) {
                let below = field_u32(&exif_data, Tag::GPSAltitudeRef) == Some(1);
                meta.altitude = Some(if below { -alt } else { alt });
            }

            // TIFF tag 700 (0x02BC) embedded XMP packet
            if let Some(xmp_field) = exif_data.get_field(Tag(Context::Tiff, 700), In::PRIMARY) {
                if let Value::Byte(bytes) = &xmp_field.value {
                    let xml = String::from_utf8_lossy(bytes);
                    meta.overlay(parse_xmp_str(&xml));
                }
            }
        }
    }

    extract_jpeg_segments(path, &mut meta);
    if let Some(xml) = extract_png_embedded_xmp(path) {
        meta.overlay(parse_xmp_str(&xml));
    }

    if is_raw_extension(path) {
        native_ok = false;
    }

    (meta, native_ok)
}
