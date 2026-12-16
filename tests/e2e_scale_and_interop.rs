use std::ffi::OsStr;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde_json::Value;
use tempfile::TempDir;

const SCALE_ITEM_COUNT: i64 = 50_000;
const SCALE_DUPLICATE_GROUPS: i64 = 250;
const SCALE_ALBUM_COUNT: i64 = 50;
const MAX_RSS_BYTES: u64 = 128 * 1024 * 1024;
const MAX_COMMAND_DURATION: Duration = Duration::from_secs(10);

struct ChildMetrics {
    status: ExitStatus,
    stdout_bytes: Vec<u8>,
    stderr: String,
    elapsed: Duration,
    peak_rss_bytes: Option<u64>,
}

#[cfg(target_os = "linux")]
mod linux_rusage {
    use std::os::raw::{c_int, c_long};

    #[repr(C)]
    #[derive(Default)]
    pub struct Timeval {
        pub tv_sec: c_long,
        pub tv_usec: c_long,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct Rusage {
        pub ru_utime: Timeval,
        pub ru_stime: Timeval,
        pub ru_maxrss: c_long,
        pub ru_ixrss: c_long,
        pub ru_idrss: c_long,
        pub ru_isrss: c_long,
        pub ru_minflt: c_long,
        pub ru_majflt: c_long,
        pub ru_nswap: c_long,
        pub ru_inblock: c_long,
        pub ru_oublock: c_long,
        pub ru_msgsnd: c_long,
        pub ru_msgrcv: c_long,
        pub ru_nsignals: c_long,
        pub ru_nvcsw: c_long,
        pub ru_nivcsw: c_long,
    }

    extern "C" {
        pub fn wait4(pid: c_int, wstatus: *mut c_int, options: c_int, rusage: *mut Rusage)
            -> c_int;
    }

    pub fn reap_with_rusage(pid: u32) -> (std::process::ExitStatus, Option<u64>) {
        use std::os::unix::process::ExitStatusExt;
        use std::process::ExitStatus;

        let mut status: c_int = 0;
        let mut rusage = Rusage::default();
        loop {
            let rc = unsafe { wait4(pid as c_int, &mut status, 0, &mut rusage) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                panic!("wait4({pid}) failed: {err}");
            }
            break;
        }
        let exit = ExitStatus::from_raw(status);
        // On Linux, ru_maxrss is reported in KiB.
        let peak_bytes = (rusage.ru_maxrss.max(0) as u64).saturating_mul(1024);
        (exit, Some(peak_bytes))
    }
}

fn run_bin_measured<I, S>(args: I) -> ChildMetrics
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let bin = env!("CARGO_BIN_EXE_digikam-cli");
    let start = Instant::now();
    let mut child = Command::new(bin)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn digikam-cli");

    let pid = child.id();
    let stdout_pipe = child.stdout.take().expect("piped stdout");
    let stderr_pipe = child.stderr.take().expect("piped stderr");

    let (stdout_bytes, stderr_bytes) = std::thread::scope(|s| {
        let stderr_handle = s.spawn(|| {
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut BufReader::new(stderr_pipe), &mut buf)
                .expect("read child stderr");
            buf
        });
        let mut out_buf = Vec::new();
        std::io::Read::read_to_end(&mut BufReader::new(stdout_pipe), &mut out_buf)
            .expect("read child stdout");
        let err_buf = stderr_handle.join().expect("join stderr reader");
        (out_buf, err_buf)
    });

    #[cfg(target_os = "linux")]
    let (status, peak_rss_bytes) = {
        let res = linux_rusage::reap_with_rusage(pid);
        // `wait4` already reaped the child PID, so `Child` must not `wait` again.
        std::mem::forget(child);
        res
    };

    #[cfg(not(target_os = "linux"))]
    let (status, peak_rss_bytes) = {
        let _ = pid;
        let status = child.wait().expect("wait child");
        (status, None)
    };

    ChildMetrics {
        status,
        stdout_bytes,
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        elapsed: start.elapsed(),
        peak_rss_bytes,
    }
}

