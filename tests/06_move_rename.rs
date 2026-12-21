use std::io::Cursor;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::Value;
use tempfile::TempDir;

fn run_cli(args: &[&str]) -> (i32, String, String) {
    run_cli_with_stdin(args, "")
}

fn run_cli_with_stdin(args: &[&str], stdin_data: &str) -> (i32, String, String) {
    let mut full_args = vec!["digikam-cli"];
    full_args.extend_from_slice(args);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = digikam_cli::run(
        full_args,
        Cursor::new(stdin_data.as_bytes().to_vec()),
        &mut stdout,
        &mut stderr,
    );
    (
        code,
        String::from_utf8(stdout).expect("utf8 stdout"),
        String::from_utf8(stderr).expect("utf8 stderr"),
    )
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

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

fn setup_library() -> (TempDir, PathBuf, PathBuf, Vec<i64>) {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let root = tmp.path().join("photos");

    let (code, stdout, stderr) = run_cli(&["init", db.to_str().unwrap()]);
    assert_eq!(code, 0, "init failed: {stdout} {stderr}");

    for (rel, tag) in [
        ("2026/a.png", b"item-a".as_slice()),
        ("2026/b.png", b"item-b".as_slice()),
        ("2026/c.png", b"item-c".as_slice()),
    ] {
        let mut bytes = minimal_png();
        bytes.extend_from_slice(tag);
        write_file(&root.join(rel), &bytes);
    }
    std::fs::create_dir_all(root.join("archive")).unwrap();

    let db_str = db.to_str().unwrap();
    let (code, stdout, stderr) =
        run_cli(&["--db", db_str, "--json", "scan", root.to_str().unwrap()]);
    assert_eq!(code, 0, "scan failed: {stdout} {stderr}");

    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query"]);
    assert_eq!(code, 0, "query failed: {stdout} {stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(items.len(), 3);

    let id_for = |name: &str| -> i64 {
        items
            .iter()
            .find(|i| i["name"] == name)
            .unwrap_or_else(|| panic!("missing item {name}"))["id"]
            .as_i64()
            .unwrap()
    };
    let ids = vec![id_for("a.png"), id_for("b.png"), id_for("c.png")];
    (tmp, db, root, ids)
}

#[test]
fn move_to_existing_and_created_trash_album_with_dry_run_and_undo() {
    let (_tmp, db, root, ids) = setup_library();
    let db_str = db.to_str().unwrap();
    let id1 = ids[0].to_string();
    let id2 = ids[1].to_string();
    let oplog = PathBuf::from(format!("{db_str}.oplog.jsonl"));

    // 1. --dry-run previews move without touching disk, DB, or oplog (even with --create-album)
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "move",
        "--to",
        "/Trash",
        "--create-album",
        "--dry-run",
        &id1,
        &id2,
    ]);
    assert_eq!(code, 0, "move --dry-run failed: {stderr}");
    let dry: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["committed"], false);
    assert_eq!(dry["changed_count"], 2);
    assert!(
        !root.join("Trash").exists(),
        "dry-run must not create Trash dir"
    );
    assert!(root.join("2026/a.png").exists());
    assert!(root.join("2026/b.png").exists());
    assert!(!oplog.exists());

    // 2. Commit move to /Trash with --create-album and --backup
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "move",
        "--to",
        "/Trash",
        "--create-album",
        "--backup",
        &id1,
        &id2,
    ]);
    assert_eq!(code, 0, "move to /Trash failed: {stderr}");
    let res: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(res["committed"], true);
    assert_eq!(res["changed_count"], 2);
    assert!(res["backup_path"].as_str().is_some());
    assert!(oplog.exists());

    // Verify files moved on disk
    assert!(!root.join("2026/a.png").exists());
    assert!(!root.join("2026/b.png").exists());
    assert!(root.join("Trash/a.png").is_file());
    assert!(root.join("Trash/b.png").is_file());
    assert!(root.join("2026/c.png").is_file());

    // Verify DB reflects /Trash album
    let (code, qout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--album", "/Trash"]);
    assert_eq!(code, 0, "query /Trash failed: {stderr}");
    let trashed: Vec<Value> = serde_json::from_str(&qout).unwrap();
    assert_eq!(trashed.len(), 2);

    // 3. undo --last moves both items back out of Trash/ onto 2026/ and restores DB
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo --last failed: {stderr}");
    let undo_res: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(undo_res["committed"], true);
    assert_eq!(undo_res["changed_count"], 2);

    assert!(root.join("2026/a.png").is_file());
    assert!(root.join("2026/b.png").is_file());
    assert!(!root.join("Trash/a.png").exists());
    assert!(!root.join("Trash/b.png").exists());

    let conn = Connection::open(&db).unwrap();
    let album_rel: String = conn
        .query_row(
            "SELECT a.relativePath FROM Images i JOIN Albums a ON a.id = i.album WHERE i.id = ?1",
            [ids[0]],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(album_rel, "/2026");
}

#[test]
fn move_ids_from_stdin_manifest_and_paired_xmp_sidecars() {
    let (tmp, db, root, ids) = setup_library();
    let db_str = db.to_str().unwrap();

    // Attach <file>.xmp to a.png and <base>.xmp to b.png
    let sc_a = root.join("2026/a.png.xmp");
    let sc_b = root.join("2026/b.xmp");
    write_file(&sc_a, b"<xmp>sidecar-a</xmp>");
    write_file(&sc_b, b"<xmp>sidecar-b</xmp>");

    // 0b. Table --dry-run formats MoveItem with sidecars cleanly
    let (code, table_dry, stderr) = run_cli(&[
        "--db",
        db_str,
        "move",
        "--to",
        "/2026/picked",
        "--create-album",
        "--dry-run",
        &ids[0].to_string(),
    ]);
    assert_eq!(code, 0, "table move --dry-run failed: {stderr}");
    assert!(table_dry.contains("move:"), "table_dry={table_dry}");
    assert!(
        table_dry.contains("(+1 sidecar(s))"),
        "expected sidecar count in table_dry={table_dry}"
    );

    // 1. move --ids-from-stdin with --to and --create-album
    let stdin_ids = format!("{}\n", ids[0]);
    let (code, stdout, stderr) = run_cli_with_stdin(
        &[
            "--db",
            db_str,
            "--json",
            "move",
            "--to",
            "/2026/picked",
            "--create-album",
            "--ids-from-stdin",
        ],
        &stdin_ids,
    );
    assert_eq!(code, 0, "move --ids-from-stdin failed: {stderr}");
    let res1: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(res1["committed"], true);
    assert_eq!(res1["ops"][0]["sidecars"].as_array().unwrap().len(), 1);
    assert!(!sc_a.exists());
    assert!(root.join("2026/picked/a.png").is_file());
    assert!(root.join("2026/picked/a.png.xmp").is_file());

    // 2. move --manifest - (multi-destination JSON manifest via stdin)
    let manifest_stdin = serde_json::json!([
        {"id": ids[0], "album": "/archive"},
        {"id": ids[1], "album": "/Trash"}
    ])
    .to_string();
    let (code, stdout, stderr) = run_cli_with_stdin(
        &[
            "--db",
            db_str,
            "--json",
            "move",
            "--manifest",
            "-",
            "--create-album",
        ],
        &manifest_stdin,
    );
    assert_eq!(code, 0, "move --manifest - failed: {stderr}");
    let res2: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(res2["committed"], true);
    assert_eq!(res2["changed_count"], 2);

    assert!(root.join("archive/a.png").is_file());
    assert!(root.join("archive/a.png.xmp").is_file());
    assert!(!root.join("2026/picked/a.png").exists());
    assert!(!root.join("2026/picked/a.png.xmp").exists());

    assert!(root.join("Trash/b.png").is_file());
    assert!(root.join("Trash/b.xmp").is_file());
    assert!(!sc_b.exists());

    // 3. undo --last restores both media and both sidecar conventions
    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo manifest move failed: {stderr}");
    assert!(root.join("2026/picked/a.png").is_file());
    assert!(root.join("2026/picked/a.png.xmp").is_file());
    assert!(root.join("2026/b.png").is_file());
    assert!(sc_b.is_file());
    assert!(!root.join("archive/a.png").exists());
    assert!(!root.join("Trash/b.png").exists());

    // 4. move --manifest <file> reading manifest from disk
    let manifest_file = tmp.path().join("move_manifest.json");
    write_file(
        &manifest_file,
        serde_json::json!([
            {"id": ids[2], "album": "/archive"}
        ])
        .to_string()
        .as_bytes(),
    );
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "move",
        "--manifest",
        manifest_file.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "move --manifest <file> failed: {stderr}");
    let res3: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(res3["changed_count"], 1);
    assert!(root.join("archive/c.png").is_file());
}

