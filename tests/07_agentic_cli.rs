use std::io::Cursor;
use std::path::Path;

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

fn write_jpg(path: &Path, seed: &str, size: usize) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut data = Vec::with_capacity(size);
    data.extend_from_slice(&[0xff, 0xd8, 0xff, 0xe0]);
    while data.len() + 2 < size {
        let remaining = size - 2 - data.len();
        let bytes = seed.as_bytes();
        let take = remaining.min(bytes.len());
        data.extend_from_slice(&bytes[..take]);
    }
    data.extend_from_slice(&[0xff, 0xd9]);
    std::fs::write(path, data).unwrap();
}

fn setup_multi_root_catalog() -> (TempDir, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let r1 = tmp.path().join("photos_main");
    let r2 = tmp.path().join("photos_backup");

    write_jpg(&r1.join("2025/tokyo/IMG_001.jpg"), "tokyo-001", 8192);
    write_jpg(&r1.join("2025/tokyo/IMG_002.jpg"), "tokyo-002", 9000);
    write_jpg(&r1.join("2025/kyoto/DSC_101.jpg"), "kyoto-101", 10240);
    write_jpg(&r1.join("2026/inbox/PXL_001.jpg"), "inbox-001", 5000);

    // Exact duplicates: 2 cross-root, 1 renamed, 1 same-root
    write_jpg(&r2.join("tokyo_copy/IMG_001.jpg"), "tokyo-001", 8192);
    write_jpg(&r2.join("tokyo_copy/tokyo_fav.jpg"), "tokyo-002", 9000);
    write_jpg(&r1.join("2026/inbox/dup_kyoto.jpg"), "kyoto-101", 10240);

    let db_s = db.to_str().unwrap();
    assert_eq!(run_cli(&["init", db_s]).0, 0);
    assert_eq!(
        run_cli(&["--db", db_s, "scan", r1.to_str().unwrap(), "--no-exiftool"]).0,
        0
    );
    assert_eq!(
        run_cli(&["--db", db_s, "scan", r2.to_str().unwrap(), "--no-exiftool"]).0,
        0
    );

    // Look up Tokyo item IDs deterministically regardless of filesystem readdir order
    let (code, tokyo_json, _) =
        run_cli(&["--db", db_s, "query", "--album", "/2025/tokyo", "--json"]);
    assert_eq!(code, 0);
    let tokyo_items: Vec<Value> = serde_json::from_str(&tokyo_json).unwrap();
    let img1_id = tokyo_items
        .iter()
        .find(|i| i["name"] == "IMG_001.jpg")
        .unwrap()["id"]
        .as_i64()
        .unwrap()
        .to_string();
    let img2_id = tokyo_items
        .iter()
        .find(|i| i["name"] == "IMG_002.jpg")
        .unwrap()["id"]
        .as_i64()
        .unwrap()
        .to_string();

    assert_eq!(
        run_cli(&[
            "--db",
            db_s,
            "tag",
            "add",
            "Places/Japan/Tokyo",
            &img1_id,
            &img2_id
        ])
        .0,
        0
    );
    assert_eq!(run_cli(&["--db", db_s, "rate", "5", &img1_id]).0, 0);
    assert_eq!(
        run_cli(&["--db", db_s, "label", "--pick", "accepted", &img1_id]).0,
        0
    );

    (tmp, db)
}