fn build_synthetic_50k_catalog(db_path: &Path) {
    digikam_cli::schema::init_catalog(db_path, true).expect("init synthetic 50k catalog");

    let mut conn = Connection::open(db_path).expect("open synthetic catalog");
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin immediate");

    tx.execute(
        "INSERT INTO AlbumRoots (id, label, status, type, identifier, specificPath, caseSensitivity)
         VALUES (1, 'scale_root', 0, 1, 'volumeid:?path=/tmp/scale_photos', '/', 2)",
        [],
    )
    .expect("insert album root");

    for a in 1..=SCALE_ALBUM_COUNT {
        tx.execute(
            "INSERT INTO Albums (id, albumRoot, relativePath, date)
             VALUES (?1, 1, ?2, '2026-05-01')",
            params![a, format!("/2026/album_{a:02}")],
        )
        .expect("insert album");
    }

    // Seed 5 user tags (TagsTree triggers maintain hierarchy automatically).
    tx.execute(
        "INSERT INTO Tags (id, pid, name) VALUES (100, 0, 'People')",
        [],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO Tags (id, pid, name) VALUES (101, 100, 'Alice')",
        [],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO Tags (id, pid, name) VALUES (102, 0, 'Places')",
        [],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO Tags (id, pid, name) VALUES (103, 102, 'Tokyo')",
        [],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO Tags (id, pid, name) VALUES (104, 0, 'Work')",
        [],
    )
    .unwrap();

    let mut img_stmt = tx
        .prepare(
            "INSERT INTO Images (id, album, name, status, category, modificationDate, fileSize, uniqueHash)
             VALUES (?1, ?2, ?3, 1, 1, '2026-05-01T12:00:00', ?4, ?5)",
        )
        .unwrap();
    let mut info_stmt = tx
        .prepare(
            "INSERT INTO ImageInformation (imageid, rating, creationDate, width, height, format)
             VALUES (?1, ?2, '2026-05-01T12:00:00', 4000, 3000, 'JPG')",
        )
        .unwrap();
    let mut tag_stmt = tx
        .prepare("INSERT INTO ImageTags (imageid, tagid) VALUES (?1, ?2)")
        .unwrap();

    let dup_items_end = SCALE_DUPLICATE_GROUPS * 2;
    for i in 1..=SCALE_ITEM_COUNT {
        let album_id = ((i - 1) % SCALE_ALBUM_COUNT) + 1;
        let (file_size, unique_hash) = if i <= dup_items_end {
            let group = (i - 1) / 2;
            (500_000 + group, format!("duphash_{group:024x}"))
        } else {
            (1_000_000 + i, format!("uniqhash_{i:023x}"))
        };
        img_stmt
            .execute(params![
                i,
                album_id,
                format!("IMG_{i:05}.jpg"),
                file_size,
                unique_hash,
            ])
            .unwrap();
        info_stmt.execute(params![i, i % 6]).unwrap();

        if i % 2 == 0 {
            let tag_id = match i % 3 {
                0 => 101,
                1 => 103,
                _ => 104,
            };
            tag_stmt.execute(params![i, tag_id]).unwrap();
        }
    }

    drop(img_stmt);
    drop(info_stmt);
    drop(tag_stmt);
    tx.commit().expect("commit 50k synthetic catalog");
}

fn assert_child_success(label: &str, metrics: &ChildMetrics) {
    assert!(
        metrics.status.success(),
        "{label} failed (status: {}): {}",
        metrics.status,
        metrics.stderr
    );
}

fn assert_rss_and_latency(label: &str, metrics: &ChildMetrics) {
    assert_child_success(label, metrics);
    let rss_mib = metrics.peak_rss_bytes.map(|b| b as f64 / (1024.0 * 1024.0));
    println!(
        "[scale-50k] {label}: elapsed={:.3}s, peak_rss={}",
        metrics.elapsed.as_secs_f64(),
        rss_mib.map_or_else(|| "n/a".to_string(), |m| format!("{m:.2} MiB"))
    );
    assert!(
        metrics.elapsed < MAX_COMMAND_DURATION,
        "{label} took {:?} (exceeds {:?})",
        metrics.elapsed,
        MAX_COMMAND_DURATION
    );
    if let Some(rss) = metrics.peak_rss_bytes {
        assert!(
            rss < MAX_RSS_BYTES,
            "{label} peak RSS {} MiB exceeded {} MiB ceiling",
            rss as f64 / (1024.0 * 1024.0),
            MAX_RSS_BYTES / (1024 * 1024)
        );
    }
}