#[test]
fn rename_single_and_manifest_chained_and_cyclic_with_sidecars_and_undo() {
    let (tmp, db, root, ids) = setup_library();
    let db_str = db.to_str().unwrap();
    let id1_str = ids[0].to_string();

    let sc_a = root.join("2026/a.png.xmp");
    let sc_b = root.join("2026/b.xmp");
    write_file(&sc_a, b"<xmp>sidecar-a</xmp>");
    write_file(&sc_b, b"<xmp>sidecar-b</xmp>");

    // 1. Single rename --dry-run
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "rename",
        &id1_str,
        "a_renamed.png",
        "--dry-run",
    ]);
    assert_eq!(code, 0, "rename --dry-run failed: {stderr}");
    let dry: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["committed"], false);
    assert_eq!(dry["changed_count"], 1);
    assert!(root.join("2026/a.png").is_file());
    assert!(sc_a.is_file());

    // 1b. Table --dry-run on item without sidecar formats RenameItem cleanly
    let (code, table_dry, stderr) = run_cli(&[
        "--db",
        db_str,
        "rename",
        &ids[2].to_string(),
        "c_renamed.png",
        "--dry-run",
    ]);
    assert_eq!(code, 0, "table rename --dry-run failed: {stderr}");
    assert!(table_dry.contains("rename:"), "table_dry={table_dry}");
    assert!(table_dry.contains("c_renamed.png"), "table_dry={table_dry}");
    assert!(
        !table_dry.contains("sidecar(s)"),
        "unexpected sidecar count in table_dry={table_dry}"
    );

    // 2. Single rename commit + undo
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "rename",
        &id1_str,
        "a_renamed.png",
    ]);
    assert_eq!(code, 0, "rename commit failed: {stderr}");
    let res1: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(res1["committed"], true);
    assert!(!root.join("2026/a.png").exists());
    assert!(!sc_a.exists());
    assert!(root.join("2026/a_renamed.png").is_file());
    assert!(root.join("2026/a_renamed.png.xmp").is_file());

    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo single rename failed: {stderr}");
    assert!(root.join("2026/a.png").is_file());
    assert!(sc_a.is_file());
    assert!(!root.join("2026/a_renamed.png").exists());

    // 3. Chained rename via --manifest - (a.png -> b.png, b.png -> d.png)
    let chained_manifest = serde_json::json!([
        {"id": ids[0], "name": "b.png"},
        {"id": ids[1], "name": "d.png"}
    ])
    .to_string();
    let (code, stdout, stderr) = run_cli_with_stdin(
        &["--db", db_str, "--json", "rename", "--manifest", "-"],
        &chained_manifest,
    );
    assert_eq!(code, 0, "chained rename failed: {stderr}");
    let chained_res: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(chained_res["committed"], true);
    assert_eq!(chained_res["changed_count"], 2);

    assert!(!root.join("2026/a.png").exists());
    assert!(std::fs::read(root.join("2026/b.png"))
        .unwrap()
        .ends_with(b"item-a"));
    assert_eq!(
        std::fs::read(root.join("2026/b.png.xmp")).unwrap(),
        b"<xmp>sidecar-a</xmp>"
    );
    assert!(std::fs::read(root.join("2026/d.png"))
        .unwrap()
        .ends_with(b"item-b"));
    assert_eq!(
        std::fs::read(root.join("2026/d.xmp")).unwrap(),
        b"<xmp>sidecar-b</xmp>"
    );

    // Undo chained rename restores exact original names and contents
    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo chained rename failed: {stderr}");
    assert!(std::fs::read(root.join("2026/a.png"))
        .unwrap()
        .ends_with(b"item-a"));
    assert_eq!(
        std::fs::read(root.join("2026/a.png.xmp")).unwrap(),
        b"<xmp>sidecar-a</xmp>"
    );
    assert!(std::fs::read(root.join("2026/b.png"))
        .unwrap()
        .ends_with(b"item-b"));
    assert_eq!(
        std::fs::read(root.join("2026/b.xmp")).unwrap(),
        b"<xmp>sidecar-b</xmp>"
    );
    assert!(!root.join("2026/d.png").exists());
    assert!(!root.join("2026/d.xmp").exists());

    // 4. Cyclic swap via --manifest <file> (a.png <-> b.png)
    let swap_file = tmp.path().join("swap_manifest.json");
    write_file(
        &swap_file,
        serde_json::json!([
            {"id": ids[0], "name": "b.png"},
            {"id": ids[1], "name": "a.png"}
        ])
        .to_string()
        .as_bytes(),
    );
    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "rename",
        "--manifest",
        swap_file.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "cyclic swap rename failed: {stderr}");
    assert!(std::fs::read(root.join("2026/b.png"))
        .unwrap()
        .ends_with(b"item-a"));
    assert_eq!(
        std::fs::read(root.join("2026/b.png.xmp")).unwrap(),
        b"<xmp>sidecar-a</xmp>"
    );
    assert!(std::fs::read(root.join("2026/a.png"))
        .unwrap()
        .ends_with(b"item-b"));
    assert_eq!(
        std::fs::read(root.join("2026/a.xmp")).unwrap(),
        b"<xmp>sidecar-b</xmp>"
    );

    // Undo cyclic swap restores originals
    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo cyclic swap failed: {stderr}");
    assert!(std::fs::read(root.join("2026/a.png"))
        .unwrap()
        .ends_with(b"item-a"));
    assert!(std::fs::read(root.join("2026/b.png"))
        .unwrap()
        .ends_with(b"item-b"));
}

