pub mod exiftool;
pub mod image;
pub mod video;
pub mod xmp;

use std::path::Path;

use crate::error::CliError;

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
    pub audio_channel_type: Option<String>,
    pub audio_bit_rate: Option<String>,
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
    // Tags & Labels
    pub keywords: Vec<String>,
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
            || self.audio_channel_type.is_some()
            || self.audio_bit_rate.is_some()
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
        take_some!(audio_channel_type);
        take_some!(audio_bit_rate);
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
        for kw in other.keywords {
            if !self.keywords.contains(&kw) {
                self.keywords.push(kw);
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
        return Some(dt.with_timezone(&chrono::Utc).format("%Y-%m-%dT%H:%M:%SZ").to_string());
    }
    // EXIF format: "YYYY:MM:DD HH:MM:SS"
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

pub fn format_gps_dms_string(deg_abs: f64, pos_hem: char, neg_hem: char, signed_val: f64) -> String {
    let hem = if signed_val < 0.0 { neg_hem } else { pos_hem };
    let d = deg_abs.floor() as u32;
    let rem = (deg_abs - (d as f64)) * 60.0;
    let m = rem.floor() as u32;
    let s = (rem - (m as f64)) * 60.0;
    format!("{d},{m},{s:.2}{hem}")
}

pub fn extract_native(path: &Path, is_video: bool) -> (ExtractedMetadata, bool) {
    let (mut meta, parsed_native) = if is_video {
        video::extract_video_metadata(path)
    } else {
        image::extract_image_metadata(path)
    };

    if let Some(sidecar) = xmp::find_sidecar_path(path) {
        if let Ok(xmp_meta) = xmp::parse_xmp_file(&sidecar) {
            meta.overlay(xmp_meta);
        }
    }

    (meta, parsed_native)
}