#[test]
#[ignore = "Tier 3: 50k-Item scale & RSS ceiling benchmark"]
fn scale_50k_items_query_duplicates_stats_latency_and_rss_ceiling() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let setup_start = Instant::now();
    build_synthetic_50k_catalog(&db);
    println!(
        "[scale-50k] setup 50,000 items: {:.3}s",
        setup_start.elapsed().as_secs_f64()
    );
    let db_s = db.to_str().unwrap();

    // 1. query --ndjson (streaming O(1) memory across 50,000 items)
    let q = run_bin_measured(["--db", db_s, "--ndjson", "query"]);
    assert_rss_and_latency("query --ndjson", &q);
    let mut line_count = 0usize;
    for line in BufReader::new(q.stdout_bytes.as_slice()).lines() {
        let line = line.unwrap();
        if line.is_empty() {
            continue;
        }
        line_count += 1;
        if line_count == 1 || line_count == SCALE_ITEM_COUNT as usize {
            let v: Value = serde_json::from_str(&line).expect("valid ndjson row");
            assert!(v["id"].is_i64());
            assert!(v["name"].is_string());
        }
    }
    assert_eq!(line_count, SCALE_ITEM_COUNT as usize);

    // 2. duplicates --json (250 groups, 500 items)
    let d = run_bin_measured(["--db", db_s, "--json", "duplicates"]);
    assert_rss_and_latency("duplicates --json", &d);
    let dup_report: Value = serde_json::from_slice(&d.stdout_bytes).expect("valid duplicates json");
    assert_eq!(dup_report["group_count"], SCALE_DUPLICATE_GROUPS);
    assert_eq!(dup_report["item_count"], SCALE_DUPLICATE_GROUPS * 2);

    // 3. stats --json
    let s = run_bin_measured(["--db", db_s, "--json", "stats"]);
    assert_rss_and_latency("stats --json", &s);
    let stats: Value = serde_json::from_slice(&s.stdout_bytes).expect("valid stats json");
    assert_eq!(stats["total_items"], SCALE_ITEM_COUNT);
    assert_eq!(stats["collection_roots"], 1);
    assert_eq!(stats["albums"], SCALE_ALBUM_COUNT);
    assert_eq!(stats["tags"], 5);
    assert_eq!(stats["duplicate_groups"], SCALE_DUPLICATE_GROUPS);
    assert_eq!(stats["duplicate_items"], SCALE_DUPLICATE_GROUPS * 2);
}

fn companion_path(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn copy_catalog_non_destructively(src_db: &Path, dst_dir: &Path) -> PathBuf {
    let file_name = src_db
        .file_name()
        .expect("DIGIKAM_SHADOW_DB must point to a database file");
    let dst_db = dst_dir.join(file_name);
    std::fs::copy(src_db, &dst_db).expect("copy shadow catalog db");

    for suffix in ["-wal", "-shm"] {
        let src_companion = companion_path(src_db, suffix);
        if src_companion.exists() {
            let dst_companion = companion_path(&dst_db, suffix);
            std::fs::copy(&src_companion, &dst_companion)
                .expect("copy SQLite wal/shm companion file");
        }
    }
    dst_db
}

fn run_bin_json<I, S>(args: I) -> Value
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let m = run_bin_measured(args);
    assert_child_success("digikam-cli", &m);
    serde_json::from_slice(&m.stdout_bytes).expect("valid JSON stdout")
}

fn run_catalog_mut_json(db_s: &str, cmd_args: &[&str], is_v17: bool) -> Value {
    let mut args = vec!["--db", db_s, "--json"];
    args.extend_from_slice(cmd_args);
    if !is_v17 {
        args.push("--force");
    }
    run_bin_json(args)
}

