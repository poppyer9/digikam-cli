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

fn write_xmp_sidecar(
    media_path: &Path,
    rating: Option<i64>,
    pick: Option<i64>,
    color: Option<i64>,
    comment: Option<&str>,
    tags: &[&str],
) {
    let mut attrs = String::new();
    if let Some(r) = rating {
        attrs.push_str(&format!(r#" xmp:Rating="{r}""#));
    }
    if let Some(p) = pick {
        attrs.push_str(&format!(r#" digiKam:PickLabel="{p}""#));
    }
    if let Some(c) = color {
        attrs.push_str(&format!(r#" digiKam:ColorLabel="{c}""#));
    }

    let mut body = String::new();
    if let Some(text) = comment {
        body.push_str(&format!(
            "      <dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">{text}</rdf:li></rdf:Alt></dc:description>\n"
        ));
    }
    if !tags.is_empty() {
        let tag_lis: String = tags
            .iter()
            .map(|t| format!("          <rdf:li>{t}</rdf:li>\n"))
            .collect();
        body.push_str(&format!(
            "      <digiKam:TagsList>\n        <rdf:Seq>\n{tag_lis}        </rdf:Seq>\n      </digiKam:TagsList>\n"
        ));
    }

    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
  <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
    <rdf:Description rdf:about=""
        xmlns:xmp="http://ns.adobe.com/xap/1.0/"
        xmlns:digiKam="http://www.digikam.org/ns/1.0/"
        xmlns:dc="http://purl.org/dc/elements/1.1/"{attrs}>
{body}    </rdf:Description>
  </rdf:RDF>
</x:xmpmeta>
"#
    );

    let mut sidecar = media_path.as_os_str().to_os_string();
    sidecar.push(".xmp");
    std::fs::write(Path::new(&sidecar), xml).unwrap();
}

fn setup_catalog_with_three_items() -> (TempDir, PathBuf, Vec<i64>) {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let root = tmp.path().join("photos");

    let (code, stdout, stderr) = run_cli(&["init", db.to_str().unwrap()]);
    assert_eq!(code, 0, "init failed: {stdout} {stderr}");

    let p1 = root.join("2026/a.png");
    let mut b1 = minimal_png();
    b1.extend_from_slice(b"item-a");
    write_file(&p1, &b1);
    write_xmp_sidecar(
        &p1,
        Some(2),
        Some(2),
        Some(1),
        Some("Initial A"),
        &["Places/Tokyo"],
    );

    let p2 = root.join("2026/b.png");
    let mut b2 = minimal_png();
    b2.extend_from_slice(b"item-b");
    write_file(&p2, &b2);

    let p3 = root.join("2026/c.png");
    let mut b3 = minimal_png();
    b3.extend_from_slice(b"item-c");
    write_file(&p3, &b3);
    write_xmp_sidecar(&p3, Some(5), Some(3), Some(4), None, &["People/Alice"]);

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

    (tmp, db, ids)
}

#[test]
fn rate_dry_run_backup_history_and_undo_round_trip() {
    let (_tmp, db, ids) = setup_catalog_with_three_items();
    let db_str = db.to_str().unwrap();
    let id1 = ids[0].to_string();
    let id2 = ids[1].to_string();
    let oplog = PathBuf::from(format!("{db_str}.oplog.jsonl"));

    // Preserve pre-mutation ImageInformation columns to verify UPDATE doesn't clobber them.
    let (orig_width, orig_creation): (Option<i64>, Option<String>) = {
        let conn = Connection::open(&db).unwrap();
        conn.query_row(
            "SELECT width, creationDate FROM ImageInformation WHERE imageid = ?1",
            [ids[0]],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    assert_eq!(orig_width, Some(1));
    assert!(orig_creation.is_some());

    // 1. --dry-run previews planned changes without touching DB or oplog
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "rate",
        "4",
        &id1,
        &id2,
        "--dry-run",
        "--backup",
    ]);
    assert_eq!(code, 0, "rate --dry-run failed: stderr={stderr}");
    let dry: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["committed"], false);
    assert!(dry["tx_id"].is_null());
    assert!(dry["backup_path"].is_null());
    assert_eq!(dry["changed_count"], 2);
    assert!(!oplog.exists(), "dry-run must not create oplog");

    // Verify DB unchanged
    {
        let conn = Connection::open(&db).unwrap();
        let r1: Option<i64> = conn
            .query_row(
                "SELECT rating FROM ImageInformation WHERE imageid = ?1",
                [ids[0]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(r1, Some(2));
    }

    // 2. Commit rate 4 with --backup
    let (code, stdout, stderr) = run_cli(&[
        "--db", db_str, "--json", "rate", "4", &id1, &id2, "--backup",
    ]);
    assert_eq!(code, 0, "rate commit failed: stderr={stderr}");
    let res: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(res["dry_run"], false);
    assert_eq!(res["committed"], true);
    assert_eq!(res["changed_count"], 2);
    let tx_id = res["tx_id"].as_str().unwrap().to_string();
    let backup_path = PathBuf::from(res["backup_path"].as_str().unwrap());
    assert!(backup_path.exists(), "backup file should exist");
    assert!(oplog.exists(), "oplog should exist after commit");

    // Verify backup contains pre-mutation rating (2)
    {
        let bconn = Connection::open(&backup_path).unwrap();
        let r1: Option<i64> = bconn
            .query_row(
                "SELECT rating FROM ImageInformation WHERE imageid = ?1",
                [ids[0]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(r1, Some(2));
    }

    // Verify live DB updated without clobbering width/creationDate
    {
        let conn = Connection::open(&db).unwrap();
        let (r1, w1, c1): (Option<i64>, Option<i64>, Option<String>) = conn
            .query_row(
                "SELECT rating, width, creationDate FROM ImageInformation WHERE imageid = ?1",
                [ids[0]],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(r1, Some(4));
        assert_eq!(w1, orig_width);
        assert_eq!(c1, orig_creation);
    }

    // 3. history --json shows committed tx with reverted_by = null
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "history"]);
    assert_eq!(code, 0, "history failed: stderr={stderr}");
    let hist: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0]["tx_id"], tx_id);
    assert!(hist[0]["reverted_by"].is_null());
    assert_eq!(hist[0]["ops"].as_array().unwrap().len(), 2);

    // 4. undo --last --dry-run previews reversal without modifying DB or oplog
    let (code, stdout, stderr) =
        run_cli(&["--db", db_str, "--json", "undo", "--last", "--dry-run"]);
    assert_eq!(code, 0, "undo --dry-run failed: stderr={stderr}");
    let undo_dry: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(undo_dry["dry_run"], true);
    assert_eq!(undo_dry["committed"], false);
    assert_eq!(undo_dry["ops"].as_array().unwrap().len(), 2);

    // 5. undo --last restores exact ratings (2 and None) and appends compensating tx
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo --last failed: stderr={stderr}");
    let undo_res: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(undo_res["committed"], true);
    let undo_tx_id = undo_res["tx_id"].as_str().unwrap().to_string();

    {
        let conn = Connection::open(&db).unwrap();
        let r1: Option<i64> = conn
            .query_row(
                "SELECT rating FROM ImageInformation WHERE imageid = ?1",
                [ids[0]],
                |r| r.get(0),
            )
            .unwrap();
        let r2: Option<i64> = conn
            .query_row(
                "SELECT rating FROM ImageInformation WHERE imageid = ?1",
                [ids[1]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(r1, Some(2));
        assert_eq!(r2, None);
    }

    // history --json now has 2 entries newest-first, with original tx marked reverted_by = undo_tx_id
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "history"]);
    assert_eq!(code, 0, "history after undo failed: stderr={stderr}");
    let hist2: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(hist2.len(), 2);
    assert_eq!(hist2[0]["tx_id"], undo_tx_id);
    assert_eq!(hist2[0]["reverts_tx_id"], tx_id);
    assert_eq!(hist2[1]["tx_id"], tx_id);
    assert_eq!(hist2[1]["reverted_by"], undo_tx_id);

    // Second undo --last fails because no un-reverted mutations remain
    let (code, _out, _err) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_ne!(code, 0);
}

#[test]
fn stdin_batching_atomic_rollback_and_schema_guard() {
    let (_tmp, db, ids) = setup_catalog_with_three_items();
    let db_str = db.to_str().unwrap();
    let oplog = PathBuf::from(format!("{db_str}.oplog.jsonl"));

    // 1. Piped `query --ndjson` -> `rate 1 --ids-from-stdin`
    let (code, ndjson_out, stderr) = run_cli(&["--db", db_str, "--ndjson", "query", "--unrated"]);
    assert_eq!(code, 0, "query --ndjson failed: stderr={stderr}");
    let (code, stdout, stderr) = run_cli_with_stdin(
        &["--db", db_str, "--json", "rate", "1", "--ids-from-stdin"],
        &ndjson_out,
    );
    assert_eq!(code, 0, "rate via ndjson stdin failed: stderr={stderr}");
    let res: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(res["changed_count"], 1);
    assert_eq!(res["ops"][0]["item_id"], ids[1]);

    // 2. JSON array of IDs via stdin
    let json_ids = format!("[{}, {}]", ids[0], ids[2]);
    let (code, stdout, stderr) = run_cli_with_stdin(
        &["--db", db_str, "--json", "rate", "3", "--ids-from-stdin"],
        &json_ids,
    );
    assert_eq!(code, 0, "rate via JSON array failed: stderr={stderr}");
    let res: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(res["changed_count"], 2);

    // 3. Newline-separated IDs via stdin
    let nl_ids = format!("{}\n{}\n", ids[0], ids[1]);
    let (code, stdout, stderr) = run_cli_with_stdin(
        &["--db", db_str, "--json", "rate", "0", "--ids-from-stdin"],
        &nl_ids,
    );
    assert_eq!(code, 0, "rate via newline stdin failed: stderr={stderr}");
    let res: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(res["changed_count"], 2);

    // Count oplog lines before failing batch
    let lines_before = std::fs::read_to_string(&oplog).unwrap().lines().count();
    assert_eq!(lines_before, 3);

    // 4. Mid-batch invalid ID aborts atomically (zero partial writes, zero oplog append)
    let id1_str = ids[0].to_string();
    let (code, _out, err) = run_cli(&["--db", db_str, "--json", "rate", "5", &id1_str, "999999"]);
    assert_eq!(
        code, 4,
        "expected CONFLICT_OR_MISSING exit code 4, got {code}: {err}"
    );
    {
        let conn = Connection::open(&db).unwrap();
        let r1: Option<i64> = conn
            .query_row(
                "SELECT rating FROM ImageInformation WHERE imageid = ?1",
                [ids[0]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(r1, Some(0), "id1 rating must remain 0 after aborted batch");
    }
    let lines_after = std::fs::read_to_string(&oplog).unwrap().lines().count();
    assert_eq!(
        lines_after, lines_before,
        "aborted batch must not append to oplog"
    );

    // 5. Invalid rating returns usage error (exit code 2)
    let (code, _out, _err) = run_cli(&["--db", db_str, "rate", "6", &id1_str]);
    assert_eq!(code, 2);
    let (code, _out, _err) = run_cli(&["--db", db_str, "rate", "-1", &id1_str]);
    assert_eq!(code, 2);

    // 6. Strict schema v17 guard blocks writes unless --force
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE Settings SET value = '18' WHERE keyword = 'DBVersion'",
            [],
        )
        .unwrap();
    }
    let (code, _out, _err) = run_cli(&["--db", db_str, "rate", "4", &id1_str]);
    assert_eq!(code, 3, "expected SCHEMA_MISMATCH exit code 3");
    let (code, _out, _err) = run_cli(&["--db", db_str, "undo", "--last"]);
    assert_eq!(code, 3, "expected SCHEMA_MISMATCH exit code 3 on undo");
    let (code, _out, stderr) =
        run_cli(&["--db", db_str, "--force", "--json", "rate", "4", &id1_str]);
    assert_eq!(code, 0, "rate --force failed: stderr={stderr}");
}

#[test]
fn label_and_caption_mutations_replace_cleanly_and_undo_restores_exact_state() {
    let (_tmp, db, ids) = setup_catalog_with_three_items();
    let db_str = db.to_str().unwrap();
    let id1 = ids[0].to_string();
    let id2 = ids[1].to_string();
    let id3 = ids[2].to_string();

    // Missing both --pick and --color returns usage error (exit code 2)
    let (code, _out, _err) = run_cli(&["--db", db_str, "label", &id1]);
    assert_eq!(code, 2);

    // 1. Batch label --pick accepted --color green on id1 (pending+red) and id2 (none+none)
    let (code, stdout, stderr) = run_cli(&[
        "--db", db_str, "--json", "label", "--pick", "accepted", "--color", "green", &id1, &id2,
    ]);
    assert_eq!(code, 0, "label failed: stderr={stderr}");
    let res: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(res["committed"], true);
    let label_tx_id = res["tx_id"].as_str().unwrap().to_string();

    // Verify via query --json
    let (code, qout, stderr) = run_cli(&["--db", db_str, "--json", "query"]);
    assert_eq!(code, 0, "query failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&qout).unwrap();
    for id in [ids[0], ids[1]] {
        let item = items.iter().find(|i| i["id"] == id).unwrap();
        assert_eq!(item["pick"], "accepted");
        assert_eq!(item["color"], "green");
    }

    // Verify no stale internal tags remain in ImageTags for id1 (1 pick + 1 color = 2 internal tags)
    {
        let conn = Connection::open(&db).unwrap();
        let internal_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ImageTags it
                 INNER JOIN TagProperties tp ON tp.tagid = it.tagid AND tp.property = 'internalTag'
                 WHERE it.imageid = ?1",
                [ids[0]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(internal_count, 2);
    }

    // 2. label --pick none on id3 (previously accepted)
    let (code, _out, stderr) =
        run_cli(&["--db", db_str, "--json", "label", "--pick", "none", &id3]);
    assert_eq!(code, 0, "label --pick none failed: stderr={stderr}");
    let (code, qout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--pick", "none"]);
    assert_eq!(code, 0, "query --pick none failed: stderr={stderr}");
    let none_items: Vec<Value> = serde_json::from_str(&qout).unwrap();
    assert!(none_items.iter().any(|i| i["id"] == ids[2]));

    // Undo pick-none -> restores id3 to accepted
    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo pick none failed: stderr={stderr}");
    // Undo first label by explicit tx_id -> restores id1 (pending/red) and id2 (none/none with 0 internal tags)
    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "undo", &label_tx_id]);
    assert_eq!(code, 0, "undo by tx_id failed: stderr={stderr}");

    let (code, qout, stderr) = run_cli(&["--db", db_str, "--json", "query"]);
    assert_eq!(code, 0, "query after undo failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&qout).unwrap();
    let a = items.iter().find(|i| i["id"] == ids[0]).unwrap();
    let b = items.iter().find(|i| i["id"] == ids[1]).unwrap();
    let c = items.iter().find(|i| i["id"] == ids[2]).unwrap();
    assert_eq!(a["pick"], "pending");
    assert_eq!(a["color"], "red");
    assert_eq!(b["pick"], "none");
    assert_eq!(b["color"], "none");
    assert_eq!(c["pick"], "accepted");

    // 3. Batch caption & clear caption + undo round-trip
    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "caption",
        "Shibuya crossing",
        &id1,
        &id2,
    ]);
    assert_eq!(code, 0, "caption failed: stderr={stderr}");

    {
        let conn = Connection::open(&db).unwrap();
        for id in [ids[0], ids[1]] {
            let text: String = conn
                .query_row(
                    "SELECT comment FROM ImageComments
                     WHERE imageid = ?1 AND type = 1 AND language = 'x-default' AND author = ''",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(text, "Shibuya crossing");
        }
    }

    // Undo caption -> restores "Initial A" on id1 and removes row on id2
    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo caption failed: stderr={stderr}");
    {
        let conn = Connection::open(&db).unwrap();
        let text1: String = conn
            .query_row(
                "SELECT comment FROM ImageComments
                 WHERE imageid = ?1 AND type = 1 AND language = 'x-default' AND author = ''",
                [ids[0]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(text1, "Initial A");
        let count2: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ImageComments
                 WHERE imageid = ?1 AND type = 1 AND language = 'x-default' AND author = ''",
                [ids[1]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count2, 0);
    }

    // Clear caption with empty string and undo it back to "Initial A"
    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "caption", "", &id1]);
    assert_eq!(code, 0, "caption clear failed: stderr={stderr}");
    {
        let conn = Connection::open(&db).unwrap();
        let count1: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ImageComments
                 WHERE imageid = ?1 AND type = 1 AND language = 'x-default' AND author = ''",
                [ids[0]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count1, 0);
    }
    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo caption clear failed: stderr={stderr}");
    {
        let conn = Connection::open(&db).unwrap();
        let text1: String = conn
            .query_row(
                "SELECT comment FROM ImageComments
                 WHERE imageid = ?1 AND type = 1 AND language = 'x-default' AND author = ''",
                [ids[0]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(text1, "Initial A");
    }
}

#[test]
fn hierarchical_tag_create_add_move_rename_remove_maintain_tagstree_and_undo() {
    let (_tmp, db, ids) = setup_catalog_with_three_items();
    let db_str = db.to_str().unwrap();
    let id1 = ids[0].to_string();
    let id2 = ids[1].to_string();

    // 1. tag create Trips/2026/Japan
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "tag",
        "create",
        "Trips/2026/Japan",
    ]);
    assert_eq!(code, 0, "tag create failed: stderr={stderr}");
    let res: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(res["committed"], true);
    assert_eq!(res["ops"].as_array().unwrap().len(), 3);

    // Duplicate tag create fails with exit code 4 (AlreadyExists)
    let (code, _out, _err) = run_cli(&["--db", db_str, "tag", "create", "Trips/2026/Japan"]);
    assert_eq!(code, 4);

    // Forbid mutating _Digikam_Internal_Tags_
    let (code, _out, _err) = run_cli(&[
        "--db",
        db_str,
        "tag",
        "create",
        "_Digikam_Internal_Tags_/Custom",
    ]);
    assert_eq!(code, 2);

    // 2. tag add Places/Asia/Kyoto (auto-creates Asia and Kyoto under existing Places) on id1, id2
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "tag",
        "add",
        "Places/Asia/Kyoto",
        &id1,
        &id2,
    ]);
    assert_eq!(code, 0, "tag add failed: stderr={stderr}");
    let add_res: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(add_res["committed"], true);
    // 2 TagCreate (Asia, Kyoto) + 2 AddTag (id1, id2)
    assert_eq!(add_res["ops"].as_array().unwrap().len(), 4);

    // Verify query --tag Places/Asia finds both items via TagsTree
    let (code, qout, stderr) =
        run_cli(&["--db", db_str, "--json", "query", "--tag", "Places/Asia"]);
    assert_eq!(code, 0, "query --tag Places/Asia failed: stderr={stderr}");
    let asia_items: Vec<Value> = serde_json::from_str(&qout).unwrap();
    assert_eq!(asia_items.len(), 2);

    // 3. tag move Places/Asia --under Trips/2026/Japan -> updates TagsTree for Asia AND Kyoto!
    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "tag",
        "move",
        "Places/Asia",
        "--under",
        "Trips/2026/Japan",
    ]);
    assert_eq!(code, 0, "tag move failed: stderr={stderr}");

    // Cycle check: moving Trips under Trips/2026/Japan must fail with exit code 2
    let (code, _out, _err) = run_cli(&[
        "--db",
        db_str,
        "tag",
        "move",
        "Trips",
        "--under",
        "Trips/2026/Japan",
    ]);
    assert_eq!(code, 2);

    // Query --tag Trips now finds id1 and id2 through moved subtree!
    let (code, qout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--tag", "Trips"]);
    assert_eq!(code, 0, "query --tag Trips failed: stderr={stderr}");
    let trips_items: Vec<Value> = serde_json::from_str(&qout).unwrap();
    assert_eq!(trips_items.len(), 2);

    // Query --tag Places no longer finds id2 (which only had Kyoto)
    let (code, qout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--tag", "Places"]);
    assert_eq!(code, 0, "query --tag Places failed: stderr={stderr}");
    let places_items: Vec<Value> = serde_json::from_str(&qout).unwrap();
    assert_eq!(places_items.len(), 1);
    assert_eq!(places_items[0]["id"], ids[0]);

    // 4. tag rename Trips/2026/Japan/Asia/Kyoto OldKyoto
    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "tag",
        "rename",
        "Trips/2026/Japan/Asia/Kyoto",
        "OldKyoto",
    ]);
    assert_eq!(code, 0, "tag rename failed: stderr={stderr}");
    let (code, qout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "query",
        "--tag",
        "Trips/2026/Japan/Asia/OldKyoto",
    ]);
    assert_eq!(code, 0, "query renamed tag failed: stderr={stderr}");
    assert_eq!(serde_json::from_str::<Vec<Value>>(&qout).unwrap().len(), 2);

    // 5. tag remove Trips/2026/Japan/Asia/OldKyoto id2
    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "tag",
        "remove",
        "Trips/2026/Japan/Asia/OldKyoto",
        &id2,
    ]);
    assert_eq!(code, 0, "tag remove failed: stderr={stderr}");
    let (code, qout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "query",
        "--tag",
        "Trips/2026/Japan/Asia/OldKyoto",
    ]);
    assert_eq!(code, 0, "query after remove failed: stderr={stderr}");
    let remaining: Vec<Value> = serde_json::from_str(&qout).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["id"], ids[0]);

    // 6. Unwind entire 5-step stack with `undo --last`
    for step in 0..5 {
        let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
        assert_eq!(code, 0, "undo step {step} failed: stderr={stderr}");
    }

    // Verify Trips, Asia, Kyoto are completely gone and original tags remain intact
    let (code, tout, stderr) = run_cli(&["--db", db_str, "--json", "tags"]);
    assert_eq!(code, 0, "tags after full undo failed: stderr={stderr}");
    let tags: Vec<Value> = serde_json::from_str(&tout).unwrap();
    let tag_paths: Vec<&str> = tags.iter().map(|t| t["path"].as_str().unwrap()).collect();
    assert_eq!(
        tag_paths,
        vec!["People", "People/Alice", "Places", "Places/Tokyo"]
    );
}

