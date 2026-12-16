pub mod exiftool;
pub mod image;
pub mod video;
pub mod xmp;

use std::path::Path;

use crate::error::CliError;

pub const RAW_EXTENSIONS: &[&str] = &[
    "dng", "cr2", "cr3", "nef", "nrw", "arw", "srf", "sr2", "orf", "rw2", "pef", "raf", "raw",
    "srw", "3fr", "fff", "mrw", "erf", "kdc", "dcr", "rwl", "iiq", "x3f",
];

pub fn is_raw_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| RAW_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

pub fn detect_media_format(path: &Path, is_video: bool) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_uppercase();
    if is_video {
        return Some(match ext.as_str() {
            "MPEG" | "MPG" | "MPE" => "MPEG".to_string(),
            "ASF" | "WMV" => "WMV".to_string(),
            "AVI" | "DIVX" => "AVI".to_string(),
            "MKV" | "MKS" => "MKV".to_string(),
            "M4V" | "MOV" | "M2V" => "MOV".to_string(),
            "3GP" | "3G2" => "3GP".to_string(),
            _ => ext,
        });
    }
    if RAW_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
        return Some(format!("RAW-{ext}"));
    }
    Some(match ext.as_str() {
        "JPEG" | "JPE" => "JPG".to_string(),
        "TIF" => "TIFF".to_string(),
        "HIF" | "HEIC" => "HEIF".to_string(),
        _ => ext,
    })
}

#[derive(Debug, Clone, Default)]
pub struct ExtractedMetadata {
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub format: Option<String>,
    pub orientation: Option<i64>,
    pub rating: Option<i64>,
    pub creation_date: Option<String>,
    pub digitization_date: Option<String>,
    // ImageMetadata
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub aperture: Option<f64>,
    pub focal_length: Option<f64>,
    pub focal_length_35: Option<f64>,
    pub exposure_time: Option<f64>,
    pub exposure_program: Option<i64>,
    pub exposure_mode: Option<i64>,
    pub sensitivity: Option<i64>,
    pub flash: Option<i64>,
    pub white_balance: Option<i64>,
    pub metering_mode: Option<i64>,
    // VideoMetadata
    pub aspect_ratio: Option<String>,
    pub duration_ms: Option<String>,
    pub frame_rate: Option<String>,
    pub video_codec: Option<String>,
    pub audio_compressor: Option<String>,
    // GPS
    pub latitude: Option<String>,
    pub latitude_number: Option<f64>,
    pub longitude: Option<String>,
    pub longitude_number: Option<f64>,
    pub altitude: Option<f64>,
    // Comments
    pub comment: Option<String>,
    pub headline: Option<String>,
    pub title: Option<String>,
    // Tags & Internal Labels
    pub tag_paths: Vec<String>,
    pub pick_label: Option<i64>,
    pub color_label: Option<i64>,
}

impl ExtractedMetadata {
    pub fn has_image_metadata(&self) -> bool {
        self.make.is_some()
            || self.model.is_some()
            || self.lens.is_some()
            || self.aperture.is_some()
            || self.focal_length.is_some()
            || self.focal_length_35.is_some()
            || self.exposure_time.is_some()
            || self.exposure_program.is_some()
            || self.exposure_mode.is_some()
            || self.sensitivity.is_some()
            || self.flash.is_some()
            || self.white_balance.is_some()
            || self.metering_mode.is_some()
    }

    pub fn has_video_metadata(&self) -> bool {
        self.aspect_ratio.is_some()
            || self.duration_ms.is_some()
            || self.frame_rate.is_some()
            || self.video_codec.is_some()
            || self.audio_compressor.is_some()
    }

    pub fn overlay(&mut self, other: ExtractedMetadata) {
        macro_rules! take_some {
            ($field:ident) => {
                if other.$field.is_some() {
                    self.$field = other.$field;
                }
            };
        }
        take_some!(width);
        take_some!(height);
        take_some!(format);
        take_some!(orientation);
        take_some!(rating);
        take_some!(creation_date);
        take_some!(digitization_date);
        take_some!(make);
        take_some!(model);
        take_some!(lens);
        take_some!(aperture);
        take_some!(focal_length);
        take_some!(focal_length_35);
        take_some!(exposure_time);
        take_some!(exposure_program);
        take_some!(exposure_mode);
        take_some!(sensitivity);
        take_some!(flash);
        take_some!(white_balance);
        take_some!(metering_mode);
        take_some!(aspect_ratio);
        take_some!(duration_ms);
        take_some!(frame_rate);
        take_some!(video_codec);
        take_some!(audio_compressor);
        take_some!(latitude);
        take_some!(latitude_number);
        take_some!(longitude);
        take_some!(longitude_number);
        take_some!(altitude);
        take_some!(comment);
        take_some!(headline);
        take_some!(title);
        take_some!(pick_label);
        take_some!(color_label);
        for tp in other.tag_paths {
            if !self.tag_paths.contains(&tp) {
                self.tag_paths.push(tp);
            }
        }
    }
}

/// Narrow external-process seam for fallback metadata extraction (e.g. `exiftool -stay_open`).
pub trait MetadataFallback: Send + Sync {
    fn is_available(&self) -> bool;
    fn extract(&self, path: &Path) -> Result<ExtractedMetadata, CliError>;
}

pub fn normalize_exif_datetime(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return Some(
            dt.with_timezone(&chrono::Utc)
                .format("%Y-%m-%dT%H:%M:%SZ")
                .to_string(),
        );
    }
    for fmt in [
        "%Y:%m:%d %H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(naive.and_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string());
        }
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        let dt = date.and_hms_opt(0, 0, 0)?;
        return Some(dt.and_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string());
    }
    None
}

pub fn format_gps_dms_string(signed_val: f64, pos_hem: char, neg_hem: char) -> String {
    let hem = if signed_val < 0.0 { neg_hem } else { pos_hem };
    let abs_val = signed_val.abs();
    let d = abs_val.floor() as u32;
    let rem = (abs_val - (d as f64)) * 60.0;
    let m = rem.floor() as u32;
    let s = (rem - (m as f64)) * 60.0;
    format!("{d},{m},{s:.2}{hem}")
}

pub fn overlay_sidecar(media_path: &Path, meta: &mut ExtractedMetadata) {
    if let Some(sidecar) = xmp::find_sidecar_path(media_path) {
        if let Ok(xmp_meta) = xmp::parse_xmp_file(&sidecar) {
            meta.overlay(xmp_meta);
        }
    }
}

pub fn extract_native(path: &Path, is_video: bool) -> (ExtractedMetadata, bool) {
    let (mut meta, parsed_native) = if is_video {
        video::extract_video_metadata(path)
    } else {
        image::extract_image_metadata(path)
    };
    overlay_sidecar(path, &mut meta);
    (meta, parsed_native)
}
