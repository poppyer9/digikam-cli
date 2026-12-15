use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use exif::{In, Reader, Tag, Value};

use crate::metadata::xmp::parse_xmp_str;
use crate::metadata::{format_gps_dms_string, normalize_exif_datetime, ExtractedMetadata};

fn detect_format_str(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_uppercase();
    match ext.as_str() {
        "JPEG" | "JPE" => Some("JPG".to_string()),
        "TIF" => Some("TIFF".to_string()),
        "HIF" | "HEIC" => Some("HEIF".to_string()),
        "DNG" | "CR2" | "CR3" | "NEF" | "NRW" | "ARW" | "SRF" | "SR2" | "ORF" | "RW2"
        | "PEF" | "RAF" | "RAW" | "SRW" | "3FR" | "FFF" | "MRW" | "ERF" | "KDC" | "DCR"
        | "RWL" | "IIQ" | "X3F" => Some(format!("RAW-{ext}")),
        other => Some(other.to_string()),
    }
}

fn is_raw_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "dng" | "cr2" | "cr3" | "nef" | "nrw" | "arw" | "srf" | "sr2" | "orf" | "rw2" | "pef"
            | "raf" | "raw" | "srw" | "3fr" | "fff" | "mrw" | "erf" | "kdc" | "dcr" | "rwl"
            | "iiq" | "x3f"
    )
}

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
        Value::SRational(vals) => vals.first().filter(|r| r.denom != 0).map(exif::SRational::to_f64),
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

/// Scans JPEG APP1 XMP segment (`http://ns.adobe.com/xap/1.0/\0`) without loading entire file.
fn extract_jpeg_embedded_xmp(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; 2];
    file.read_exact(&mut header).ok()?;
    if header != [0xFF, 0xD8] {
        return None;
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
        file.read_exact(&mut len_buf).ok()?;
        let seg_len = u16::from_be_bytes(len_buf) as usize;
        if seg_len < 2 {
            break;
        }
        let payload_len = seg_len - 2;
        if m == 0xE1 && payload_len <= 1024 * 1024 {
            let mut payload = vec![0u8; payload_len];
            file.read_exact(&mut payload).ok()?;
            if payload.starts_with(XMP_PREFIX) {
                let xml = &payload[XMP_PREFIX.len()..];
                return Some(String::from_utf8_lossy(xml).into_owned());
            }
        } else {
            let mut reader = BufReader::new(&file);
            std::io::copy(&mut (&mut reader).take(payload_len as u64), &mut std::io::sink()).ok()?;
        }
    }
    None
}

pub fn extract_image_metadata(path: &Path) -> (ExtractedMetadata, bool) {
    let mut meta = ExtractedMetadata {
        format: detect_format_str(path),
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
            meta.orientation = field_u32(&exif_data, Tag::Orientation).filter(|o| (1..=8).contains(o));
            meta.aperture = field_rational_f64(&exif_data, Tag::FNumber);
            meta.focal_length = field_rational_f64(&exif_data, Tag::FocalLength);
            meta.focal_length_35 = field_u32(&exif_data, Tag::FocalLengthIn35mmFilm).map(|v| v as f64);
            meta.exposure_time = field_rational_f64(&exif_data, Tag::ExposureTime);
            meta.exposure_program = field_u32(&exif_data, Tag::ExposureProgram);
            meta.exposure_mode = field_u32(&exif_data, Tag::ExposureMode);
            meta.sensitivity = field_u32(&exif_data, Tag::PhotographicSensitivity);
            meta.flash = field_u32(&exif_data, Tag::Flash);
            meta.white_balance = field_u32(&exif_data, Tag::WhiteBalance);
            meta.metering_mode = field_u32(&exif_data, Tag::MeteringMode);

            if meta.width.is_none() {
                meta.width = field_u32(&exif_data, Tag::PixelXDimension);
            }
            if meta.height.is_none() {
                meta.height = field_u32(&exif_data, Tag::PixelYDimension);
            }

            if let Some(raw_orig) = field_string(&exif_data, Tag::DateTimeOriginal)
                .or_else(|| field_string(&exif_data, Tag::DateTime))
            {
                meta.creation_date = normalize_exif_datetime(&raw_orig);
            }
            if let Some(raw_dig) = field_string(&exif_data, Tag::DateTimeDigitized) {
                meta.digitization_date = normalize_exif_datetime(&raw_dig);
            }

            if let Some(lat) = field_gps_dms(&exif_data, Tag::GPSLatitude, Tag::GPSLatitudeRef, 'S') {
                meta.latitude_number = Some(lat);
                meta.latitude = Some(format_gps_dms_string(lat.abs(), 'N', 'S', lat));
            }
            if let Some(lon) = field_gps_dms(&exif_data, Tag::GPSLongitude, Tag::GPSLongitudeRef, 'W') {
                meta.longitude_number = Some(lon);
                meta.longitude = Some(format_gps_dms_string(lon.abs(), 'E', 'W', lon));
            }
            if let Some(alt) = field_rational_f64(&exif_data, Tag::GPSAltitude) {
                let below = field_u32(&exif_data, Tag::GPSAltitudeRef) == Some(1);
                meta.altitude = Some(if below { -alt } else { alt });
            }
        }
    }

    if let Some(xml) = extract_jpeg_embedded_xmp(path) {
        meta.overlay(parse_xmp_str(&xml));
    }

    if is_raw_extension(path) {
        native_ok = false;
    }

    (meta, native_ok)
}
