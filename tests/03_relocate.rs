use std::fs;
use std::io::Cursor;
use std::path::Path;

use rusqlite::Connection;
use serde_json::Value;
use tempfile::TempDir;

fn run_cli(args: &[&str]) -> (i32, String, String) {
    let mut full_args = vec!["digikam-cli"];
    full_args.extend_from_slice(args);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = digikam_cli::run(
        full_args,
        Cursor::new(Vec::<u8>::new()),
        &mut stdout,
        &mut stderr,
    );
    (
        code,
        String::from_utf8(stdout).expect("utf8 stdout"),
        String::from_utf8(stderr).expect("utf8 stderr"),
    )
}

fn init_fresh_db(dir: &TempDir) -> std::path::PathBuf {
    let db = dir.path().join("digikam4.db");
    let db_str = db.to_str().unwrap();
    let (code, stdout, stderr) = run_cli(&["init", db_str, "--json"]);
    assert_eq!(code, 0, "init failed: stdout={stdout} stderr={stderr}");
    db
}

fn seed_album_root_and_uncheckpointed_wal(db: &Path, root_path: &Path) -> i64 {
    let conn = Connection::open(db).unwrap();
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
        .unwrap();
    let ident = format!("volumeid:?path={}", root_path.display());
    conn.execute(
        "INSERT INTO AlbumRoots (label, status, type, identifier, specificPath, caseSensitivity)
         VALUES ('NAS', 0, 1, ?1, '/', 2)",
        [&ident],
    )
    .unwrap();
    let root_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO Albums (albumRoot, relativePath, date) VALUES (?1, '/2026', '2026-12-14')",
        [root_id],
    )
    .unwrap();
    let album_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO Images (album, name, status, category, fileSize, uniqueHash)
         VALUES (?1, 'wal_photo.jpg', 1, 1, 1234, 'abcdef0123456789abcdef0123456789')",
        [album_id],
    )
    .unwrap();
    // Keep WAL file non-empty by preventing auto-checkpoint on close via PRAGMA wal_autocheckpoint=0,
    // or verify before closing if needed; actually SQLite checkpoints on last close unless disabled,
    // so let's also hold a second read connection open ONLY if we want forced WAL persistence, OR
    // check that wal_checkpoint(TRUNCATE) works even when a second reader isn't blocking?
    // Wait: if a second connection is open on the same process, wal_checkpoint(TRUNCATE) would see busy=1
    // ONLY if an active read transaction is held. An idle Connection without an active txn does not block!
    root_id
}

