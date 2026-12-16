use std::collections::BTreeSet;
use std::io::Cursor;
use std::path::Path;
use std::process::Command;

use digikam_cli::error::CliError;
use digikam_cli::schema::{open_for_read, open_for_write};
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

fn sqlite_names(conn: &Connection, kind: &str) -> BTreeSet<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = ?1 AND name NOT LIKE 'sqlite_%'")
        .unwrap();
    stmt.query_map([kind], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

fn init_fresh_db(dir: &TempDir) -> std::path::PathBuf {
    let db = dir.path().join("digikam4.db");
    let db_str = db.to_str().unwrap();
    let (code, stdout, stderr) = run_cli(&["init", db_str, "--json"]);
    assert_eq!(code, 0, "init failed: stdout={stdout} stderr={stderr}");
    db
}

#[test]
fn init_creates_exact_v17_schema_triggers_settings_and_internal_tags() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("nested").join("digikam4.db");
    let db_str = db.to_str().unwrap();

    let (code, stdout, stderr) = run_cli(&["init", db_str, "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");

    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["schema_version"], 17);
    assert_eq!(report["schema_required_version"], 16);
    assert_eq!(report["unique_hash_version"], 3);
    assert_eq!(report["journal_mode"], "wal");
    assert_eq!(report["tables_created"], 20);
    assert_eq!(report["indexes_created"], 15);
    assert_eq!(report["triggers_created"], 7);

    let conn = Connection::open(&db).unwrap();
    let tables = sqlite_names(&conn, "table");
    let expected_tables: BTreeSet<String> = [
        "AlbumRoots",
        "Albums",
        "Images",
        "ImageInformation",
        "ImageMetadata",
        "VideoMetadata",
        "ImagePositions",
        "ImageComments",
        "ImageCopyright",
        "Tags",
        "TagsTree",
        "ImageTags",
        "ImageProperties",
        "Searches",
        "DownloadHistory",
        "Settings",
        "ImageHistory",
        "ImageRelations",
        "TagProperties",
        "ImageTagProperties",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(tables, expected_tables);

    let indexes = sqlite_names(&conn, "index");
    let expected_indexes: BTreeSet<String> = [
        "dir_index",
        "hash_index",
        "image_name_index",
        "image_status_index",
        "tag_index",
        "tag_id_index",
        "creationdate_index",
        "comments_imageid_index",
        "copyright_imageid_index",
        "uuid_index",
        "subject_relations_index",
        "object_relations_index",
        "tagproperties_index",
        "imgtagprop_img_tag_idx",
        "imgtagprop_prop_tag_img_idx",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(indexes, expected_indexes);

    let triggers = sqlite_names(&conn, "trigger");
    let expected_triggers: BTreeSet<String> = [
        "delete_albumroot",
        "delete_album",
        "delete_image",
        "delete_tag",
        "insert_tagstree",
        "delete_tagstree",
        "move_tagstree",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(triggers, expected_triggers);

    let get_setting = |k: &str| -> String {
        conn.query_row("SELECT value FROM Settings WHERE keyword = ?1", [k], |r| {
            r.get(0)
        })
        .unwrap()
    };
    assert_eq!(get_setting("DBVersion"), "17");
    assert_eq!(get_setting("DBVersionRequired"), "16");
    assert_eq!(get_setting("uniqueHashVersion"), "3");

    // Verify _Digikam_Internal_Tags_ and its 14 children exist with internalTag property and TagsTree entries.
    let root_id: i64 = conn
        .query_row(
            "SELECT id FROM Tags WHERE pid = 0 AND name = '_Digikam_Internal_Tags_'",
            [],
            |r| r.get(0),
        )
        .unwrap();

    let expected_children = [
        "Color Label None",
        "Color Label Red",
        "Color Label Orange",
        "Color Label Yellow",
        "Color Label Green",
        "Color Label Blue",
        "Color Label Magenta",
        "Color Label Gray",
        "Color Label Black",
        "Color Label White",
        "Pick Label None",
        "Pick Label Rejected",
        "Pick Label Pending",
        "Pick Label Accepted",
    ];
    for child in expected_children {
        let child_id: i64 = conn
            .query_row(
                "SELECT id FROM Tags WHERE pid = ?1 AND name = ?2",
                rusqlite::params![root_id, child],
                |r| r.get(0),
            )
            .unwrap_or_else(|e| panic!("missing internal tag {child}: {e}"));

        let prop_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM TagProperties WHERE tagid = ?1 AND property = 'internalTag'",
                [child_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(prop_count, 1, "missing internalTag property on {child}");

        let tree_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM TagsTree WHERE id = ?1 AND pid = ?2",
                rusqlite::params![child_id, root_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tree_count, 1, "TagsTree trigger failed for {child}");
    }
}

#[test]
fn init_refuses_overwrite_without_force_and_overwrites_with_force() {
    let tmp = TempDir::new().unwrap();
    let db = init_fresh_db(&tmp);
    let db_str = db.to_str().unwrap();

    // Insert marker data that should be wiped only when --force is passed.
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO Tags (pid, name) VALUES (0, 'TemporaryMarker')",
            [],
        )
        .unwrap();
    }

    let (code, _, stderr) = run_cli(&["init", db_str]);
    assert_ne!(code, 0, "expected refusal without --force");
    assert!(
        stderr.to_lowercase().contains("exists") || stderr.to_lowercase().contains("force"),
        "stderr={stderr}"
    );

    let (code, stdout, stderr) = run_cli(&["--force", "init", db_str, "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["overwritten"], true);

    let conn = Connection::open(&db).unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM Tags WHERE name = 'TemporaryMarker'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn sqlite_triggers_maintain_tagstree_and_cascade_deletes() {
    let tmp = TempDir::new().unwrap();
    let db = init_fresh_db(&tmp);
    let conn = Connection::open(&db).unwrap();

    // Test TagsTree insert, move, delete triggers
    conn.execute("INSERT INTO Tags (pid, name) VALUES (0, 'Places')", [])
        .unwrap();
    let places_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO Tags (pid, name) VALUES (?1, 'Japan')",
        [places_id],
    )
    .unwrap();
    let japan_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO Tags (pid, name) VALUES (?1, 'Tokyo')",
        [japan_id],
    )
    .unwrap();
    let tokyo_id = conn.last_insert_rowid();

    let has_ancestor = |id: i64, pid: i64| -> bool {
        conn.query_row(
            "SELECT COUNT(*) FROM TagsTree WHERE id = ?1 AND pid = ?2",
            rusqlite::params![id, pid],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
            == 1
    };
    assert!(has_ancestor(tokyo_id, japan_id));
    assert!(has_ancestor(tokyo_id, places_id));
    assert!(has_ancestor(tokyo_id, 0));

    // Move Tokyo directly under Places
    conn.execute(
        "UPDATE Tags SET pid = ?1 WHERE id = ?2",
        rusqlite::params![places_id, tokyo_id],
    )
    .unwrap();
    assert!(!has_ancestor(tokyo_id, japan_id));
    assert!(has_ancestor(tokyo_id, places_id));

    // Delete Places -> cascades to Japan & Tokyo
    conn.execute("DELETE FROM Tags WHERE id = ?1", [places_id])
        .unwrap();
    let remaining: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM Tags WHERE id IN (?1, ?2, ?3)",
            rusqlite::params![places_id, japan_id, tokyo_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 0);

    // Test delete_albumroot -> delete_album -> delete_image cascades
    conn.execute(
        "INSERT INTO AlbumRoots (label, status, type, identifier, specificPath, caseSensitivity) VALUES ('NAS', 0, 1, 'volumeid:?path=/tmp', '/photos', 1)",
        [],
    )
    .unwrap();
    let root_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO Albums (albumRoot, relativePath) VALUES (?1, '/2026')",
        [root_id],
    )
    .unwrap();
    let album_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO Images (album, name, status, category, fileSize, uniqueHash) VALUES (?1, 'a.jpg', 1, 1, 123, 'abc')",
        [album_id],
    )
    .unwrap();
    let img_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO ImageInformation (imageid, rating) VALUES (?1, 5)",
        [img_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO ImageMetadata (imageid, make) VALUES (?1, 'Fujifilm')",
        [img_id],
    )
    .unwrap();
    conn.execute("INSERT INTO Tags (pid, name) VALUES (0, 'KeepTag')", [])
        .unwrap();
    let keep_tag_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO ImageTags (imageid, tagid) VALUES (?1, ?2)",
        rusqlite::params![img_id, keep_tag_id],
    )
    .unwrap();
    conn.execute(
        "UPDATE Tags SET icon = ?1 WHERE id = ?2",
        rusqlite::params![img_id, keep_tag_id],
    )
    .unwrap();

    conn.execute("DELETE FROM AlbumRoots WHERE id = ?1", [root_id])
        .unwrap();

    for table in [
        "Albums",
        "Images",
        "ImageInformation",
        "ImageMetadata",
        "ImageTags",
    ] {
        let count: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0, "expected cascade delete in {table}");
    }
    let tag_icon: Option<i64> = conn
        .query_row("SELECT icon FROM Tags WHERE id = ?1", [keep_tag_id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(tag_icon, None, "delete_image trigger should null Tags.icon");
}

#[test]
fn schema_guard_blocks_writes_on_non_v17_unless_forced_while_doctor_warns() {
    let tmp = TempDir::new().unwrap();
    let db = init_fresh_db(&tmp);

    // Downgrade DBVersion to 18 (simulating newer digiKam)
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE Settings SET value = '18' WHERE keyword = 'DBVersion'",
            [],
        )
        .unwrap();
    }

    // Write guard rejects v18 without force
    let err = open_for_write(&db, false).unwrap_err();
    assert_eq!(err.exit_code(), 3, "unexpected err: {err}");

    // Write guard succeeds with force = true
    let (_conn, info) = open_for_write(&db, true).unwrap();
    assert_eq!(info.db_version, Some(18));
    assert!(!info.is_v17);

    // Read-only `doctor` warns on stderr and still reports
    let db_str = db.to_str().unwrap();
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "doctor"]);
    assert_eq!(
        code, 0,
        "doctor should report on v18 without failing: stderr={stderr}"
    );
    assert!(
        stderr.contains("18") && stderr.to_lowercase().contains("warning"),
        "expected warning about v18 on stderr, got: {stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["schema_version"], 18);
    assert_eq!(report["schema_ok"], false);
    assert_eq!(report["healthy"], false);
}