#[test]
fn preflight_rejects_collisions_missing_sources_traversal_schema_and_no_delete_cmd() {
    let (_tmp, db, root, ids) = setup_library();
    let db_str = db.to_str().unwrap();
    let id1 = ids[0].to_string();
    let id2 = ids[1].to_string();

    // 0. Ensure no `delete` subcommand exists anywhere in CLI
    let (code, _out, err) = run_cli(&["--db", db_str, "delete", &id1]);
    assert_eq!(code, 2, "delete subcommand must not exist: {err}");

    // 1. Path traversal / invalid filenames rejected (exit code 2)
    for bad_album in [
        "../escape",
        "/2026/../secret",
        "/2026//sub",
        "/2026/.",
        "/2026\nfoo",
        "a\\b",
        "",
    ] {
        let (code, _out, _err) = run_cli(&["--db", db_str, "move", "--to", bad_album, &id1]);
        assert_eq!(code, 2, "expected usage error for album '{bad_album}'");
    }
    for bad_name in [
        "../evil.png",
        "sub/evil.png",
        "a\\b.png",
        "bad\nname.png",
        ".",
        "..",
        "",
    ] {
        let (code, _out, _err) = run_cli(&["--db", db_str, "rename", &id1, bad_name]);
        assert_eq!(code, 2, "expected usage error for filename '{bad_name}'");
    }

    // 1b. Missing manifest file returns NotFound (exit code 4), not generic IO error (1)
    let missing_manifest = root.join("does_not_exist_manifest.json");
    let missing_str = missing_manifest.to_str().unwrap();
    let (code, _out, _err) = run_cli(&["--db", db_str, "move", "--manifest", missing_str]);
    assert_eq!(code, 4, "missing move manifest must return NotFound (4)");
    let (code, _out, _err) = run_cli(&["--db", db_str, "rename", "--manifest", missing_str]);
    assert_eq!(code, 4, "missing rename manifest must return NotFound (4)");

    // 1c. Renaming an Item with a paired <base>.xmp sidecar to a .xmp filename fails Usage (2)
    write_file(&root.join("2026/b.xmp"), b"<xmp>b</xmp>");
    let (code, _out, err) = run_cli(&["--db", db_str, "rename", &id2, "collision.xmp"]);
    assert_eq!(
        code, 2,
        "rename colliding with paired <base>.xmp sidecar must fail with Usage (2): {err}"
    );
    std::fs::remove_file(root.join("2026/b.xmp")).unwrap();

    // 2. Missing destination album without --create-album rejected (exit code 4)
    let (code, _out, _err) = run_cli(&["--db", db_str, "move", "--to", "/NewAlbum", &id1]);
    assert_eq!(code, 4);
    assert!(root.join("2026/a.png").is_file());

    // 3. Batch destination collision (two items renamed to same name) rejected before touching disk
    let dup_manifest = serde_json::json!([
        {"id": ids[0], "name": "same.png"},
        {"id": ids[1], "name": "same.png"}
    ])
    .to_string();
    let (code, _out, _err) = run_cli_with_stdin(
        &["--db", db_str, "rename", "--manifest", "-"],
        &dup_manifest,
    );
    assert_eq!(code, 4);
    assert!(root.join("2026/a.png").is_file());
    assert!(root.join("2026/b.png").is_file());

    // 4. Destination file collision on disk leaves first item untouched too
    write_file(&root.join("archive/b.png"), b"untracked-conflict");
    let (code, _out, _err) = run_cli(&["--db", db_str, "move", "--to", "/archive", &id1, &id2]);
    assert_eq!(code, 4);
    assert!(
        root.join("2026/a.png").is_file(),
        "a.png must not move on batch collision"
    );
    assert!(root.join("2026/b.png").is_file());
    std::fs::remove_file(root.join("archive/b.png")).unwrap();

    // 5. Destination sidecar collision on disk rejects move cleanly
    write_file(&root.join("2026/a.png.xmp"), b"<xmp>a</xmp>");
    write_file(&root.join("archive/a.png.xmp"), b"<xmp>existing</xmp>");
    let (code, _out, _err) = run_cli(&["--db", db_str, "move", "--to", "/archive", &id1]);
    assert_eq!(code, 4);
    assert!(root.join("2026/a.png").is_file());
    assert!(root.join("2026/a.png.xmp").is_file());
    std::fs::remove_file(root.join("archive/a.png.xmp")).unwrap();

    // 6. Missing source file on disk rejected pre-flight
    std::fs::remove_file(root.join("2026/c.png")).unwrap();
    let id3 = ids[2].to_string();
    let (code, _out, _err) = run_cli(&["--db", db_str, "move", "--to", "/archive", &id1, &id3]);
    assert_eq!(code, 4);
    assert!(root.join("2026/a.png").is_file());

    // 7. Strict schema v17 guard blocks move and rename unless --force
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE Settings SET value = '18' WHERE keyword = 'DBVersion'",
            [],
        )
        .unwrap();
    }
    let (code, _out, _err) = run_cli(&["--db", db_str, "move", "--to", "/archive", &id1]);
    assert_eq!(code, 3);
    assert!(root.join("2026/a.png").is_file());

    let (code, _out, _err) = run_cli(&["--db", db_str, "rename", &id1, "forced.png"]);
    assert_eq!(code, 3);
    assert!(root.join("2026/a.png").is_file());

    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--force",
        "--json",
        "rename",
        &id1,
        "forced.png",
    ]);
    assert_eq!(code, 0, "rename --force failed: {stderr}");
    assert!(root.join("2026/forced.png").is_file());
    assert!(root.join("2026/forced.png.xmp").is_file());
}

