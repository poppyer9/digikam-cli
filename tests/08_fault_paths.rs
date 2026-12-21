use std::ffi::OsStr;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::Value;
use tempfile::TempDir;

fn run_bin(args: &[&str], envs: &[(&str, &OsStr)]) -> Output {
    let bin = env!("CARGO_BIN_EXE_digikam-cli");
    let mut cmd = Command::new(bin);
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn minimal_png() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

fn setup_scanned_catalog() -> (TempDir, PathBuf, PathBuf, i64) {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let root = tmp.path().join("library");
    fs::create_dir_all(root.join("album_a")).unwrap();
    fs::create_dir_all(root.join("album_b")).unwrap();
    fs::write(root.join("album_a/shot.png"), minimal_png()).unwrap();

    let db_str = db.to_str().unwrap();
    let out = run_bin(&["init", db_str], &[]);
    assert!(
        out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = run_bin(
        &["--db", db_str, "--json", "scan", root.to_str().unwrap()],
        &[],
    );
    assert!(
        out.status.success(),
        "scan failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let conn = Connection::open(&db).unwrap();
    let item_id: i64 = conn
        .query_row("SELECT id FROM Images WHERE name = 'shot.png'", [], |r| {
            r.get(0)
        })
        .unwrap();
    (tmp, db, root, item_id)
}

fn spawn_lock_holder(db: &Path, sql: &'static str) -> (mpsc::Sender<()>, thread::JoinHandle<()>) {
    let (locked_tx, locked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let db_bg = db.to_path_buf();
    let handle = thread::spawn(move || {
        let conn = Connection::open(&db_bg).unwrap();
        conn.execute_batch(sql).unwrap();
        locked_tx.send(()).unwrap();
        let _ = release_rx.recv();
        let _ = conn.execute_batch("ROLLBACK;");
    });
    locked_rx.recv().unwrap();
    (release_tx, handle)
}

#[test]
fn sqlite_busy_exclusive_lock_aborts_cleanly_without_partial_writes_or_oplog_corruption() {
    let (_tmp, db, root, item_id) = setup_scanned_catalog();
    let db_str = db.to_str().unwrap();
    let oplog_path = PathBuf::from(format!("{db_str}.oplog.jsonl"));

    // Seed one valid prior journal entry so we verify zero corruption/truncation on existing oplog.
    let out = run_bin(
        &["--db", db_str, "--json", "rate", "3", &item_id.to_string()],
        &[],
    );
    assert!(
        out.status.success(),
        "seed rate failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let oplog_before = fs::read_to_string(&oplog_path).unwrap();
    assert_eq!(oplog_before.lines().count(), 1);

    let (release_tx, holder) = spawn_lock_holder(&db, "BEGIN EXCLUSIVE;");
    let busy_env = [("DIGIKAM_CLI_BUSY_TIMEOUT_MS", OsStr::new("150"))];

    // 1. Mutating `rate` hits SQLITE_BUSY cleanly
    let t0 = Instant::now();
    let rate_out = run_bin(
        &["--db", db_str, "--json", "rate", "5", &item_id.to_string()],
        &busy_env,
    );
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "expected configurable busy timeout ~150ms, took {elapsed:?}"
    );
    assert!(
        !rate_out.status.success(),
        "rate must fail under BEGIN EXCLUSIVE"
    );
    let err_json: Value = serde_json::from_slice(&rate_out.stderr).unwrap();
    assert_eq!(err_json["code"], "SQLITE_ERROR");
    let err_msg = err_json["error"].as_str().unwrap().to_lowercase();
    assert!(
        err_msg.contains("locked") || err_msg.contains("busy"),
        "stderr={}",
        String::from_utf8_lossy(&rate_out.stderr)
    );

    // 2. `scan` on a new root hits SQLITE_BUSY cleanly without partial AlbumRoots/Albums/Images
    let new_root = root.join("extra_sub");
    fs::create_dir_all(&new_root).unwrap();
    fs::write(new_root.join("new.png"), minimal_png()).unwrap();
    let scan_out = run_bin(
        &["--db", db_str, "--json", "scan", new_root.to_str().unwrap()],
        &busy_env,
    );
    assert!(
        !scan_out.status.success(),
        "scan must fail under BEGIN EXCLUSIVE"
    );
    let scan_err: Value = serde_json::from_slice(&scan_out.stderr).unwrap();
    assert_eq!(scan_err["code"], "SQLITE_ERROR");

    let _ = release_tx.send(());
    holder.join().unwrap();

    // Verify Catalog and Operation Journal remain completely intact
    let conn = Connection::open(&db).unwrap();
    let rating: i64 = conn
        .query_row(
            "SELECT rating FROM ImageInformation WHERE imageid = ?1",
            [item_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rating, 3, "rating must remain 3 after SQLITE_BUSY");

    let image_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM Images", [], |r| r.get(0))
        .unwrap();
    assert_eq!(image_count, 1, "no partial Images rows after busy scan");

    let root_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM AlbumRoots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(root_count, 1, "no partial AlbumRoots after busy scan");

    let oplog_after = fs::read_to_string(&oplog_path).unwrap();
    assert_eq!(
        oplog_after, oplog_before,
        "oplog must be byte-for-byte unchanged"
    );

    let hist_out = run_bin(&["--db", db_str, "--json", "history"], &[]);
    assert!(hist_out.status.success());
    let hist: Vec<Value> = serde_json::from_slice(&hist_out.stdout).unwrap();
    assert_eq!(hist.len(), 1);
}

#[test]
fn sqlite_busy_immediate_lock_aborts_fs_mutations_before_touching_disk() {
    let (_tmp, db, root, item_id) = setup_scanned_catalog();
    let db_str = db.to_str().unwrap();
    let oplog_path = PathBuf::from(format!("{db_str}.oplog.jsonl"));

    let out = run_bin(
        &["--db", db_str, "--json", "rate", "4", &item_id.to_string()],
        &[],
    );
    assert!(out.status.success());
    let oplog_before = fs::read_to_string(&oplog_path).unwrap();

    // BEGIN IMMEDIATE blocks the CLI's write lock BEFORE plan_ops / execute_disk_plan run,
    // so zero directories are created and zero files are renamed on disk.
    let (release_tx, holder) = spawn_lock_holder(&db, "BEGIN IMMEDIATE;");
    let busy_env = [("DIGIKAM_CLI_BUSY_TIMEOUT_MS", OsStr::new("150"))];

    let id_str = item_id.to_string();
    let move_create = run_bin(
        &[
            "--db",
            db_str,
            "--json",
            "move",
            "--to",
            "/new_album",
            "--create-album",
            &id_str,
        ],
        &busy_env,
    );
    let rename_out = run_bin(
        &["--db", db_str, "--json", "rename", &id_str, "renamed.png"],
        &busy_env,
    );
    let album_move = run_bin(
        &[
            "--db", db_str, "--json", "album", "move", "/album_a", "--to", "/album_c",
        ],
        &busy_env,
    );
    let album_rename = run_bin(
        &[
            "--db",
            db_str,
            "--json",
            "album",
            "rename",
            "/album_a",
            "album_renamed",
        ],
        &busy_env,
    );

    #[cfg(unix)]
    let move_into_ro_album = {
        let album_b = root.join("album_b");
        fs::set_permissions(&album_b, PermissionsExt::from_mode(0o555)).unwrap();
        let out = run_bin(
            &[
                "--db", db_str, "--json", "move", "--to", "/album_b", &id_str,
            ],
            &busy_env,
        );
        fs::set_permissions(&album_b, PermissionsExt::from_mode(0o755)).unwrap();
        out
    };

    let _ = release_tx.send(());
    holder.join().unwrap();

    for (label, out) in [
        ("move --create-album", move_create),
        ("rename", rename_out),
        ("album move", album_move),
        ("album rename", album_rename),
    ] {
        assert!(!out.status.success(), "{label} must fail under SQLITE_BUSY");
        let err_json: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(
            err_json["code"], "SQLITE_ERROR",
            "{label} stderr={err_json}"
        );
    }

    #[cfg(unix)]
    {
        assert!(!move_into_ro_album.status.success());
        let err_json: Value = serde_json::from_slice(&move_into_ro_album.stderr).unwrap();
        assert_eq!(
            err_json["code"], "SQLITE_ERROR",
            "BEGIN IMMEDIATE must fail before pre-flight touches album_b: {err_json}"
        );
    }

    assert!(root.join("album_a/shot.png").is_file());
    assert!(!root.join("new_album").exists());
    assert!(!root.join("album_b/shot.png").exists());
    assert!(!root.join("album_c").exists());
    assert!(!root.join("album_renamed").exists());

    let conn = Connection::open(&db).unwrap();
    let (album_rel, name): (String, String) = conn
        .query_row(
            "SELECT a.relativePath, i.name FROM Images i JOIN Albums a ON a.id = i.album WHERE i.id = ?1",
            [item_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(album_rel, "/album_a");
    assert_eq!(name, "shot.png");
    assert_eq!(fs::read_to_string(&oplog_path).unwrap(), oplog_before);
}

#[cfg(unix)]
#[test]
fn readonly_db_file_and_readonly_db_dir_abort_cleanly_without_corruption() {
    let (tmp, db, root, item_id) = setup_scanned_catalog();
    let db_str = db.to_str().unwrap();
    let oplog_path = PathBuf::from(format!("{db_str}.oplog.jsonl"));

    // 1. Parent DB directory is read-only before any .oplog.jsonl exists (WAL -shm/-wal cannot be created)
    fs::set_permissions(tmp.path(), PermissionsExt::from_mode(0o555)).unwrap();
    let dir_ro_rate = run_bin(
        &["--db", db_str, "--json", "rate", "5", &item_id.to_string()],
        &[],
    );
    fs::set_permissions(tmp.path(), PermissionsExt::from_mode(0o755)).unwrap();
    assert!(!dir_ro_rate.status.success());
    let dir_err: Value = serde_json::from_slice(&dir_ro_rate.stderr).unwrap();
    assert_eq!(dir_err["code"], "SQLITE_ERROR");
    assert!(!oplog_path.exists());

    // 1b. Writable DB, but --oplog resides in a read-only directory -> IO_ERROR before any SQLite write
    let ro_oplog_dir = tmp.path().join("ro_oplog");
    fs::create_dir_all(&ro_oplog_dir).unwrap();
    let ro_oplog = ro_oplog_dir.join("journal.jsonl");
    fs::set_permissions(&ro_oplog_dir, PermissionsExt::from_mode(0o555)).unwrap();
    let oplog_ro_rate = run_bin(
        &[
            "--db",
            db_str,
            "--oplog",
            ro_oplog.to_str().unwrap(),
            "--json",
            "rate",
            "5",
            &item_id.to_string(),
        ],
        &[],
    );
    fs::set_permissions(&ro_oplog_dir, PermissionsExt::from_mode(0o755)).unwrap();
    assert!(!oplog_ro_rate.status.success());
    let oplog_err: Value = serde_json::from_slice(&oplog_ro_rate.stderr).unwrap();
    assert_eq!(oplog_err["code"], "IO_ERROR");
    assert!(!ro_oplog.exists());
    {
        let conn = Connection::open(&db).unwrap();
        let rating: Option<i64> = conn
            .query_row(
                "SELECT rating FROM ImageInformation WHERE imageid = ?1",
                [item_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_ne!(
            rating,
            Some(5),
            "Catalog must not mutate when oplog cannot open"
        );
    }

    // 2. Seed one valid journal entry, then mark digikam4.db read-only (0o444)
    let seed_out = run_bin(
        &["--db", db_str, "--json", "rate", "2", &item_id.to_string()],
        &[],
    );
    assert!(seed_out.status.success());
    let oplog_before = fs::read_to_string(&oplog_path).unwrap();

    fs::set_permissions(&db, PermissionsExt::from_mode(0o444)).unwrap();
    let id_str = item_id.to_string();
    let ro_rate = run_bin(&["--db", db_str, "--json", "rate", "5", &id_str], &[]);
    let ro_scan = run_bin(
        &[
            "--db",
            db_str,
            "--json",
            "scan",
            root.to_str().unwrap(),
            "--full-rescan",
        ],
        &[],
    );
    let ro_move = run_bin(
        &[
            "--db",
            db_str,
            "--json",
            "move",
            "--to",
            "/new_album",
            "--create-album",
            &id_str,
        ],
        &[],
    );
    let ro_rename = run_bin(
        &["--db", db_str, "--json", "rename", &id_str, "renamed.png"],
        &[],
    );
    let ro_album_move = run_bin(
        &[
            "--db", db_str, "--json", "album", "move", "/album_a", "--to", "/album_c",
        ],
        &[],
    );
    let ro_album_rename = run_bin(
        &[
            "--db",
            db_str,
            "--json",
            "album",
            "rename",
            "/album_a",
            "album_renamed",
        ],
        &[],
    );
    let ro_undo = run_bin(&["--db", db_str, "--json", "undo", "--last"], &[]);
    let ro_dry_run = run_bin(
        &[
            "--db",
            db_str,
            "--json",
            "move",
            "--to",
            "/album_b",
            "--dry-run",
            &id_str,
        ],
        &[],
    );
    let album_b = root.join("album_b");
    fs::set_permissions(&album_b, PermissionsExt::from_mode(0o555)).unwrap();
    let ro_move_ro_album = run_bin(
        &[
            "--db", db_str, "--json", "move", "--to", "/album_b", &id_str,
        ],
        &[],
    );
    fs::set_permissions(&album_b, PermissionsExt::from_mode(0o755)).unwrap();
    fs::set_permissions(&db, PermissionsExt::from_mode(0o644)).unwrap();

    for (label, out) in [
        ("rate", ro_rate),
        ("scan", ro_scan),
        ("move", ro_move),
        ("rename", ro_rename),
        ("album move", ro_album_move),
        ("album rename", ro_album_rename),
        ("undo", ro_undo),
        ("move into ro album", ro_move_ro_album),
    ] {
        assert!(!out.status.success(), "{label} must fail on read-only DB");
        let err_json: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(
            err_json["code"], "SQLITE_ERROR",
            "{label} stderr={err_json}"
        );
    }

    assert!(
        ro_dry_run.status.success(),
        "move --dry-run must still work on read-only DB: {}",
        String::from_utf8_lossy(&ro_dry_run.stderr)
    );
    let dry_json: Value = serde_json::from_slice(&ro_dry_run.stdout).unwrap();
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["committed"], false);

    assert!(root.join("album_a/shot.png").is_file());
    assert!(!root.join("new_album").exists());
    assert!(!root.join("album_b/shot.png").exists());
    assert!(!root.join("album_c").exists());
    assert!(!root.join("album_renamed").exists());
    assert_eq!(fs::read_to_string(&oplog_path).unwrap(), oplog_before);

    let conn = Connection::open(&db).unwrap();
    let rating: i64 = conn
        .query_row(
            "SELECT rating FROM ImageInformation WHERE imageid = ?1",
            [item_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rating, 2);

    let hist_out = run_bin(&["--db", db_str, "--json", "history"], &[]);
    assert!(hist_out.status.success());
    let hist: Vec<Value> = serde_json::from_slice(&hist_out.stdout).unwrap();
    assert_eq!(hist.len(), 1);
}

#[cfg(unix)]
#[test]
fn readonly_and_unreadable_albums_abort_cleanly() {
    let (_tmp, db, root, item_id) = setup_scanned_catalog();
    let db_str = db.to_str().unwrap();
    let oplog_path = PathBuf::from(format!("{db_str}.oplog.jsonl"));

    // 1. Read-only destination Album blocks `move` at pre-flight
    let album_b = root.join("album_b");
    fs::set_permissions(&album_b, PermissionsExt::from_mode(0o555)).unwrap();
    let ro_move = run_bin(
        &[
            "--db",
            db_str,
            "--json",
            "move",
            "--to",
            "/album_b",
            &item_id.to_string(),
        ],
        &[],
    );
    fs::set_permissions(&album_b, PermissionsExt::from_mode(0o755)).unwrap();
    assert!(!ro_move.status.success());
    let err_json: Value = serde_json::from_slice(&ro_move.stderr).unwrap();
    assert_eq!(err_json["code"], "IO_ERROR");
    assert!(root.join("album_a/shot.png").is_file());
    assert!(!oplog_path.exists());

    // 2. Unreadable Album (0o000) aborts `scan` before BEGIN IMMEDIATE with zero partial rows
    let locked_album = root.join("locked_album");
    fs::create_dir_all(&locked_album).unwrap();
    fs::write(locked_album.join("hidden.png"), minimal_png()).unwrap();
    fs::set_permissions(&locked_album, PermissionsExt::from_mode(0o000)).unwrap();
    let walk_fail = run_bin(
        &["--db", db_str, "--json", "scan", root.to_str().unwrap()],
        &[],
    );
    fs::set_permissions(&locked_album, PermissionsExt::from_mode(0o755)).unwrap();
    assert!(!walk_fail.status.success());
    let walk_err: Value = serde_json::from_slice(&walk_fail.stderr).unwrap();
    assert_eq!(walk_err["code"], "INTERNAL_ERROR");
    assert!(walk_err["error"].as_str().unwrap().contains("Walk error"));

    let conn = Connection::open(&db).unwrap();
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM Images", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        count, 1,
        "existing Catalog must remain untouched on walk failure"
    );
}

#[cfg(unix)]
#[test]
fn non_executable_0666_album_is_rejected_in_preflight_including_dry_run() {
    let (_tmp, db, root, item_id) = setup_scanned_catalog();
    let db_str = db.to_str().unwrap();
    let oplog_path = PathBuf::from(format!("{db_str}.oplog.jsonl"));
    let album_b = root.join("album_b");
    let id_str = item_id.to_string();

    // 0o666 has write bits set (so Permissions::readonly() == false), but lacks +x (X_OK).
    fs::set_permissions(&album_b, PermissionsExt::from_mode(0o666)).unwrap();
    let dry_move = run_bin(
        &[
            "--db",
            db_str,
            "--json",
            "move",
            "--to",
            "/album_b",
            "--dry-run",
            &id_str,
        ],
        &[],
    );
    let real_move = run_bin(
        &[
            "--db", db_str, "--json", "move", "--to", "/album_b", &id_str,
        ],
        &[],
    );
    let move_create_child = run_bin(
        &[
            "--db",
            db_str,
            "--json",
            "move",
            "--to",
            "/album_b/child",
            "--create-album",
            &id_str,
        ],
        &[],
    );
    let album_move = run_bin(
        &[
            "--db",
            db_str,
            "--json",
            "album",
            "move",
            "/album_a",
            "--to",
            "/album_b/moved",
        ],
        &[],
    );
    fs::set_permissions(&album_b, PermissionsExt::from_mode(0o755)).unwrap();

    for (label, out) in [
        ("move --dry-run", dry_move),
        ("move", real_move),
        ("move --create-album", move_create_child),
        ("album move", album_move),
    ] {
        assert!(
            !out.status.success(),
            "{label} must reject 0o666 destination dir in pre-flight"
        );
        let err_json: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(err_json["code"], "IO_ERROR", "{label} stderr={err_json}");
    }

    assert!(root.join("album_a/shot.png").is_file());
    assert!(!album_b.join("shot.png").exists());
    assert!(!oplog_path.exists());
}