#[test]
fn relocate_network_rewrites_album_root_and_truncates_wal() {
    let tmp = TempDir::new().unwrap();
    let db = init_fresh_db(&tmp);
    let db_str = db.to_str().unwrap();
    let nas_root = tmp.path().join("nas_photos");
    fs::create_dir_all(&nas_root).unwrap();

    let root_id = seed_album_root_and_uncheckpointed_wal(&db, &nas_root);

    // Keep an idle connection attached to WAL so closing `writer` leaves uncheckpointed frames in `-wal`
    // (an idle connection with no active transaction does not block `PRAGMA wal_checkpoint(TRUNCATE)`).
    let idle_conn = Connection::open(&db).unwrap();
    let _: i64 = idle_conn
        .query_row("SELECT COUNT(*) FROM Settings", [], |r| r.get(0))
        .unwrap();

    let writer = Connection::open(&db).unwrap();
    writer
        .execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
        .unwrap();
    writer
        .execute("INSERT INTO Tags (pid, name) VALUES (0, 'WalFrameTag')", [])
        .unwrap();
    drop(writer);

    let wal_path = tmp.path().join("digikam4.db-wal");
    let wal_size_before = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
    assert!(
        wal_size_before > 0,
        "expected uncommitted WAL frames before relocate, got {wal_size_before} bytes"
    );

    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "relocate",
        "--from",
        nas_root.to_str().unwrap(),
        "--to",
        "/Volumes/My Photos/",
        "--type",
        "network",
        "--case-sensitive",
        "false",
    ]);
    assert_eq!(code, 0, "relocate failed: stdout={stdout} stderr={stderr}");
    drop(idle_conn);

    // WAL must be truncated to 0 bytes (or removed) after relocate
    let wal_size_after = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
    assert_eq!(wal_size_after, 0, "expected WAL truncated after relocate");

    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["committed"], true);
    assert_eq!(report["changed_count"], 1);
    let op = &report["ops"][0];
    assert_eq!(op["op"], "relocate_root");
    assert_eq!(op["root_id"], root_id);
    assert_eq!(
        op["after"]["identifier"],
        "networkshareid:?mountpath=/Volumes/My%20Photos"
    );
    assert_eq!(op["after"]["specific_path"], "/");
    assert_eq!(op["after"]["root_type"], 3);
    assert_eq!(op["after"]["case_sensitivity"], 1);

    // Copying digikam4.db alone (without -wal/-shm) must preserve all WAL-written data and relocated root.
    let copied_dir = TempDir::new().unwrap();
    let copied_db = copied_dir.path().join("digikam4.db");
    fs::copy(&db, &copied_db).unwrap();

    let verify_conn = Connection::open(&copied_db).unwrap();
    let (ident, spec, rtype, case_sens): (String, String, i64, i64) = verify_conn
        .query_row(
            "SELECT identifier, specificPath, type, caseSensitivity FROM AlbumRoots WHERE id = ?1",
            [root_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(ident, "networkshareid:?mountpath=/Volumes/My%20Photos");
    assert_eq!(spec, "/");
    assert_eq!(rtype, 3);
    assert_eq!(case_sens, 1);

    let tag_count: i64 = verify_conn
        .query_row(
            "SELECT COUNT(*) FROM Tags WHERE name = 'WalFrameTag'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tag_count, 1);
}

#[test]
fn relocate_local_uuid_with_and_without_dtrash_fileuuid_and_case_sensitivity() {
    let tmp = TempDir::new().unwrap();
    let db = init_fresh_db(&tmp);
    let db_str = db.to_str().unwrap();
    let nas_root = tmp.path().join("nas");
    fs::create_dir_all(&nas_root).unwrap();

    let root_id = seed_album_root_and_uncheckpointed_wal(&db, &nas_root);
    let root_id_str = root_id.to_string();

    // Case A: target path does not exist on local machine (e.g. NAS preparing DB for desktop).
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "relocate",
        "--from",
        &root_id_str,
        "--to",
        "/Photos/2026",
        "--type",
        "local-uuid",
        "--uuid",
        "ABCD-1234",
        "--case-sensitive",
        "false",
    ]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    let conn = Connection::open(&db).unwrap();
    let (ident, spec, rtype, case_sens): (String, String, i64, i64) = conn
        .query_row(
            "SELECT identifier, specificPath, type, caseSensitivity FROM AlbumRoots WHERE id = ?1",
            [root_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(ident, "volumeid:?uuid=ABCD-1234");
    assert_eq!(spec, "/Photos/2026");
    assert_eq!(rtype, 1);
    assert_eq!(case_sens, 1); // CaseInsensitive = 1
    drop(conn);

    // Case B: target dir exists locally with .dtrash/digikam.uuid -> appends &fileuuid=...
    let local_root = tmp.path().join("mounted_drive");
    let dtrash = local_root.join(".dtrash");
    fs::create_dir_all(&dtrash).unwrap();
    let file_uuid = "11112222-3333-4444-5555-666677778888";
    fs::write(dtrash.join("digikam.uuid"), format!("{file_uuid}\n")).unwrap();

    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "relocate",
        "--from",
        "volumeid:?uuid=ABCD-1234",
        "--to",
        local_root.to_str().unwrap(),
        "--type",
        "local-uuid",
        "--uuid",
        "EFGH-5678",
        "--case-sensitive",
        "true",
    ]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    let conn = Connection::open(&db).unwrap();
    let (ident, spec, rtype, case_sens): (String, String, i64, i64) = conn
        .query_row(
            "SELECT identifier, specificPath, type, caseSensitivity FROM AlbumRoots WHERE id = ?1",
            [root_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        ident,
        format!("volumeid:?uuid=EFGH-5678&fileuuid={file_uuid}")
    );
    assert_eq!(spec, local_root.to_str().unwrap());
    assert_eq!(rtype, 1);
    assert_eq!(case_sens, 2); // CaseSensitive = 2
}

#[test]
fn relocate_local_path_percent_encodes_and_integrates_with_doctor_and_albums() {
    let tmp = TempDir::new().unwrap();
    let db = init_fresh_db(&tmp);
    let db_str = db.to_str().unwrap();
    let nas_root = tmp.path().join("nas_src");
    let local_dest = tmp.path().join("My Photos & Videos");
    fs::create_dir_all(&nas_root).unwrap();
    fs::create_dir_all(local_dest.join("2026")).unwrap();

    let root_id = seed_album_root_and_uncheckpointed_wal(&db, &nas_root);

    // First move to network share with spaces
    let (code, _, stderr) = run_cli(&[
        "--db",
        db_str,
        "relocate",
        "--from",
        nas_root.to_str().unwrap(),
        "--to",
        "/Volumes/Photo Share",
        "--type",
        "network",
    ]);
    assert_eq!(code, 0, "stderr={stderr}");

    // Now relocate from decoded network path to local-path with space & '&'
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "relocate",
        "--from",
        "/Volumes/Photo Share",
        "--to",
        local_dest.to_str().unwrap(),
        "--type",
        "local-path",
    ]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    let conn = Connection::open(&db).unwrap();
    let (ident, spec, rtype, case_sens): (String, String, i64, i64) = conn
        .query_row(
            "SELECT identifier, specificPath, type, caseSensitivity FROM AlbumRoots WHERE id = ?1",
            [root_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert!(
        ident.starts_with("volumeid:?path=") && ident.contains("My%20Photos%20%26%20Videos"),
        "ident={ident}"
    );
    assert_eq!(spec, "/");
    assert_eq!(rtype, 1);
    let expected_default_case = if cfg!(target_os = "macos") { 1 } else { 2 };
    assert_eq!(case_sens, expected_default_case);

    // doctor and albums must decode %20 and %26 back to the real path on disk
    let (code, doc_out, doc_err) = run_cli(&["--db", db_str, "--json", "doctor"]);
    assert_eq!(code, 0, "doctor stderr={doc_err}");
    let doc: Value = serde_json::from_str(&doc_out).unwrap();
    assert_eq!(doc["healthy"], true);
    assert_eq!(doc["album_roots"][0]["status"], "ok");
    assert_eq!(
        doc["album_roots"][0]["resolved_path"],
        local_dest.to_str().unwrap()
    );

    let (code, alb_out, alb_err) = run_cli(&["--db", db_str, "--json", "albums"]);
    assert_eq!(code, 0, "albums stderr={alb_err}");
    let alb: Value = serde_json::from_str(&alb_out).unwrap();
    assert_eq!(
        alb["collection_roots"][0]["resolved_path"],
        local_dest.to_str().unwrap()
    );
}

#[test]
fn relocate_dry_run_makes_zero_db_wal_or_oplog_changes_and_prints_table() {
    let tmp = TempDir::new().unwrap();
    let db = init_fresh_db(&tmp);
    let db_str = db.to_str().unwrap();
    let nas_root = tmp.path().join("nas");
    fs::create_dir_all(&nas_root).unwrap();
    let root_id = seed_album_root_and_uncheckpointed_wal(&db, &nas_root);

    let idle_conn = Connection::open(&db).unwrap();
    let _: i64 = idle_conn
        .query_row("SELECT COUNT(*) FROM Settings", [], |r| r.get(0))
        .unwrap();
    let writer = Connection::open(&db).unwrap();
    writer
        .execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
        .unwrap();
    writer
        .execute("INSERT INTO Tags (pid, name) VALUES (0, 'KeepInWal')", [])
        .unwrap();
    drop(writer);

    let wal_path = tmp.path().join("digikam4.db-wal");
    let wal_len_before = fs::metadata(&wal_path).unwrap().len();
    assert!(wal_len_before > 0);

    // Table mode --dry-run
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "relocate",
        "--from",
        nas_root.to_str().unwrap(),
        "--to",
        "/Volumes/photos",
        "--type",
        "network",
        "--case-sensitive",
        "false",
        "--dry-run",
    ]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("DRY-RUN"), "stdout={stdout}");
    assert!(
        stdout.contains(&format!("root #{root_id}")),
        "stdout={stdout}"
    );
    assert!(
        stdout.contains("networkshareid:?mountpath=/Volumes/photos"),
        "stdout={stdout}"
    );
    assert!(stdout.contains("type=3"), "stdout={stdout}");
    assert!(stdout.contains("case=1"), "stdout={stdout}");

    // WAL was NOT truncated, oplog was NOT created, DB row was NOT modified
    assert_eq!(fs::metadata(&wal_path).unwrap().len(), wal_len_before);
    let oplog_path = tmp.path().join("digikam4.db.oplog.jsonl");
    assert!(!oplog_path.exists());

    let (ident, rtype): (String, i64) = idle_conn
        .query_row(
            "SELECT identifier, type FROM AlbumRoots WHERE id = ?1",
            [root_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(ident, format!("volumeid:?path={}", nas_root.display()));
    assert_eq!(rtype, 1);
    drop(idle_conn);
}

#[test]
fn relocate_backup_oplog_history_and_undo_round_trip() {
    let tmp = TempDir::new().unwrap();
    let db = init_fresh_db(&tmp);
    let db_str = db.to_str().unwrap();
    let nas_root = tmp.path().join("nas");
    fs::create_dir_all(&nas_root).unwrap();
    let root_id = seed_album_root_and_uncheckpointed_wal(&db, &nas_root);

    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "relocate",
        "--from",
        nas_root.to_str().unwrap(),
        "--to",
        "/Volumes/photos",
        "--type",
        "network",
        "--case-sensitive",
        "false",
        "--backup",
    ]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    let backup_path = report["backup_path"].as_str().unwrap();
    assert!(Path::new(backup_path).exists());

    // Backup snapshot still has the pre-relocate AlbumRoots row
    let bak_conn = Connection::open(backup_path).unwrap();
    let bak_ident: String = bak_conn
        .query_row(
            "SELECT identifier FROM AlbumRoots WHERE id = ?1",
            [root_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bak_ident, format!("volumeid:?path={}", nas_root.display()));

    // history lists the relocate transaction
    let (code, hist_out, hist_err) = run_cli(&["--db", db_str, "--json", "history"]);
    assert_eq!(code, 0, "history stderr={hist_err}");
    let hist: Value = serde_json::from_str(&hist_out).unwrap();
    assert_eq!(hist.as_array().unwrap().len(), 1);
    assert!(hist[0]["command"].as_str().unwrap().starts_with("relocate"));

    // Re-running relocate with identical target is a no-op (no duplicate oplog entry)
    let (code, noop_out, noop_err) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "relocate",
        "--from",
        "/Volumes/photos",
        "--to",
        "/Volumes/photos",
        "--type",
        "network",
        "--case-sensitive",
        "false",
    ]);
    assert_eq!(code, 0, "noop stderr={noop_err}");
    let noop: Value = serde_json::from_str(&noop_out).unwrap();
    assert_eq!(noop["committed"], false);
    assert_eq!(noop["changed_count"], 0);

    // undo --last restores the original AlbumRoots row
    let (code, undo_out, undo_err) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo stderr={undo_err} out={undo_out}");

    let conn = Connection::open(&db).unwrap();
    let (ident, spec, rtype, case_sens): (String, String, i64, i64) = conn
        .query_row(
            "SELECT identifier, specificPath, type, caseSensitivity FROM AlbumRoots WHERE id = ?1",
            [root_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(ident, format!("volumeid:?path={}", nas_root.display()));
    assert_eq!(spec, "/");
    assert_eq!(rtype, 1);
    assert_eq!(case_sens, 2);
}

#[test]
fn relocate_rejects_unknown_from_missing_uuid_relative_to_and_non_v17_schema() {
    let tmp = TempDir::new().unwrap();
    let db = init_fresh_db(&tmp);
    let db_str = db.to_str().unwrap();
    let nas_root = tmp.path().join("nas");
    fs::create_dir_all(&nas_root).unwrap();
    seed_album_root_and_uncheckpointed_wal(&db, &nas_root);

    // Unknown --from path -> exit 4 (CONFLICT_OR_MISSING)
    let (code, _, stderr) = run_cli(&[
        "--db",
        db_str,
        "relocate",
        "--from",
        "/does/not/exist",
        "--to",
        "/Volumes/photos",
        "--type",
        "network",
    ]);
    assert_eq!(code, 4, "stderr={stderr}");

    // Unknown --from root ID -> exit 4
    let (code, _, stderr) = run_cli(&[
        "--db",
        db_str,
        "relocate",
        "--from",
        "999",
        "--to",
        "/Volumes/photos",
        "--type",
        "network",
    ]);
    assert_eq!(code, 4, "stderr={stderr}");

    // Missing --uuid for local-uuid -> exit 2 (USAGE_ERROR)
    let (code, _, stderr) = run_cli(&[
        "--db",
        db_str,
        "relocate",
        "--from",
        nas_root.to_str().unwrap(),
        "--to",
        "/photos",
        "--type",
        "local-uuid",
    ]);
    assert_eq!(code, 2, "stderr={stderr}");

    // --uuid combined with network -> exit 2
    let (code, _, stderr) = run_cli(&[
        "--db",
        db_str,
        "relocate",
        "--from",
        nas_root.to_str().unwrap(),
        "--to",
        "/Volumes/photos",
        "--type",
        "network",
        "--uuid",
        "ABCD",
    ]);
    assert_eq!(code, 2, "stderr={stderr}");

    // Relative --to -> exit 2
    let (code, _, stderr) = run_cli(&[
        "--db",
        db_str,
        "relocate",
        "--from",
        nas_root.to_str().unwrap(),
        "--to",
        "relative/photos",
        "--type",
        "local-path",
    ]);
    assert_eq!(code, 2, "stderr={stderr}");

    // Non-v17 schema guard -> exit 3 (SCHEMA_MISMATCH) without --force, succeeds with --force
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE Settings SET value = '18' WHERE keyword = 'DBVersion'",
            [],
        )
        .unwrap();
    }
    let (code, _, stderr) = run_cli(&[
        "--db",
        db_str,
        "relocate",
        "--from",
        nas_root.to_str().unwrap(),
        "--to",
        "/Volumes/photos",
        "--type",
        "network",
    ]);
    assert_eq!(code, 3, "stderr={stderr}");

    let (code, _, stderr) = run_cli(&[
        "--db",
        db_str,
        "--force",
        "relocate",
        "--from",
        nas_root.to_str().unwrap(),
        "--to",
        "/Volumes/photos",
        "--type",
        "network",
    ]);
    assert_eq!(code, 0, "stderr={stderr}");
}

#[test]
fn relocate_aborts_before_mutation_when_active_reader_blocks_wal_checkpoint() {
    let tmp = TempDir::new().unwrap();
    let db = init_fresh_db(&tmp);
    let db_str = db.to_str().unwrap();
    let nas_root = tmp.path().join("nas");
    fs::create_dir_all(&nas_root).unwrap();
    let root_id = seed_album_root_and_uncheckpointed_wal(&db, &nas_root);

    // Reader opens an active snapshot BEFORE new WAL writes occur, pinning the WAL tail.
    let reader = Connection::open(&db).unwrap();
    reader
        .execute_batch("BEGIN; SELECT COUNT(*) FROM AlbumRoots;")
        .unwrap();

    let writer = Connection::open(&db).unwrap();
    writer
        .execute_batch(
            "PRAGMA wal_autocheckpoint = 0; INSERT INTO Tags (pid, name) VALUES (0, 'PinnedWal');",
        )
        .unwrap();
    drop(writer);

    let (code, _, stderr) = run_cli(&[
        "--db",
        db_str,
        "relocate",
        "--from",
        nas_root.to_str().unwrap(),
        "--to",
        "/Volumes/photos",
        "--type",
        "network",
    ]);
    assert_eq!(code, 1, "expected busy error, stderr={stderr}");
    assert!(stderr.contains("busy"), "stderr={stderr}");

    // Neither AlbumRoots nor .oplog.jsonl was modified
    let ident: String = reader
        .query_row(
            "SELECT identifier FROM AlbumRoots WHERE id = ?1",
            [root_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ident, format!("volumeid:?path={}", nas_root.display()));
    assert!(!tmp.path().join("digikam4.db.oplog.jsonl").exists());
    drop(reader);
}