#[cfg(unix)]
#[test]
fn mid_batch_os_and_sqlite_failures_trigger_compensating_disk_rollback() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let root = tmp.path().join("photos");
    let db_str = db.to_str().unwrap();

    let (code, _out, stderr) = run_cli(&["init", db_str]);
    assert_eq!(code, 0, "init failed: {stderr}");

    let mut b1 = minimal_png();
    b1.extend_from_slice(b"first");
    write_file(&root.join("dir1/one.png"), &b1);
    write_file(&root.join("dir1/one.png.xmp"), b"<xmp>one</xmp>");

    let mut b2 = minimal_png();
    b2.extend_from_slice(b"second");
    write_file(&root.join("dir2/two.png"), &b2);

    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "scan", root.to_str().unwrap()]);
    assert_eq!(code, 0, "scan failed: {stderr}");

    let (code, qout, stderr) = run_cli(&["--db", db_str, "--json", "query"]);
    assert_eq!(code, 0, "query failed: {stderr}");
    let items: Vec<Value> = serde_json::from_str(&qout).unwrap();
    let id1 = items.iter().find(|i| i["name"] == "one.png").unwrap()["id"]
        .as_i64()
        .unwrap();
    let id2 = items.iter().find(|i| i["name"] == "two.png").unwrap()["id"]
        .as_i64()
        .unwrap();

    // 1. Pre-flight catches read-only source directory (0o555) and destination directory
    //    before touching any file on disk (even for writable item1 in dir1/)
    let dir2 = root.join("dir2");
    std::fs::set_permissions(&dir2, std::fs::Permissions::from_mode(0o555)).unwrap();

    let (code, _out, _err) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "move",
        "--to",
        "/Trash",
        "--create-album",
        &id1.to_string(),
        &id2.to_string(),
    ]);
    std::fs::set_permissions(&dir2, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_ne!(code, 0, "pre-flight must reject read-only source dir");

    assert!(
        root.join("dir1/one.png").is_file(),
        "one.png must stay untouched"
    );
    assert!(root.join("dir1/one.png.xmp").is_file());
    assert!(root.join("dir2/two.png").is_file());
    assert!(!root.join("Trash").exists());

    // Read-only destination directory also rejected at pre-flight
    let ro_dest = root.join("ro_dest");
    std::fs::create_dir_all(&ro_dest).unwrap();
    let (code, _out, stderr) = run_cli(&["--db", db_str, "scan", root.to_str().unwrap()]);
    assert_eq!(code, 0, "rescan failed: {stderr}");
    std::fs::set_permissions(&ro_dest, std::fs::Permissions::from_mode(0o555)).unwrap();
    let (code, _out, _err) =
        run_cli(&["--db", db_str, "move", "--to", "/ro_dest", &id1.to_string()]);
    std::fs::set_permissions(&ro_dest, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_ne!(code, 0, "pre-flight must reject read-only dest dir");
    assert!(root.join("dir1/one.png").is_file());

    let (code, hout, stderr) = run_cli(&["--db", db_str, "--json", "history"]);
    assert_eq!(code, 0, "history failed: {stderr}");
    let hist: Vec<Value> = serde_json::from_str(&hout).unwrap();
    assert!(
        hist.is_empty(),
        "aborted batches must not record journal entries"
    );

    // 2. SQLite BEGIN IMMEDIATE failure after disk moves: chmod 0o444 on digikam4.db
    //    so disk moves to /NewDest succeed, then SQLite commit fails -> must roll back disk!
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o444)).unwrap();
    let (code, _out, _err) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "move",
        "--to",
        "/NewDest",
        "--create-album",
        &id1.to_string(),
        &id2.to_string(),
    ]);
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_ne!(code, 0, "move should fail when digikam4.db is read-only");

    assert!(root.join("dir1/one.png").is_file());
    assert!(root.join("dir1/one.png.xmp").is_file());
    assert!(root.join("dir2/two.png").is_file());
    assert!(!root.join("NewDest").exists());

    // DB rows unchanged
    let conn = Connection::open(&db).unwrap();
    let a1: String = conn
        .query_row(
            "SELECT a.relativePath FROM Images i JOIN Albums a ON a.id = i.album WHERE i.id = ?1",
            [id1],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(a1, "/dir1");
}

