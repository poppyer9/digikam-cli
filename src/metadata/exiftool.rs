use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use crate::error::CliError;
use crate::metadata::{format_gps_dms_string, normalize_exif_datetime, ExtractedMetadata, MetadataFallback};

#[derive(Debug)]
struct WorkerProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl WorkerProcess {
    fn spawn() -> Result<Self, CliError> {
        let mut child = Command::new("exiftool")
            .args(["-stay_open", "True", "-@", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| CliError::Other(format!("Failed to start exiftool: {e}")))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CliError::Other("Missing exiftool stdin pipe".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CliError::Other("Missing exiftool stdout pipe".to_string()))?;

        Ok(Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        })
    }

    fn query_json(&mut self, path: &Path) -> Result<Value, CliError> {
        let id = self.next_id;
        self.next_id += 1;

        let path_str = path.to_str().ok_or_else(|| {
            CliError::Other(format!("Non-UTF-8 path for exiftool: {}", path.display()))
        })?;

        writeln!(self.stdin, "-json")?;
        writeln!(self.stdin, "-n")?;
        writeln!(self.stdin, "{path_str}")?;
        writeln!(self.stdin, "-execute{id}")?;
        self.stdin.flush()?;

        let sentinel = format!("{{ready{id}}}");
        let mut buf = String::new();
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.stdout.read_line(&mut line)?;
            if n == 0 {
                return Err(CliError::Other(
                    "exiftool process terminated unexpectedly".to_string(),
                ));
            }
            if line.trim() == sentinel {
                break;
            }
            buf.push_str(&line);
        }

        let arr: Value = serde_json::from_str(&buf)
            .map_err(|e| CliError::Other(format!("Invalid exiftool JSON output: {e}")))?;
        Ok(arr
            .as_array()
            .and_then(|a| a.first().cloned())
            .unwrap_or(Value::Null))
    }
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "-stay_open");
        let _ = writeln!(self.stdin, "False");
        let _ = self.stdin.flush();
        let _ = self.child.wait();
    }
}

#[derive(Debug, Default)]
pub struct ExifToolWorker {
    available: OnceLock<bool>,
    proc: Mutex<Option<WorkerProcess>>,
}

fn json_str(obj: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(s) = v.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            } else if let Some(n) = v.as_i64() {
                return Some(n.to_string());
            } else if let Some(n) = v.as_f64() {
                return Some(n.to_string());
            }
        }
    }
    None
}

fn json_i64(obj: &Value, keys: &[&str]) -> Option<i64> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(n) = v.as_i64() {
                return Some(n);
            }
            if let Some(f) = v.as_f64() {
                return Some(f.round() as i64);
            }
            if let Some(s) = v.as_str().and_then(|s| s.trim().parse::<i64>().ok()) {
                return Some(s);
            }
        }
    }
    None
}

fn json_f64(obj: &Value, keys: &[&str]) -> Option<f64> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(f) = v.as_f64() {
                return Some(f);
            }
            if let Some(s) = v.as_str().and_then(|s| s.trim().parse::<f64>().ok()) {
                return Some(s);
            }
        }
    }
    None
}

fn json_keywords(obj: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["TagsList", "HierarchicalSubject", "Subject", "Keywords"] {
        if let Some(v) = obj.get(key) {
            match v {
                Value::Array(items) => {
                    for item in items {
                        if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            let normalized = s.replace('|', "/");
                            if !out.contains(&normalized) {
                                out.push(normalized);
                            }
                        }
                    }
                }
                Value::String(s) => {
                    for part in s.split(',') {
                        let t = part.trim().replace('|', "/");
                        if !t.is_empty() && !out.contains(&t) {
                            out.push(t);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

pub fn map_exiftool_json(obj: &Value) -> ExtractedMetadata {
    let mut meta = ExtractedMetadata {
        width: json_i64(obj, &["ImageWidth", "ExifImageWidth"]),
        height: json_i64(obj, &["ImageHeight", "ExifImageHeight"]),
        orientation: json_i64(obj, &["Orientation"]).filter(|o| (1..=8).contains(o)),
        rating: json_i64(obj, &["Rating"]).filter(|r| (0..=5).contains(r)),
        creation_date: json_str(obj, &["DateTimeOriginal", "CreateDate", "DateCreated"])
            .and_then(|s| normalize_exif_datetime(&s)),
        digitization_date: json_str(obj, &["DateTimeDigitized"])
            .and_then(|s| normalize_exif_datetime(&s)),
        make: json_str(obj, &["Make"]),
        model: json_str(obj, &["Model"]),
        lens: json_str(obj, &["LensModel", "Lens", "LensID"]),
        aperture: json_f64(obj, &["FNumber", "Aperture"]),
        focal_length: json_f64(obj, &["FocalLength"]),
        focal_length_35: json_f64(obj, &["FocalLengthIn35mmFormat"]),
        exposure_time: json_f64(obj, &["ExposureTime", "ShutterSpeed"]),
        exposure_program: json_i64(obj, &["ExposureProgram"]),
        exposure_mode: json_i64(obj, &["ExposureMode"]),
        sensitivity: json_i64(obj, &["ISO"]),
        flash: json_i64(obj, &["Flash"]),
        white_balance: json_i64(obj, &["WhiteBalance"]),
        metering_mode: json_i64(obj, &["MeteringMode"]),
        duration_ms: json_f64(obj, &["Duration"]).map(|secs| ((secs * 1000.0).round() as i64).to_string()),
        frame_rate: json_str(obj, &["VideoFrameRate"]),
        video_codec: json_str(obj, &["CompressorID", "VideoCodec"]),
        audio_compressor: json_str(obj, &["AudioFormat"]),
        comment: json_str(obj, &["Description", "ImageDescription", "UserComment"]),
        headline: json_str(obj, &["Headline"]),
        title: json_str(obj, &["Title"]),
        keywords: json_keywords(obj),
        pick_label: json_i64(obj, &["PickLabel"]).filter(|p| (0..=3).contains(p)),
        color_label: json_i64(obj, &["ColorLabel"]).filter(|c| (0..=9).contains(c)),
        ..Default::default()
    };

    if let (Some(lat), Some(lon)) = (
        json_f64(obj, &["GPSLatitude"]),
        json_f64(obj, &["GPSLongitude"]),
    ) {
        meta.latitude_number = Some(lat);
        meta.latitude = Some(format_gps_dms_string(lat.abs(), 'N', 'S', lat));
        meta.longitude_number = Some(lon);
        meta.longitude = Some(format_gps_dms_string(lon.abs(), 'E', 'W', lon));
    }
    meta.altitude = json_f64(obj, &["GPSAltitude"]);
    meta
}

impl MetadataFallback for ExifToolWorker {
    fn is_available(&self) -> bool {
        *self.available.get_or_init(|| {
            Command::new("exiftool")
                .arg("-ver")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    }

    fn extract(&self, path: &Path) -> Result<ExtractedMetadata, CliError> {
        let mut guard = self
            .proc
            .lock()
            .map_err(|_| CliError::Other("exiftool mutex poisoned".to_string()))?;
        if guard.is_none() {
            *guard = Some(WorkerProcess::spawn()?);
        }
        let proc = guard.as_mut().expect("spawned above");
        let obj = proc.query_json(path)?;
        Ok(map_exiftool_json(&obj))
    }
}
