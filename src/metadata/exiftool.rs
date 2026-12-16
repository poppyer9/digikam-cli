use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::error::CliError;
use crate::metadata::xmp::clean_tag_path;
use crate::metadata::{format_gps_dms_string, normalize_exif_datetime, ExtractedMetadata, MetadataFallback};

const DEFAULT_TIMEOUT_SECS: u64 = 30;
const EXIFTOOL_TIMEOUT_ENV: &str = "DIGIKAM_CLI_EXIFTOOL_TIMEOUT_MS";

fn timeout_from_env() -> Duration {
    std::env::var(EXIFTOOL_TIMEOUT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_TIMEOUT_SECS))
}

fn format_timeout(d: Duration) -> String {
    if d.subsec_millis() == 0 && d.as_secs() > 0 {
        format!("{}s", d.as_secs())
    } else {
        format!("{}ms", d.as_millis())
    }
}

#[derive(Debug)]
struct WorkerProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    lines_rx: mpsc::Receiver<Result<String, String>>,
    next_id: u64,
    timeout: Duration,
}

impl WorkerProcess {
    fn spawn(timeout: Duration) -> Result<Self, CliError> {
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

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        let _ = tx.send(Err("exiftool process terminated unexpectedly".to_string()));
                        break;
                    }
                    Ok(_) => {
                        if tx.send(Ok(line.clone())).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(format!("exiftool read error: {e}")));
                        break;
                    }
                }
            }
        });

        Ok(Self {
            child,
            stdin: Some(stdin),
            lines_rx: rx,
            next_id: 1,
            timeout,
        })
    }

    fn query_json(&mut self, path: &Path) -> Result<Value, CliError> {
        let id = self.next_id;
        self.next_id += 1;

        let path_str = path.to_str().ok_or_else(|| {
            CliError::Other(format!("Non-UTF-8 path for exiftool: {}", path.display()))
        })?;

        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| CliError::Other("exiftool stdin pipe closed".to_string()))?;
        writeln!(stdin, "-json")?;
        writeln!(stdin, "-n")?;
        writeln!(stdin, "{path_str}")?;
        writeln!(stdin, "-execute{id}")?;
        stdin.flush()?;

        let sentinel = format!("{{ready{id}}}");
        let mut buf = String::new();
        let deadline = Instant::now() + self.timeout;
        let timeout_err = |child: &mut Child| {
            let _ = child.kill();
            CliError::Other(format!(
                "exiftool timed out after {} on '{}'",
                format_timeout(self.timeout),
                path.display()
            ))
        };
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(timeout_err(&mut self.child));
            }
            match self.lines_rx.recv_timeout(remaining) {
                Ok(Ok(line)) => {
                    if line.trim() == sentinel {
                        break;
                    }
                    buf.push_str(&line);
                }
                Ok(Err(msg)) => {
                    if let Ok(Some(status)) = self.child.try_wait() {
                        if !status.success() {
                            return Err(CliError::Other(format!("{msg} (exit status {status})")));
                        }
                    }
                    return Err(CliError::Other(msg));
                }
                Err(_) => return Err(timeout_err(&mut self.child)),
            }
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
        if let Some(mut stdin) = self.stdin.take() {
            let _ = writeln!(stdin, "-stay_open");
            let _ = writeln!(stdin, "False");
            let _ = stdin.flush();
        }
        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return;
                }
                Ok(None) => thread::sleep(Duration::from_millis(5)),
            }
        }
    }
}

#[derive(Debug)]
pub struct ExifToolWorker {
    available: OnceLock<bool>,
    proc: Mutex<Option<WorkerProcess>>,
    timeout: Duration,
}

impl ExifToolWorker {
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            available: OnceLock::new(),
            proc: Mutex::new(None),
            timeout,
        }
    }
}

impl Default for ExifToolWorker {
    fn default() -> Self {
        Self::with_timeout(timeout_from_env())
    }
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
            if let Some(f) = v.as_f64().filter(|f| f.is_finite()) {
                return Some(f);
            }
            if let Some(s) = v
                .as_str()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|f| f.is_finite())
            {
                return Some(s);
            }
        }
    }
    None
}

fn json_tag_paths(obj: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["TagsList", "HierarchicalSubject", "Subject", "Keywords"] {
        if let Some(v) = obj.get(key) {
            match v {
                Value::Array(items) => {
                    for item in items {
                        if let Some(tp) = item.as_str().and_then(clean_tag_path) {
                            if !out.contains(&tp) {
                                out.push(tp);
                            }
                        }
                    }
                }
                Value::String(s) => {
                    for part in s.split(',') {
                        if let Some(tp) = clean_tag_path(part) {
                            if !out.contains(&tp) {
                                out.push(tp);
                            }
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
        duration_ms: json_f64(obj, &["Duration"])
            .map(|secs| ((secs * 1000.0).round() as i64).to_string()),
        frame_rate: json_str(obj, &["VideoFrameRate"]),
        video_codec: json_str(obj, &["CompressorID", "VideoCodec"]),
        audio_compressor: json_str(obj, &["AudioFormat"]),
        comment: json_str(obj, &["Description", "ImageDescription", "UserComment"]),
        headline: json_str(obj, &["Headline"]),
        title: json_str(obj, &["Title"]),
        tag_paths: json_tag_paths(obj),
        pick_label: json_i64(obj, &["PickLabel"]).filter(|p| (0..=3).contains(p)),
        color_label: json_i64(obj, &["ColorLabel"]).filter(|c| (0..=9).contains(c)),
        ..Default::default()
    };

    if let (Some(lat), Some(lon)) = (
        json_f64(obj, &["GPSLatitude"]),
        json_f64(obj, &["GPSLongitude"]),
    ) {
        meta.latitude_number = Some(lat);
        meta.latitude = Some(format_gps_dms_string(lat, 'N', 'S'));
        meta.longitude_number = Some(lon);
        meta.longitude = Some(format_gps_dms_string(lon, 'E', 'W'));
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
            *guard = Some(WorkerProcess::spawn(self.timeout)?);
        }
        let proc = guard.as_mut().expect("spawned above");
        let res = proc.query_json(path);
        if res.is_err() {
            // Reset broken/timed-out worker so next item spawns a clean one.
            *guard = None;
        }
        Ok(map_exiftool_json(&res?))
    }
}