#[test]
fn out_of_order_undo_is_blocked_when_item_moved_in_later_transaction() {
    let (_tmp, db, root, ids) = setup_library();
    let db_str = db.to_str().unwrap();
    let id1 = ids[0].to_string();
    let id2 = ids[1].to_string();

    // tx1: move a.png (id1) -> /archive/a.png
    let (code, stdout, stderr) =
        run_cli(&["--db", db_str, "--json", "move", "--to", "/archive", &id1]);
    assert_eq!(code, 0, "tx1 move failed: {stderr}");
    let tx1_id = serde_json::from_str::<Value>(&stdout).unwrap()["tx_id"]
        .as_str()
        .unwrap()
        .to_string();

    // tx2: move a.png (id1) -> /Trash/a.png, and rename b.png (id2) -> /archive/a.png
    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "move",
        "--to",
        "/Trash",
        "--create-album",
        &id1,
    ]);
    assert_eq!(code, 0, "tx2 move failed: {stderr}");
    let (code, _out, stderr) =
        run_cli(&["--db", db_str, "--json", "move", "--to", "/archive", &id2]);
    assert_eq!(code, 0, "tx3 move id2 failed: {stderr}");
    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "rename", &id2, "a.png"]);
    assert_eq!(code, 0, "tx4 rename id2 -> a.png failed: {stderr}");

    // Out-of-order `undo <tx1_id>` must refuse instead of moving id2's /archive/a.png!
    let (code, _out, err) = run_cli(&["--db", db_str, "--json", "undo", &tx1_id]);
    assert_eq!(code, 2, "expected usage block for out-of-order undo: {err}");
    assert!(root.join("Trash/a.png").is_file());
    assert!(std::fs::read(root.join("Trash/a.png"))
        .unwrap()
        .ends_with(b"item-a"));
    assert!(root.join("archive/a.png").is_file());
    assert!(std::fs::read(root.join("archive/a.png"))
        .unwrap()
        .ends_with(b"item-b"));
}

#[test]
fn shared_and_colliding_sidecars_created_albums_and_out_of_order_rename_undo() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let root = tmp.path().join("photos");
    let db_str = db.to_str().unwrap();

    let (code, _out, stderr) = run_cli(&["init", db_str]);
    assert_eq!(code, 0, "init failed: {stderr}");

    let mut b_png = minimal_png();
    b_png.extend_from_slice(b"shot-png");
    let mut b_jpg = minimal_png();
    b_jpg.extend_from_slice(b"shot-jpg");
    let mut b_other = minimal_png();
    b_other.extend_from_slice(b"other");

    write_file(&root.join("2026/shot.png"), &b_png);
    write_file(&root.join("2026/shot.jpg"), &b_jpg);
    write_file(&root.join("2026/shot.xmp"), b"<xmp>shared</xmp>");
    write_file(&root.join("2026/other.png"), &b_other);
    write_file(&root.join("2026/other.xmp"), b"<xmp>other</xmp>");
    std::fs::create_dir_all(root.join("archive")).unwrap();

    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "scan", root.to_str().unwrap()]);
    assert_eq!(code, 0, "scan failed: {stderr}");

    let (code, qout, stderr) = run_cli(&["--db", db_str, "--json", "query"]);
    assert_eq!(code, 0, "query failed: {stderr}");
    let items: Vec<Value> = serde_json::from_str(&qout).unwrap();
    let id_for = |name: &str| -> i64 {
        items.iter().find(|i| i["name"] == name).unwrap()["id"]
            .as_i64()
            .unwrap()
    };
    let id_png = id_for("shot.png");
    let id_jpg = id_for("shot.jpg");
    let id_other = id_for("other.png");

    // 1. Moving RAW+JPEG pair sharing shot.xmp to DIFFERENT albums is rejected at pre-flight (4)
    let split_manifest = serde_json::json!([
        {"id": id_png, "album": "/archive"},
        {"id": id_jpg, "album": "/Trash"}
    ])
    .to_string();
    let (code, _out, err) = run_cli_with_stdin(
        &[
            "--db",
            db_str,
            "--json",
            "move",
            "--manifest",
            "-",
            "--create-album",
        ],
        &split_manifest,
    );
    assert_eq!(code, 4, "splitting shared sidecar must fail (4): {err}");
    assert!(root.join("2026/shot.png").is_file());
    assert!(root.join("2026/shot.jpg").is_file());
    assert!(root.join("2026/shot.xmp").is_file());

    // 2. Moving both to the SAME existing album /archive succeeds, deduplicates shot.xmp,
    //    and reports NO created_albums for an already-existing directory.
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "move",
        "--to",
        "/archive",
        &id_png.to_string(),
        &id_jpg.to_string(),
    ]);
    assert_eq!(code, 0, "move pair to existing /archive failed: {stderr}");
    let res_existing: Value = serde_json::from_str(&stdout).unwrap();
    assert!(
        res_existing.get("created_albums").is_none(),
        "existing /archive must not appear in created_albums: {res_existing}"
    );
    assert!(root.join("archive/shot.png").is_file());
    assert!(root.join("archive/shot.jpg").is_file());
    assert!(root.join("archive/shot.xmp").is_file());

    // 3. Moving other.png to a NEW album with --create-album populates created_albums
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "move",
        "--to",
        "/FreshAlbum",
        "--create-album",
        &id_other.to_string(),
    ]);
    assert_eq!(code, 0, "move to /FreshAlbum failed: {stderr}");
    let res_new: Value = serde_json::from_str(&stdout).unwrap();
    let created = res_new["created_albums"].as_array().unwrap();
    assert_eq!(created.len(), 1, "res_new={res_new}");
    assert!(root.join("FreshAlbum/other.png").is_file());
    assert!(root.join("FreshAlbum/other.xmp").is_file());

    // Move other.png into /archive too, then verify two distinct sidecars targeting the same dst collide (4)
    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "move",
        "--to",
        "/archive",
        &id_other.to_string(),
    ]);
    assert_eq!(code, 0, "move other.png to /archive failed: {stderr}");
    let sc_collide_manifest = serde_json::json!([
        {"id": id_png, "name": "merged.png"},
        {"id": id_other, "name": "merged.jpg"}
    ])
    .to_string();
    let (code, _out, err) = run_cli_with_stdin(
        &["--db", db_str, "--json", "rename", "--manifest", "-"],
        &sc_collide_manifest,
    );
    assert_eq!(
        code, 4,
        "multiple sidecars targeting merged.xmp must collide (4): {err}"
    );
    assert_eq!(
        std::fs::read(root.join("archive/shot.xmp")).unwrap(),
        b"<xmp>shared</xmp>"
    );
    assert_eq!(
        std::fs::read(root.join("archive/other.xmp")).unwrap(),
        b"<xmp>other</xmp>"
    );

    // 4. Out-of-order undo of RenameItem blocked when moved to another album OR renamed again
    let (code, r1_out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "rename",
        &id_other.to_string(),
        "other_v1.png",
    ]);
    assert_eq!(code, 0, "rename tx1 failed: {stderr}");
    let ren_tx1 = serde_json::from_str::<Value>(&r1_out).unwrap()["tx_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Subsequent move to /FreshAlbum (same name, different album) blocks undo of ren_tx1
    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "move",
        "--to",
        "/FreshAlbum",
        &id_other.to_string(),
    ]);
    assert_eq!(code, 0, "move after rename failed: {stderr}");
    let (code, _out, err) = run_cli(&["--db", db_str, "undo", &ren_tx1]);
    assert_eq!(
        code, 2,
        "out-of-order rename undo after move must fail with Usage (2): {err}"
    );

    // Undo the move, then rename again (same album, different name) -> still blocks undo of ren_tx1
    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo move failed: {stderr}");
    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "rename",
        &id_other.to_string(),
        "other_v2.png",
    ]);
    assert_eq!(code, 0, "second rename failed: {stderr}");
    let (code, _out, err) = run_cli(&["--db", db_str, "undo", &ren_tx1]);
    assert_eq!(
        code, 2,
        "out-of-order rename undo after second rename must fail with Usage (2): {err}"
    );
}