#[test]
fn custom_oplog_history_limit_and_relocate_root_undo() {
    let (tmp, db, ids) = setup_catalog_with_three_items();
    let db_str = db.to_str().unwrap();
    let custom_oplog = tmp.path().join("custom/journal.jsonl");
    let custom_oplog_str = custom_oplog.to_str().unwrap();
    let id1 = ids[0].to_string();

    // Custom --oplog path records mutations there instead of default path
    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--oplog",
        custom_oplog_str,
        "--json",
        "rate",
        "3",
        &id1,
    ]);
    assert_eq!(code, 0, "rate --oplog failed: stderr={stderr}");
    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--oplog",
        custom_oplog_str,
        "--json",
        "caption",
        "Updated",
        &id1,
    ]);
    assert_eq!(code, 0, "caption --oplog failed: stderr={stderr}");
    assert!(custom_oplog.exists());
    assert!(!PathBuf::from(format!("{db_str}.oplog.jsonl")).exists());

    // history --limit 1 returns only newest entry
    let (code, hout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--oplog",
        custom_oplog_str,
        "--json",
        "history",
        "--limit",
        "1",
    ]);
    assert_eq!(code, 0, "history --limit failed: stderr={stderr}");
    let hist: Vec<Value> = serde_json::from_str(&hout).unwrap();
    assert_eq!(hist.len(), 1);
    assert!(hist[0]["command"].as_str().unwrap().starts_with("caption"));

    // Seed a RelocateRoot entry in custom_oplog & apply relocated AlbumRoots row to verify undo reverses RelocateRoot
    let root_id: i64 = {
        let conn = Connection::open(&db).unwrap();
        let (rid, orig_ident, orig_spec, orig_case, orig_type): (
            i64,
            Option<String>,
            Option<String>,
            Option<i64>,
            i64,
        ) = conn
            .query_row(
                "SELECT id, identifier, specificPath, caseSensitivity, type FROM AlbumRoots LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        conn.execute(
            "UPDATE AlbumRoots
             SET identifier = 'networkshareid:?mountpath=/Volumes/photos',
                 specificPath = '/',
                 caseSensitivity = 0,
                 type = 3
             WHERE id = ?1",
            [rid],
        )
        .unwrap();

        let reloc_entry = serde_json::json!({
            "tx_id": "01RELOCATETESTTX0000000001",
            "timestamp": "2026-12-14T22:00:00.000Z",
            "command": "relocate --to /Volumes/photos",
            "reverted_by": null,
            "ops": [{
                "op": "relocate_root",
                "root_id": rid,
                "before": {
                    "identifier": orig_ident,
                    "specific_path": orig_spec,
                    "case_sensitivity": orig_case,
                    "root_type": orig_type
                },
                "after": {
                    "identifier": "networkshareid:?mountpath=/Volumes/photos",
                    "specific_path": "/",
                    "case_sensitivity": 0,
                    "root_type": 3
                }
            }]
        });
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&custom_oplog)
            .unwrap();
        writeln!(f, "{reloc_entry}").unwrap();
        rid
    };

    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--oplog",
        custom_oplog_str,
        "--json",
        "undo",
        "--last",
    ]);
    assert_eq!(code, 0, "undo RelocateRoot failed: stderr={stderr}");

    let conn = Connection::open(&db).unwrap();
    let (ident, case_sens, rtype): (String, i64, i64) = conn
        .query_row(
            "SELECT identifier, caseSensitivity, type FROM AlbumRoots WHERE id = ?1",
            [root_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert!(ident.starts_with("volumeid:?"), "ident={ident}");
    let expected_case = if cfg!(target_os = "macos") { 1 } else { 2 };
    assert_eq!(case_sens, expected_case);
    assert_eq!(rtype, 1);
}

#[test]
fn caption_preserves_date_out_of_order_tag_undo_is_blocked_and_undo_of_undo_reinstates_tx() {
    let (_tmp, db, ids) = setup_catalog_with_three_items();
    let db_str = db.to_str().unwrap();
    let id1 = ids[0].to_string();

    // 1. Seed ImageComments.date on id1 and verify caption update + undo preserves id and date
    let (orig_comment_id, orig_date): (i64, String) = {
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE ImageComments SET date = '2026-05-10T12:00:00Z'
             WHERE imageid = ?1 AND type = 1 AND language = 'x-default' AND author = ''",
            [ids[0]],
        )
        .unwrap();
        conn.query_row(
            "SELECT id, date FROM ImageComments
             WHERE imageid = ?1 AND type = 1 AND language = 'x-default' AND author = ''",
            [ids[0]],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "caption", "New cap", &id1]);
    assert_eq!(code, 0, "caption update failed: stderr={stderr}");
    {
        let conn = Connection::open(&db).unwrap();
        let (cid, cdate, ctext): (i64, Option<String>, String) = conn
            .query_row(
                "SELECT id, date, comment FROM ImageComments
                 WHERE imageid = ?1 AND type = 1 AND language = 'x-default' AND author = ''",
                [ids[0]],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(cid, orig_comment_id);
        assert_eq!(cdate.as_deref(), Some(orig_date.as_str()));
        assert_eq!(ctext, "New cap");
    }

    // 2. Undo-of-undo reinstates original transaction so undo --last can reverse it again
    let (code, r_out, stderr) = run_cli(&["--db", db_str, "--json", "rate", "5", &id1]);
    assert_eq!(code, 0, "rate failed: stderr={stderr}");
    let rate_tx = serde_json::from_str::<Value>(&r_out).unwrap()["tx_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (code, u1_out, stderr) = run_cli(&["--db", db_str, "--json", "undo", &rate_tx]);
    assert_eq!(code, 0, "undo1 failed: stderr={stderr}");
    let undo1_tx = serde_json::from_str::<Value>(&u1_out).unwrap()["tx_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Undo the undo (redo rate 5)
    let (code, _u2_out, stderr) = run_cli(&["--db", db_str, "--json", "undo", &undo1_tx]);
    assert_eq!(code, 0, "undo of undo failed: stderr={stderr}");

    // Original rate_tx should now have reverted_by = null and undo --last should undo it!
    let (code, hout, stderr) = run_cli(&["--db", db_str, "--json", "history"]);
    assert_eq!(code, 0, "history failed: stderr={stderr}");
    let hist: Vec<Value> = serde_json::from_str(&hout).unwrap();
    let rate_entry = hist.iter().find(|e| e["tx_id"] == rate_tx).unwrap();
    assert!(rate_entry["reverted_by"].is_null());

    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "undo", "--last"]);
    assert_eq!(code, 0, "undo --last after redo failed: stderr={stderr}");
    {
        let conn = Connection::open(&db).unwrap();
        let rating: Option<i64> = conn
            .query_row(
                "SELECT rating FROM ImageInformation WHERE imageid = ?1",
                [ids[0]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rating, Some(2));
    }

    // 3. Out-of-order tag create undo is blocked cleanly when dependent child tags/items exist
    let (code, t_out, stderr) = run_cli(&["--db", db_str, "--json", "tag", "create", "ParentTag"]);
    assert_eq!(code, 0, "tag create ParentTag failed: stderr={stderr}");
    let parent_tx = serde_json::from_str::<Value>(&t_out).unwrap()["tx_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (code, _out, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "tag",
        "add",
        "ParentTag/ChildTag",
        &id1,
    ]);
    assert_eq!(code, 0, "tag add ChildTag failed: stderr={stderr}");

    // Attempting to undo ParentTag creation while ChildTag exists must fail cleanly
    let (code, _out, err) = run_cli(&["--db", db_str, "undo", &parent_tx]);
    assert_eq!(code, 2, "expected usage error blocking cascade undo: {err}");

    // Also verify a leaf tag with 0 children but >=1 tagged item blocks out-of-order undo
    let (code, s_out, stderr) = run_cli(&["--db", db_str, "--json", "tag", "create", "SoloTag"]);
    assert_eq!(code, 0, "tag create SoloTag failed: stderr={stderr}");
    let solo_tx = serde_json::from_str::<Value>(&s_out).unwrap()["tx_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "tag", "add", "SoloTag", &id1]);
    assert_eq!(code, 0, "tag add SoloTag failed: stderr={stderr}");
    let (code, _out, err) = run_cli(&["--db", db_str, "undo", &solo_tx]);
    assert_eq!(
        code, 2,
        "expected usage error blocking TagDelete with tagged items: {err}"
    );
    let conn = Connection::open(&db).unwrap();
    let solo_tagged: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ImageTags it JOIN Tags t ON t.id = it.tagid WHERE t.name = 'SoloTag'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        solo_tagged, 1,
        "SoloTag and its ImageTags row must remain intact"
    );

    // 4. Table dry-run output formats human-readable preview (no Debug structs)
    let (code, table_out, stderr) = run_cli(&["--db", db_str, "rate", "5", &id1, "--dry-run"]);
    assert_eq!(code, 0, "table dry-run failed: stderr={stderr}");
    assert!(table_out.contains("DRY-RUN"), "table_out={table_out}");
    assert!(
        table_out.contains("rating: 2 -> 5"),
        "table_out={table_out}"
    );
    assert!(!table_out.contains("SetRating"), "table_out={table_out}");
}

#[test]
fn rate_inserts_missing_image_info_and_undo_rejects_deleted_item_tag_or_root() {
    let (_tmp, db, ids) = setup_catalog_with_three_items();
    let db_str = db.to_str().unwrap();

    // 1. Insert an Images row without any ImageInformation row, then rate it.
    let bare_id: i64 = {
        let conn = Connection::open(&db).unwrap();
        let album_id: i64 = conn
            .query_row("SELECT album FROM Images WHERE id = ?1", [ids[0]], |r| {
                r.get(0)
            })
            .unwrap();
        conn.execute(
            "INSERT INTO Images (album, name, status, category, fileSize, uniqueHash)
             VALUES (?1, 'bare.png', 1, 1, 42, 'barehash')",
            [album_id],
        )
        .unwrap();
        conn.last_insert_rowid()
    };
    let bare_str = bare_id.to_string();

    let (code, _out, stderr) = run_cli(&["--db", db_str, "--json", "rate", "4", &bare_str]);
    assert_eq!(
        code, 0,
        "rate on item without ImageInformation failed: {stderr}"
    );
    {
        let conn = Connection::open(&db).unwrap();
        let rating: Option<i64> = conn
            .query_row(
                "SELECT rating FROM ImageInformation WHERE imageid = ?1",
                [bare_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            rating,
            Some(4),
            "rate must INSERT ImageInformation row when absent"
        );
    }

    // 2. Record SetRating, SetCaption, AddTag, RemoveTag transactions on bare_id, then delete bare_id
    let run_tx = |args: &[&str]| -> String {
        let (code, out, err) = run_cli(args);
        assert_eq!(code, 0, "cmd {args:?} failed: {err}");
        serde_json::from_str::<Value>(&out).unwrap()["tx_id"]
            .as_str()
            .unwrap()
            .to_string()
    };

    let rate_tx = run_tx(&["--db", db_str, "--json", "rate", "5", &bare_str]);
    let cap_tx = run_tx(&["--db", db_str, "--json", "caption", "hello", &bare_str]);
    let add_tag_tx = run_tx(&[
        "--db",
        db_str,
        "--json",
        "tag",
        "add",
        "Places/Tokyo",
        &bare_str,
    ]);
    let rem_tag_tx = run_tx(&[
        "--db",
        db_str,
        "--json",
        "tag",
        "remove",
        "Places/Tokyo",
        &bare_str,
    ]);

    {
        let conn = Connection::open(&db).unwrap();
        conn.execute("DELETE FROM Images WHERE id = ?1", [bare_id])
            .unwrap();
    }

    for (label, tx) in [
        ("SetRating", &rate_tx),
        ("SetCaption", &cap_tx),
        ("RemoveTag", &add_tag_tx),
        ("AddTag", &rem_tag_tx),
    ] {
        let (code, _out, err) = run_cli(&["--db", db_str, "undo", tx]);
        assert_eq!(
            code, 4,
            "undo {label} after deleting Item must fail with NotFound (4), got {code}: {err}"
        );
    }

    // Verify no orphan ImageInformation or ImageTags rows were inserted for deleted bare_id
    {
        let conn = Connection::open(&db).unwrap();
        let info_cnt: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ImageInformation WHERE imageid = ?1",
                [bare_id],
                |r| r.get(0),
            )
            .unwrap();
        let tag_cnt: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ImageTags WHERE imageid = ?1",
                [bare_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(info_cnt, 0);
        assert_eq!(tag_cnt, 0);
    }

    // 3. Delete a Tag row and verify undo of TagRename / TagMove / TagDelete->TagCreate / RemoveTag->AddTag fails with NotFound (4)
    let id1_str = ids[0].to_string();
    let tag_add_id1_tx = run_tx(&[
        "--db",
        db_str,
        "--json",
        "tag",
        "add",
        "TempParent/Leaf",
        &id1_str,
    ]);
    let tag_rem_id1_tx = run_tx(&[
        "--db",
        db_str,
        "--json",
        "tag",
        "remove",
        "TempParent/Leaf",
        &id1_str,
    ]);
    let tag_ren_tx = run_tx(&[
        "--db",
        db_str,
        "--json",
        "tag",
        "rename",
        "TempParent/Leaf",
        "Leaf2",
    ]);
    let tag_move_tx = run_tx(&[
        "--db",
        db_str,
        "--json",
        "tag",
        "move",
        "TempParent/Leaf2",
        "--under",
        "Places",
    ]);

    {
        let conn = Connection::open(&db).unwrap();
        // Deleting TempParent cascades or delete Leaf2 directly
        conn.execute("DELETE FROM Tags WHERE name = 'Leaf2'", [])
            .unwrap();
        conn.execute("DELETE FROM Tags WHERE name = 'TempParent'", [])
            .unwrap();
    }

    for (label, tx) in [
        ("AddTag(missing tag)", &tag_rem_id1_tx),
        ("TagRename(missing tag)", &tag_ren_tx),
        ("TagMove(missing tag)", &tag_move_tx),
    ] {
        let (code, _out, err) = run_cli(&["--db", db_str, "undo", tx]);
        assert_eq!(
            code, 4,
            "undo {label} must fail with NotFound (4), got {code}: {err}"
        );
    }
    // Note: tag_add_id1_tx created TempParent then Leaf then added tag; inverse starts with RemoveTag(Leaf) then TagDelete(Leaf).
    let _ = tag_add_id1_tx;

    // 4. RelocateRoot undo fails with NotFound (4) when AlbumRoots row was deleted
    let root_id: i64 = {
        let conn = Connection::open(&db).unwrap();
        conn.query_row("SELECT id FROM AlbumRoots LIMIT 1", [], |r| r.get(0))
            .unwrap()
    };
    let reloc_tx = run_tx(&[
        "--db",
        db_str,
        "--json",
        "relocate",
        "--from",
        &root_id.to_string(),
        "--to",
        "/mnt/moved",
        "--type",
        "network",
    ]);
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute("DELETE FROM AlbumRoots WHERE id = ?1", [root_id])
            .unwrap();
    }
    let (code, _out, err) = run_cli(&["--db", db_str, "undo", &reloc_tx]);
    assert_eq!(
        code, 4,
        "undo RelocateRoot after deleting AlbumRoots row must fail with NotFound (4), got {code}: {err}"
    );
}