#[test]
fn duplicates_command_groups_items_paginates_by_group_and_streams_ndjson() {
    let (_tmp, db) = setup_multi_root_catalog();
    let db_s = db.to_str().unwrap();

    // 1. JSON output returns grouped duplicates with reclaimable bytes
    let (code, stdout, stderr) = run_cli(&["--db", db_s, "duplicates", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let report: Value = serde_json::from_str(&stdout).expect("valid json");
    assert_eq!(report["group_count"], 3);
    assert_eq!(report["item_count"], 6);
    assert_eq!(report["reclaimable_bytes"], 8192 + 9000 + 10240);

    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 3);
    for g in groups {
        assert_eq!(g["count"], 2);
        let items = g["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert!(g["unique_hash"].as_str().unwrap().len() >= 16);
        assert!(g["file_size"].as_i64().unwrap() > 0);
        // Each member has full_path and root_label for triage
        assert!(items[0]["full_path"].as_str().is_some());
        assert!(items[1]["full_path"].as_str().is_some());
    }

    // 2. --limit / --offset paginate by GROUP (never slicing a group in half)
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_s,
        "duplicates",
        "--limit",
        "1",
        "--offset",
        "1",
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let page: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(page["group_count"], 1);
    assert_eq!(page["item_count"], 2);
    assert_eq!(page["groups"].as_array().unwrap().len(), 1);
    assert_eq!(page["groups"][0]["items"].as_array().unwrap().len(), 2);

    // 3. --ndjson streams one group object per line
    let (code, stdout, stderr) = run_cli(&["--db", db_s, "duplicates", "--ndjson"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert!(lines
        .iter()
        .all(|g| g["items"].as_array().unwrap().len() == 2));

    // 4. Human output shows group headers with hash/size and root+path per member
    let (code, stdout, stderr) = run_cli(&["--db", db_s, "duplicates"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        stdout.contains("Group 1"),
        "expected group header in: {stdout}"
    );
    assert!(stdout.contains("Group 3"), "expected 3 groups in: {stdout}");
    assert!(
        stdout.contains("hash="),
        "expected hash in header: {stdout}"
    );
    assert!(
        stdout.contains("photos_main") && stdout.contains("photos_backup"),
        "expected root labels: {stdout}"
    );
    assert!(
        stdout.contains("tokyo_fav.jpg"),
        "expected renamed duplicate member: {stdout}"
    );
}

#[test]
fn query_supports_count_ids_only_fields_and_compact_json() {
    let (_tmp, db) = setup_multi_root_catalog();
    let db_s = db.to_str().unwrap();

    // 1. --count returns fast count in table and JSON
    let (code, stdout, stderr) = run_cli(&["--db", db_s, "query", "--untagged", "--count"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "5");

    let (code, stdout, stderr) =
        run_cli(&["--db", db_s, "query", "--untagged", "--count", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["count"], 5);

    // 2. --ids-only returns compact IDs in table, JSON array, and NDJSON
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_s,
        "query",
        "--tag",
        "Places/Japan/Tokyo",
        "--ids-only",
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let ids: Vec<i64> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(ids.len(), 2);

    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_s,
        "query",
        "--tag",
        "Places/Japan/Tokyo",
        "--ids-only",
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<i64> = stdout.lines().map(|l| l.parse().unwrap()).collect();
    assert_eq!(lines, ids);

    // 3. --fields projects JSON / NDJSON to requested keys only
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_s,
        "query",
        "--tag",
        "Places/Japan/Tokyo",
        "--fields",
        "id,name,rating",
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(items.len(), 2);
    let img1 = items
        .iter()
        .find(|i| i["name"] == "IMG_001.jpg")
        .unwrap()
        .as_object()
        .unwrap();
    assert_eq!(img1.len(), 3);
    assert_eq!(img1["name"], "IMG_001.jpg");
    assert_eq!(img1["rating"], 5);
    assert!(!img1.contains_key("full_path"));
    assert!(!img1.contains_key("unique_hash"));

    // Invalid --fields fails with exit 2 and lists valid fields
    let (code, _stdout, stderr) =
        run_cli(&["--db", db_s, "query", "--fields", "id,bogus_col", "--json"]);
    assert_eq!(code, 2);
    assert!(stderr.contains("bogus_col"));

    // 4. Compact JSON omits null optional fields (e.g. make, model, latitude, longitude)
    let (code, stdout, stderr) = run_cli(&["--db", db_s, "query", "--limit", "1", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let obj = items[0].as_object().unwrap();
    assert!(
        !obj.contains_key("latitude"),
        "null latitude should be omitted: {obj:?}"
    );
    assert!(
        !obj.contains_key("longitude"),
        "null longitude should be omitted: {obj:?}"
    );
    assert!(
        !obj.contains_key("make"),
        "null make should be omitted: {obj:?}"
    );
}

#[test]
fn help_groups_global_options_includes_examples_and_errors_are_structured() {
    // 1. Subcommand --help separates Global Options from subcommand options and shows Examples
    let (code, stdout, _stderr) = run_cli(&["query", "--help"]);
    assert_eq!(code, 0);
    assert!(
        stdout.contains("Global Options:"),
        "missing Global Options heading:\n{stdout}"
    );
    assert!(
        stdout.contains("Examples:"),
        "missing Examples in query --help:\n{stdout}"
    );
    let opts_pos = stdout.find("Options:").unwrap();
    let global_pos = stdout.find("Global Options:").unwrap();
    let album_pos = stdout.find("--album").unwrap();
    let db_pos = stdout.find("--db").unwrap();
    assert!(
        album_pos > opts_pos && album_pos < global_pos,
        "subcommand flag should be under Options"
    );
    assert!(
        db_pos > global_pos,
        "global flag --db should be under Global Options"
    );

    let (code, stdout, _stderr) = run_cli(&["move", "--help"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("Global Options:"));
    assert!(stdout.contains("Examples:"));
    assert!(
        stdout.contains("Collection Root"),
        "move --help should clarify per-Collection-Root destination resolution:\n{stdout}"
    );

    let (code, stdout, _stderr) = run_cli(&["tag", "add", "--help"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("Global Options:"));
    assert!(stdout.contains("Examples:"));

    // 2. Structured JSON errors include machine-readable `code` and `hint`
    let (_tmp, db) = setup_multi_root_catalog();
    let db_s = db.to_str().unwrap();
    let (code, _stdout, stderr) =
        run_cli(&["--db", db_s, "move", "--to", "/NoSuchAlbum", "1", "--json"]);
    assert_eq!(code, 4);
    let err: Value = serde_json::from_str(&stderr).expect("valid json error");
    assert_eq!(err["code"], "NOT_FOUND");
    assert_eq!(err["exit_code"], 4);
    assert!(
        err["hint"]
            .as_str()
            .is_some_and(|h| h.contains("--create-album")),
        "expected --create-album hint in: {err}"
    );

    // 3. Parse error with --json includes `code: "USAGE_ERROR"`
    let (code, _stdout, stderr) = run_cli(&["query", "--bogus-flag", "--json"]);
    assert_eq!(code, 2);
    let err: Value = serde_json::from_str(&stderr).expect("valid json parse error");
    assert_eq!(err["code"], "USAGE_ERROR");
    assert_eq!(err["exit_code"], 2);
}

#[test]
fn digikam_output_env_var_sets_default_format_without_blocking_flags() {
    let (_tmp, db) = setup_multi_root_catalog();
    let db_s = db.to_str().unwrap();
    let bin = env!("CARGO_BIN_EXE_digikam-cli");

    // 1. DIGIKAM_OUTPUT=json makes `stats` emit JSON without --json flag
    let out = std::process::Command::new(bin)
        .args(["--db", db_s, "stats"])
        .env("DIGIKAM_OUTPUT", "json")
        .output()
        .expect("spawn digikam-cli");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value =
        serde_json::from_slice(&out.stdout).expect("valid json from DIGIKAM_OUTPUT=json");
    assert_eq!(v["duplicate_groups"], 3);

    // 2. Explicit --ndjson overrides DIGIKAM_OUTPUT=json cleanly (no flag conflict)
    let out = std::process::Command::new(bin)
        .args(["--db", db_s, "duplicates", "--ndjson"])
        .env("DIGIKAM_OUTPUT", "json")
        .output()
        .expect("spawn digikam-cli");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 3);

    // 3. Invalid DIGIKAM_OUTPUT value exits with USAGE_ERROR (2)
    let out = std::process::Command::new(bin)
        .args(["--db", db_s, "stats"])
        .env("DIGIKAM_OUTPUT", "yaml")
        .output()
        .expect("spawn digikam-cli");
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn consistency_fixes_multi_root_query_move_create_album_dry_run_and_history_label() {
    let (_tmp, db) = setup_multi_root_catalog();
    let db_s = db.to_str().unwrap();

    // 1. Human `query` on a multi-root catalog displays collection root labels
    let (code, stdout, stderr) = run_cli(&["--db", db_s, "query"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        stdout.contains("[photos_main]"),
        "expected [photos_main] in multi-root query:\n{stdout}"
    );
    assert!(
        stdout.contains("[photos_backup]"),
        "expected [photos_backup] in multi-root query:\n{stdout}"
    );

    // 2. `history` records CLI flag value (`accepted`) instead of internal tag name (`Pick Label Accepted`)
    let (code, stdout, stderr) = run_cli(&["--db", db_s, "history"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        stdout.contains("label --pick accepted"),
        "expected CLI label value in history:\n{stdout}"
    );
    assert!(
        !stdout.contains("Pick Label Accepted"),
        "internal tag name leaked into history:\n{stdout}"
    );

    // 3. `move --to /Trash --create-album --dry-run` surfaces planned album creations in table and JSON
    let (code, dup_json, _) = run_cli(&["--db", db_s, "duplicates", "--json"]);
    assert_eq!(code, 0);
    let dup_report: Value = serde_json::from_str(&dup_json).unwrap();
    let mut target_ids = Vec::new();
    for g in dup_report["groups"].as_array().unwrap() {
        // Pick the unrated/untagged copy in each group (spans both photos_main and photos_backup)
        let items = g["items"].as_array().unwrap();
        let redundant = items
            .iter()
            .find(|i| i["tags"].as_array().unwrap().is_empty())
            .unwrap();
        target_ids.push(redundant["id"].as_i64().unwrap().to_string());
    }
    assert_eq!(target_ids.len(), 3);

    let mut args = vec![
        "--db",
        db_s,
        "move",
        "--to",
        "/Trash",
        "--create-album",
        "--dry-run",
    ];
    for id in &target_ids {
        args.push(id.as_str());
    }
    let (code, stdout, stderr) = run_cli(&args);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        stdout.contains("album +create")
            && stdout.contains("photos_main/Trash")
            && stdout.contains("photos_backup/Trash"),
        "expected both planned /Trash album creations in dry-run table:\n{stdout}"
    );

    args.push("--json");
    let (code, stdout, stderr) = run_cli(&args);
    assert_eq!(code, 0, "stderr: {stderr}");
    let dry: Value = serde_json::from_str(&stdout).unwrap();
    let created = dry["created_albums"]
        .as_array()
        .expect("created_albums array");
    assert_eq!(
        created.len(),
        2,
        "expected 2 created_albums (one per root): {created:?}"
    );
}

#[test]
fn version_flag_emits_clean_semver_with_optional_build_metadata() {
    let bin = env!("CARGO_BIN_EXE_digikam-cli");
    let out = std::process::Command::new(bin)
        .arg("--version")
        .output()
        .expect("run digikam-cli --version");
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    let line = stdout.trim();
    let ver = line
        .strip_prefix("digikam-cli ")
        .unwrap_or_else(|| panic!("unexpected --version output: {line}"));
    let pkg = env!("CARGO_PKG_VERSION");
    if let Some(build) = ver.strip_prefix(&format!("{pkg}+")) {
        let (count, sha) = build
            .split_once('.')
            .unwrap_or_else(|| panic!("expected <count>.<sha> build metadata, got: {ver}"));
        assert!(
            !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit()),
            "invalid commit count in version: {ver}"
        );
        assert!(
            sha.len() >= 7 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid commit sha in version: {ver}"
        );
    } else {
        assert_eq!(ver, pkg, "unexpected --version string: {ver}");
    }
}