#[test]
fn album_move_relocates_directory_subtree_preserves_metadata_and_supports_dry_run_and_undo() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let root = tmp.path().join("photos");

    let (code, stdout, stderr) = run_cli(&["init", db.to_str().unwrap()]);
    assert_eq!(code, 0, "init failed: {stdout} {stderr}");

    for (rel, tag) in [
        ("2026/trip/a.png", b"trip-a".as_slice()),
        ("2026/trip/day1/b.png", b"trip-b".as_slice()),
        ("2026/trip/day1/raw/c.png", b"trip-c".as_slice()),
        ("2026/other/d.png", b"other-d".as_slice()),
    ] {
        let mut bytes = minimal_png();
        bytes.extend_from_slice(tag);
        write_file(&root.join(rel), &bytes);
    }
    // Non-media file inside the Album must move along with the directory O(1) rename.
    write_file(&root.join("2026/trip/notes.txt"), b"keep-me");

    let db_str = db.to_str().unwrap();
    let (code, stdout, stderr) =
        run_cli(&["--db", db_str, "--json", "scan", root.to_str().unwrap()]);
    assert_eq!(code, 0, "scan failed: {stdout} {stderr}");

    // Attach a tag and rating to an item in the nested sub-album to verify zero-loss preservation.
    let (code, qout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "query",
        "--album",
        "/2026/trip/day1/raw",
    ]);
    assert_eq!(code, 0, "query nested failed: {stderr}");
    let nested_items: Vec<Value> = serde_json::from_str(&qout).unwrap();
    assert_eq!(nested_items.len(), 1);
    let nested_id = nested_items[0]["id"].as_i64().unwrap();

    let (code, _, stderr) = run_cli(&["--db", db_str, "rate", "5", &nested_id.to_string()]);
    assert_eq!(code, 0, "rate failed: {stderr}");
    let (code, _, stderr) = run_cli(&[
        "--db",
        db_str,
        "tag",
        "add",
        "Places/Tokyo",
        &nested_id.to_string(),
    ]);
    assert_eq!(code, 0, "tag add failed: {stderr}");

    // 1. Missing parent without --create-parents fails with NotFound (4).
    let (code, _, err) = run_cli(&[
        "--db",
        db_str,
        "album",
        "move",
        "/2026/trip",
        "--to",
        "/Archive/2026/tokyo",
    ]);
    assert_eq!(
        code, 4,
        "expected NotFound (4) when parent dir missing: {err}"
    );
    assert!(root.join("2026/trip").is_dir());

    // 2. --dry-run with --create-parents previews without touching disk or DB.
    let (code, dry_out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "album",
        "move",
        "/2026/trip",
        "--to",
        "/Archive/2026/tokyo",
        "--create-parents",
        "--dry-run",
    ]);
    assert_eq!(code, 0, "album move --dry-run failed: {stderr}");
    let dry: Value = serde_json::from_str(&dry_out).unwrap();
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["committed"], false);
    assert_eq!(dry["changed_count"], 1);
    assert_eq!(dry["ops"][0]["op"], "move_album");
    assert_eq!(dry["ops"][0]["before_album"], "/2026/trip");
    assert_eq!(dry["ops"][0]["after_album"], "/Archive/2026/tokyo");
    assert_eq!(dry["ops"][0]["descendant_count"], 2);
    assert!(!root.join("Archive").exists());
    assert!(root.join("2026/trip/notes.txt").is_file());

    // 3. Commit album move with --create-parents.
    let (code, out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "album",
        "move",
        "/2026/trip",
        "--to",
        "/Archive/2026/tokyo",
        "--create-parents",
    ]);
    assert_eq!(code, 0, "album move failed: {stderr}");
    let res: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(res["committed"], true);
    assert_eq!(res["changed_count"], 1);
    assert!(res["tx_id"].as_str().is_some());

    // Disk state: entire directory moved (including non-media file), sibling untouched.
    assert!(!root.join("2026/trip").exists());
    assert!(root.join("Archive/2026/tokyo/a.png").is_file());
    assert!(root.join("Archive/2026/tokyo/day1/b.png").is_file());
    assert!(root.join("Archive/2026/tokyo/day1/raw/c.png").is_file());
    assert!(root.join("Archive/2026/tokyo/notes.txt").is_file());
    assert!(root.join("2026/other/d.png").is_file());

    // DB state: all 3 items queryable under /Archive/2026/tokyo, ID/rating/tag preserved,
    // and ancestor albums /Archive and /Archive/2026 exist in Catalog.
    let (code, qout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "query",
        "--album",
        "/Archive/2026/tokyo",
    ]);
    assert_eq!(code, 0, "query moved album failed: {stderr}");
    let moved_items: Vec<Value> = serde_json::from_str(&qout).unwrap();
    assert_eq!(moved_items.len(), 3);
    let moved_c = moved_items.iter().find(|i| i["name"] == "c.png").unwrap();
    assert_eq!(moved_c["id"], nested_id);
    assert_eq!(moved_c["album"], "/Archive/2026/tokyo/day1/raw");
    assert_eq!(moved_c["rating"], 5);
    assert_eq!(moved_c["tags"], serde_json::json!(["Places/Tokyo"]));

    // 4. Undo --last restores directory and all sub-album DB paths.
    let (code, undo_out, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo album move failed: {stderr}");
    let undo_res: Value = serde_json::from_str(&undo_out).unwrap();
    assert_eq!(undo_res["committed"], true);
    assert_eq!(undo_res["ops"][0]["op"], "move_album");
    assert_eq!(undo_res["ops"][0]["after_album"], "/2026/trip");

    assert!(root.join("2026/trip/a.png").is_file());
    assert!(root.join("2026/trip/day1/raw/c.png").is_file());
    assert!(root.join("2026/trip/notes.txt").is_file());
    assert!(!root.join("Archive/2026/tokyo").exists());

    let (code, qout, stderr) =
        run_cli(&["--db", db_str, "--json", "query", "--album", "/2026/trip"]);
    assert_eq!(code, 0, "query restored album failed: {stderr}");
    let restored: Vec<Value> = serde_json::from_str(&qout).unwrap();
    assert_eq!(restored.len(), 3);
    let restored_c = restored.iter().find(|i| i["name"] == "c.png").unwrap();
    assert_eq!(restored_c["id"], nested_id);
    assert_eq!(restored_c["album"], "/2026/trip/day1/raw");
}