#[test]
fn schema_guard_handles_missing_settings_table_and_missing_catalog_file() {
    let tmp = TempDir::new().unwrap();

    // 1. Valid SQLite DB with no Settings table (not a digiKam Catalog)
    let empty_db = tmp.path().join("empty.db");
    {
        let conn = Connection::open(&empty_db).unwrap();
        conn.execute("CREATE TABLE Dummy (id INTEGER PRIMARY KEY)", [])
            .unwrap();
    }

    let mut warn_buf = Vec::new();
    let (_rconn, rinfo) = open_for_read(&empty_db, &mut warn_buf).unwrap();
    assert_eq!(rinfo.db_version, None);
    assert!(!rinfo.is_v17);
    let warn_text = String::from_utf8(warn_buf).unwrap();
    assert!(
        warn_text.contains("missing"),
        "expected missing DBVersion warning, got: {warn_text}"
    );

    let err = open_for_write(&empty_db, false).unwrap_err();
    assert!(
        matches!(err, CliError::SchemaMismatch { found: None, .. }),
        "expected SchemaMismatch(found: None), got: {err:?}"
    );
    assert_eq!(err.exit_code(), 3);

    let (_wconn, winfo) = open_for_write(&empty_db, true).unwrap();
    assert_eq!(winfo.db_version, None);
    assert!(!winfo.is_v17);

    // 2. Nonexistent Catalog path returns NotFound (exit code 4) and never creates an empty file
    let missing = tmp.path().join("does_not_exist.db");
    let mut sink = std::io::sink();
    let r_err = open_for_read(&missing, &mut sink).unwrap_err();
    assert!(
        matches!(r_err, CliError::NotFound(_)),
        "expected NotFound on open_for_read, got: {r_err:?}"
    );
    assert_eq!(r_err.exit_code(), 4);

    let w_err = open_for_write(&missing, true).unwrap_err();
    assert!(
        matches!(w_err, CliError::NotFound(_)),
        "expected NotFound on open_for_write, got: {w_err:?}"
    );
    assert_eq!(w_err.exit_code(), 4);
    assert!(
        !missing.exists(),
        "open_for_write must not create an empty DB file when Catalog is missing"
    );

    let missing_str = missing.to_str().unwrap();
    let (code, _out, _err) = run_cli(&["--db", missing_str, "doctor"]);
    assert_eq!(code, 4);
    let (code, _out, _err) = run_cli(&["--db", missing_str, "--force", "rate", "3", "1"]);
    assert_eq!(code, 4);
    assert!(!missing.exists());
}