#[test]
#[ignore = "Tier 3: non-destructive shadow-Catalog interop (set DIGIKAM_SHADOW_DB=/path/to/digikam4.db)"]
fn shadow_catalog_interop_preserves_integrity_and_doctor_health() {
    let Ok(raw_path) = std::env::var("DIGIKAM_SHADOW_DB") else {
        eprintln!("Skipping shadow-Catalog interop test: DIGIKAM_SHADOW_DB is unset");
        return;
    };
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        eprintln!("Skipping shadow-Catalog interop test: DIGIKAM_SHADOW_DB is empty");
        return;
    }

    let src_db = Path::new(trimmed);
    assert!(
        src_db.is_file(),
        "DIGIKAM_SHADOW_DB='{}' does not exist or is not a file",
        src_db.display()
    );

    let tmp = TempDir::new().unwrap();
    let work_db = copy_catalog_non_destructively(src_db, tmp.path());
    let db_s = work_db.to_str().unwrap();

    // 1. Baseline doctor check
    let baseline_doctor = run_bin_json(["--db", db_s, "--json", "doctor"]);
    assert_eq!(
        baseline_doctor["integrity_ok"], true,
        "baseline shadow catalog failed integrity_check: {baseline_doctor}"
    );
    let schema_version = baseline_doctor["schema_version"].as_i64();
    let is_v17 = schema_version == Some(17);
    let baseline_all_roots_ok = baseline_doctor["album_roots"]
        .as_array()
        .is_some_and(|roots| roots.iter().all(|r| r["status"] != "missing"));

    // 2. stats --json & query --count --json
    let baseline_stats = run_bin_json(["--db", db_s, "--json", "stats"]);
    let query_count = run_bin_json(["--db", db_s, "--json", "query", "--count"]);
    assert_eq!(
        query_count["count"], baseline_stats["total_items"],
        "query --count must match stats total_items"
    );

    // 3. duplicates --json
    let dups = run_bin_json(["--db", db_s, "--json", "duplicates"]);
    assert!(dups["group_count"].is_u64());
    assert!(dups["item_count"].is_u64());

    // 4. relocate --dry-run against an existing Collection Root (if any)
    if let Some(first_root_id) = baseline_doctor["album_roots"]
        .as_array()
        .and_then(|roots| roots.first())
        .and_then(|r| r["id"].as_i64())
    {
        let root_id_str = first_root_id.to_string();
        let reloc = run_catalog_mut_json(
            db_s,
            &[
                "relocate",
                "--from",
                &root_id_str,
                "--to",
                "/tmp/digikam-cli-shadow-relocate-dry-run",
                "--type",
                "local-path",
                "--dry-run",
            ],
            is_v17,
        );
        assert_eq!(reloc["dry_run"], true);
        assert_eq!(reloc["committed"], false);
    }

    // 5. tag add + undo --last on first visible Item (if any)
    let ids = run_bin_json([
        "--db",
        db_s,
        "--json",
        "query",
        "--ids-only",
        "--limit",
        "1",
    ]);
    if let Some(first_id) = ids
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(Value::as_i64)
    {
        let id_str = first_id.to_string();
        let add_report = run_catalog_mut_json(
            db_s,
            &["tag", "add", "__digikam_cli_shadow_interop_test__", &id_str],
            is_v17,
        );
        assert_eq!(add_report["committed"], true);

        let undo_report = run_catalog_mut_json(db_s, &["undo", "--last"], is_v17);
        assert_eq!(undo_report["committed"], true);
    }

    // 6. Final doctor + stats + direct SQLite PRAGMA integrity_check
    let after_doctor = run_bin_json(["--db", db_s, "--json", "doctor"]);
    assert_eq!(after_doctor["integrity_ok"], true);
    assert_eq!(
        after_doctor["orphans"], baseline_doctor["orphans"],
        "shadow catalog orphans changed after tag add + undo"
    );
    if is_v17 && baseline_all_roots_ok {
        assert_eq!(
            after_doctor["healthy"], true,
            "expected healthy == true after round-trip: {after_doctor}"
        );
    }

    let after_stats = run_bin_json(["--db", db_s, "--json", "stats"]);
    assert_eq!(after_stats["total_items"], baseline_stats["total_items"]);
    assert_eq!(after_stats["tags"], baseline_stats["tags"]);

    let conn = Connection::open_with_flags(&work_db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open copied shadow catalog read-only");
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .expect("run PRAGMA integrity_check");
    assert!(
        integrity.eq_ignore_ascii_case("ok"),
        "PRAGMA integrity_check returned '{integrity}'"
    );
}