#[test]
fn album_rename_and_guards_multi_root_like_escape_and_out_of_order_undo() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let root1 = tmp.path().join("root1");
    let root2 = tmp.path().join("root2");

    let (code, stdout, stderr) = run_cli(&["init", db.to_str().unwrap()]);
    assert_eq!(code, 0, "init failed: {stdout} {stderr}");

    for (base, rel, tag) in [
        (&root1, "2026/100%_raw/a.png", b"r1-a".as_slice()),
        (&root1, "2026/100%_raw/sub/b.png", b"r1-b".as_slice()),
        (&root1, "2026/1000_raw/c.png", b"r1-c".as_slice()),
        (&root2, "2026/d.png", b"r2-d".as_slice()),
    ] {
        let mut bytes = minimal_png();
        bytes.extend_from_slice(tag);
        write_file(&base.join(rel), &bytes);
    }

    let db_str = db.to_str().unwrap();
    for r in [&root1, &root2] {
        let (code, stdout, stderr) =
            run_cli(&["--db", db_str, "--json", "scan", r.to_str().unwrap()]);
        assert_eq!(code, 0, "scan failed: {stdout} {stderr}");
    }

    // 1. Root '/' cannot be moved or renamed.
    let (code, _, err) = run_cli(&["--db", db_str, "album", "rename", "/", "nope"]);
    assert_eq!(code, 2, "renaming root must fail with Usage (2): {err}");
    let (code, _, err) = run_cli(&["--db", db_str, "album", "move", "/", "--to", "/x"]);
    assert_eq!(code, 2, "moving root must fail with Usage (2): {err}");

    // 2. Descendant cycle rejected.
    let (code, _, err) = run_cli(&[
        "--db",
        db_str,
        "album",
        "move",
        "/2026/100%_raw",
        "--to",
        "/2026/100%_raw/nested",
        "--create-parents",
    ]);
    assert_eq!(code, 2, "descendant cycle must fail with Usage (2): {err}");

    // 3. Existing destination rejected with Conflict (4).
    let (code, _, err) = run_cli(&[
        "--db",
        db_str,
        "album",
        "rename",
        "/2026/100%_raw",
        "1000_raw",
    ]);
    assert_eq!(
        code, 4,
        "renaming onto existing album must fail with AlreadyExists (4): {err}"
    );

    // 4. Self-rename is a clean NO-OP.
    let (code, out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "album",
        "rename",
        "/2026/100%_raw",
        "100%_raw",
    ]);
    assert_eq!(code, 0, "self-rename failed: {stderr}");
    let noop: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(noop["committed"], false);
    assert_eq!(noop["changed_count"], 0);

    // 5. Rename /2026/100%_raw -> /2026/clean_raw (table mode verifies human output,
    //    and verifies SQLite LIKE escaping does NOT touch /2026/1000_raw!).
    let (code, table_out, stderr) = run_cli(&[
        "--db",
        db_str,
        "album",
        "rename",
        "/2026/100%_raw",
        "clean_raw",
    ]);
    assert_eq!(code, 0, "album rename failed: {stderr}");
    assert!(
        table_out.contains("(+1 sub-album(s))"),
        "expected sub-album count in table_out={table_out}"
    );
    assert!(!root1.join("2026/100%_raw").exists());
    assert!(root1.join("2026/clean_raw/a.png").is_file());
    assert!(root1.join("2026/clean_raw/sub/b.png").is_file());
    assert!(
        root1.join("2026/1000_raw/c.png").is_file(),
        "sibling matching unescaped LIKE pattern must stay untouched"
    );

    let (code, qout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "query",
        "--album",
        "/2026/1000_raw",
    ]);
    assert_eq!(code, 0, "query sibling failed: {stderr}");
    assert_eq!(serde_json::from_str::<Vec<Value>>(&qout).unwrap().len(), 1);

    // 6. Multi-root disambiguation: /2026 exists in both root1 and root2.
    let (code, _, err) = run_cli(&["--db", db_str, "album", "rename", "/2026", "year2026"]);
    assert_eq!(
        code, 2,
        "ambiguous album across roots must fail with Usage (2): {err}"
    );
    assert!(err.contains("--root"), "error should suggest --root: {err}");

    // Passing --root 2 renames only root2's /2026 -> /year2026.
    let (code, r2_out, stderr) = run_cli(&[
        "--db", db_str, "--json", "album", "rename", "/2026", "year2026", "--root", "2",
    ]);
    assert_eq!(code, 0, "album rename --root 2 failed: {stderr}");
    let r2_tx1 = serde_json::from_str::<Value>(&r2_out).unwrap()["tx_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(root1.join("2026").is_dir(), "root1 /2026 must be untouched");
    assert!(!root2.join("2026").exists());
    assert!(root2.join("year2026/d.png").is_file());

    // 7. Out-of-order undo blocked when renamed again.
    let (code, _, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "album",
        "rename",
        "/year2026",
        "final2026",
        "--root",
        "2",
    ]);
    assert_eq!(code, 0, "second rename failed: {stderr}");
    let (code, _, err) = run_cli(&["--db", db_str, "undo", &r2_tx1]);
    assert_eq!(
        code, 2,
        "out-of-order album undo must fail with Usage (2): {err}"
    );

    // Undoing in order succeeds cleanly.
    let (code, _, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo latest failed: {stderr}");
    let (code, _, stderr) = run_cli(&["--db", db_str, "--json", "undo", &r2_tx1]);
    assert_eq!(code, 0, "undo first failed: {stderr}");
    assert!(root2.join("2026/d.png").is_file());
    assert!(!root2.join("year2026").exists());
    assert!(!root2.join("final2026").exists());
}