#[test]
fn backup_produces_self_contained_snapshot_even_with_active_wal_frames() {
    let tmp = TempDir::new().unwrap();
    let db = init_fresh_db(&tmp);
    let db_str = db.to_str().unwrap();
    let backup_path = tmp.path().join("snapshot.db");
    let backup_str = backup_path.to_str().unwrap();

    // Hold an open connection with an uncheckpointed WAL write (`wal_autocheckpoint = 0`).
    let writer = Connection::open(&db).unwrap();
    writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    writer
        .execute("INSERT INTO Tags (pid, name) VALUES (0, 'InWalOnly')", [])
        .unwrap();

    let wal_file = Path::new(&format!("{db_str}-wal")).to_path_buf();
    assert!(
        wal_file.exists() && std::fs::metadata(&wal_file).unwrap().len() > 0,
        "expected active WAL frames before backup"
    );

    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "backup", backup_str]);
    assert_eq!(code, 0, "backup failed: stderr={stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["integrity_ok"], true);
    assert!(report["bytes"].as_u64().unwrap() > 0);

    // Copy snapshot to an isolated dir (without -wal/-shm) and verify the WAL-only row is present.
    let isolated = tmp.path().join("isolated.db");
    std::fs::copy(&backup_path, &isolated).unwrap();
    let snap = Connection::open(&isolated).unwrap();
    let integrity: String = snap
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let found: i64 = snap
        .query_row(
            "SELECT COUNT(*) FROM Tags WHERE name = 'InWalOnly'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(found, 1);

    // Refuses overwrite without --force, overwrites with --force.
    let (code, _, _) = run_cli(&["--db", db_str, "backup", backup_str]);
    assert_ne!(code, 0);
    let (code, _, stderr) = run_cli(&["--db", db_str, "--force", "backup", backup_str]);
    assert_eq!(code, 0, "stderr={stderr}");
}

#[test]
fn doctor_reports_orphans_broken_roots_duplicates_and_corruption() {
    let tmp = TempDir::new().unwrap();
    let db = init_fresh_db(&tmp);
    let db_str = db.to_str().unwrap();

    let existing_root = tmp.path().join("photos_ok");
    std::fs::create_dir_all(&existing_root).unwrap();
    let missing_root = tmp.path().join("photos_missing");

    {
        let conn = Connection::open(&db).unwrap();
        let ok_id = format!("volumeid:?path={}", existing_root.display());
        let bad_id = format!("networkshareid:?mountpath={}", missing_root.display());
        conn.execute(
            "INSERT INTO AlbumRoots (label, status, type, identifier, specificPath, caseSensitivity) VALUES ('OK', 0, 1, ?1, '/', 1)",
            [&ok_id],
        )
        .unwrap();
        let ok_root_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO AlbumRoots (label, status, type, identifier, specificPath, caseSensitivity) VALUES ('Missing', 0, 3, ?1, '/sub', 1)",
            [&bad_id],
        )
        .unwrap();

        // Valid album + two duplicate images
        conn.execute(
            "INSERT INTO Albums (albumRoot, relativePath) VALUES (?1, '/')",
            [ok_root_id],
        )
        .unwrap();
        let ok_album = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO Images (album, name, status, category, fileSize, uniqueHash) VALUES (?1, 'dup1.jpg', 1, 1, 500, 'deadbeef')",
            [ok_album],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO Images (album, name, status, category, fileSize, uniqueHash) VALUES (?1, 'dup2.jpg', 1, 1, 500, 'deadbeef')",
            [ok_album],
        )
        .unwrap();

        // Orphaned album, orphaned image, orphaned ImageTags, orphaned ImageInformation
        conn.execute(
            "INSERT INTO Albums (albumRoot, relativePath) VALUES (9999, '/orphan')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO Images (album, name, status, category, fileSize, uniqueHash) VALUES (8888, 'lost.jpg', 1, 1, 10, '1111')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ImageTags (imageid, tagid) VALUES (7777, 6666)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ImageInformation (imageid, rating) VALUES (7777, 4)",
            [],
        )
        .unwrap();
    }

    // Table mode
    let (code, stdout_table, stderr) = run_cli(&["--db", db_str, "doctor"]);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(
        stdout_table.contains("ISSUES FOUND"),
        "stdout={stdout_table}"
    );

    // JSON mode
    let (code, stdout_json, stderr) = run_cli(&["--db", db_str, "--json", "doctor"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let report: Value = serde_json::from_str(&stdout_json).unwrap();
    assert_eq!(report["healthy"], false);
    assert_eq!(report["integrity_ok"], true);
    assert_eq!(report["orphans"]["albums_without_root"], 1);
    assert_eq!(report["orphans"]["images_without_album"], 1);
    assert_eq!(report["orphans"]["image_tags_without_image"], 1);
    assert_eq!(report["orphans"]["image_tags_without_tag"], 1);
    assert_eq!(report["orphans"]["child_rows_without_image"], 1);
    assert_eq!(report["duplicates"]["duplicate_groups"], 1);
    assert_eq!(report["duplicates"]["duplicate_items"], 2);

    let roots = report["album_roots"].as_array().unwrap();
    assert_eq!(roots.len(), 2);
    assert_eq!(roots[0]["status"], "ok");
    assert_eq!(roots[1]["status"], "missing");

    // Corrupt file causes non-zero exit
    let corrupt = tmp.path().join("corrupt.db");
    std::fs::write(&corrupt, b"not a sqlite database at all").unwrap();
    let (code, _, _) = run_cli(&["--db", corrupt.to_str().unwrap(), "doctor"]);
    assert_ne!(code, 0);
}

#[test]
fn binary_entrypoint_end_to_end_round_trip() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let snap = tmp.path().join("snap.db");
    let bin = env!("CARGO_BIN_EXE_digikam-cli");

    let out = Command::new(bin)
        .args(["init", db.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = Command::new(bin)
        .env("DIGIKAM_DB", &db)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["healthy"], true);

    let out = Command::new(bin)
        .env("DIGIKAM_DB", &db)
        .args(["backup", snap.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(snap.exists());
}