#[test]
fn album_move_is_case_sensitive_on_siblings_supports_case_only_rename_and_checks_catalog_parent() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let root = tmp.path().join("photos");

    let (code, stdout, stderr) = run_cli(&["init", db.to_str().unwrap()]);
    assert_eq!(code, 0, "init failed: {stdout} {stderr}");

    for (rel, tag) in [
        ("2026/trip/sub/a.png", b"lower-a".as_slice()),
        ("2026/Trip/sub/b.png", b"upper-b".as_slice()),
    ] {
        let mut bytes = minimal_png();
        bytes.extend_from_slice(tag);
        write_file(&root.join(rel), &bytes);
    }

    let db_str = db.to_str().unwrap();
    let (code, stdout, stderr) =
        run_cli(&["--db", db_str, "--json", "scan", root.to_str().unwrap()]);
    assert_eq!(code, 0, "scan failed: {stdout} {stderr}");

    // 1. Moving /2026/trip must NOT touch case-differing sibling /2026/Trip/sub.
    let (code, out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "album",
        "move",
        "/2026/trip",
        "--to",
        "/2026/tokyo",
    ]);
    assert_eq!(code, 0, "album move /2026/trip failed: {stderr}");
    let res: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(res["ops"][0]["descendant_count"], 1);
    assert!(root.join("2026/tokyo/sub/a.png").is_file());
    assert!(root.join("2026/Trip/sub/b.png").is_file());

    let (code, qout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "query",
        "--album",
        "/2026/Trip/sub",
    ]);
    assert_eq!(code, 0, "query /2026/Trip/sub failed: {stderr}");
    assert_eq!(serde_json::from_str::<Vec<Value>>(&qout).unwrap().len(), 1);

    // 2. Case-only rename /2026/tokyo -> /2026/Tokyo succeeds cleanly (not blocked by own sub-album).
    let (code, _, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "album",
        "rename",
        "/2026/tokyo",
        "Tokyo",
    ]);
    assert_eq!(code, 0, "case-only album rename failed: {stderr}");
    assert!(root.join("2026/Tokyo/sub/a.png").is_file());
    assert!(!root.join("2026/tokyo").exists());

    // 3. Parent existing on disk (unscanned) without a Catalog row is rejected unless --create-parents.
    std::fs::create_dir_all(root.join("UnscannedParent")).unwrap();
    let (code, _, err) = run_cli(&[
        "--db",
        db_str,
        "album",
        "move",
        "/2026/Tokyo",
        "--to",
        "/UnscannedParent/Tokyo",
    ]);
    assert_eq!(
        code, 4,
        "missing Catalog parent without --create-parents must fail with NotFound (4): {err}"
    );
    assert!(err.contains("--create-parents"), "err={err}");
}
