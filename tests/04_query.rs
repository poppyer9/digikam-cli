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

fn minimal_png() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

fn minimal_mp4() -> Vec<u8> {
    b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom".to_vec()
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

#[allow(clippy::too_many_arguments)]
fn write_xmp_sidecar(
    media_path: &Path,
    rating: Option<i64>,
    pick: Option<i64>,
    color: Option<i64>,
    date: Option<&str>,
    make: Option<&str>,
    model: Option<&str>,
    gps: Option<(&str, &str)>,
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
    if let Some(d) = date {
        attrs.push_str(&format!(r#" exif:DateTimeOriginal="{d}""#));
    }
    if let Some(mk) = make {
        attrs.push_str(&format!(r#" tiff:Make="{mk}""#));
    }
    if let Some(md) = model {
        attrs.push_str(&format!(r#" tiff:Model="{md}""#));
    }
    if let Some((lat, lon)) = gps {
        attrs.push_str(&format!(
            r#" exif:GPSLatitude="{lat}" exif:GPSLongitude="{lon}""#
        ));
    }

    let tag_lis: String = tags
        .iter()
        .map(|t| format!("          <rdf:li>{t}</rdf:li>\n"))
        .collect();
    let tags_block = if tags.is_empty() {
        String::new()
    } else {
        format!(
            "      <digiKam:TagsList>\n        <rdf:Seq>\n{tag_lis}        </rdf:Seq>\n      </digiKam:TagsList>\n"
        )
    };

    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
  <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
    <rdf:Description rdf:about=""
        xmlns:xmp="http://ns.adobe.com/xap/1.0/"
        xmlns:digiKam="http://www.digikam.org/ns/1.0/"
        xmlns:exif="http://ns.adobe.com/exif/1.0/"
        xmlns:tiff="http://ns.adobe.com/tiff/1.0/"{attrs}>
{tags_block}    </rdf:Description>
  </rdf:RDF>
</x:xmpmeta>
"#
    );

    let mut sidecar = media_path.as_os_str().to_os_string();
    sidecar.push(".xmp");
    std::fs::write(Path::new(&sidecar), xml).unwrap();
}

fn setup_sample_catalog() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let root = tmp.path().join("photos");

    let (code, stdout, stderr) = run_cli(&["init", db.to_str().unwrap()]);
    assert_eq!(code, 0, "init failed: {stdout} {stderr}");

    // 1. 2026/tokyo/shibuya.png - rated 5, accepted, green, GPS, Canon R5, People/Alice + Places/Tokyo
    let p1 = root.join("2026/tokyo/shibuya.png");
    let mut b1 = minimal_png();
    b1.extend_from_slice(b"unique-1");
    write_file(&p1, &b1);
    write_xmp_sidecar(
        &p1,
        Some(5),
        Some(3), // Accepted
        Some(4), // Green
        Some("2026-05-10T14:30:00Z"),
        Some("Canon"),
        Some("EOS R5"),
        Some(("35,39.57N", "139,42.02E")),
        &["People/Alice", "Places/Tokyo"],
    );

    // 2. 2026/tokyo/ramen.png - rated 3, pending, red, no GPS, Sony A7IV, Places/Tokyo
    let p2 = root.join("2026/tokyo/ramen.png");
    let mut b2 = minimal_png();
    b2.extend_from_slice(b"unique-2");
    write_file(&p2, &b2);
    write_xmp_sidecar(
        &p2,
        Some(3),
        Some(2), // Pending
        Some(1), // Red
        Some("2026-05-12T19:00:00Z"),
        Some("Sony"),
        Some("ILCE-7M4"),
        None,
        &["Places/Tokyo"],
    );

    // 3. 2025/home/portrait.png - unrated, rejected, blue, only internal labels (untagged!), Canon
    let p3 = root.join("2025/home/portrait.png");
    let mut b3 = minimal_png();
    b3.extend_from_slice(b"dup-payload-shared");
    write_file(&p3, &b3);
    write_xmp_sidecar(
        &p3,
        None,
        Some(1), // Rejected
        Some(5), // Blue
        Some("2025-11-02T09:15:00Z"),
        Some("Canon"),
        Some("EOS R6"),
        None,
        &[],
    );

    // 4. 2025/home/portrait_copy.png - exact duplicate of portrait.png, rated 0, People/Bob
    let p4 = root.join("2025/home/portrait_copy.png");
    write_file(&p4, &b3);
    write_xmp_sidecar(
        &p4,
        Some(0),
        None,
        None,
        Some("2025-11-03T10:00:00Z"),
        None,
        None,
        None,
        &["People/Bob"],
    );

    // 5. 2026/video/clip.mp4 - video, unrated, untagged
    let p5 = root.join("2026/video/clip.mp4");
    write_file(&p5, &minimal_mp4());
    write_xmp_sidecar(
        &p5,
        None,
        None,
        None,
        Some("2026-06-01T08:00:00Z"),
        None,
        None,
        None,
        &[],
    );

    // 6. 2026/tokyo/gone.png - scanned then removed -> obsolete (status = 3)
    let p6 = root.join("2026/tokyo/gone.png");
    let mut b6 = minimal_png();
    b6.extend_from_slice(b"gone-soon");
    write_file(&p6, &b6);

    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db.to_str().unwrap(),
        "--json",
        "scan",
        root.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "initial scan failed: {stdout} {stderr}");

    // Remove gone.png and rescan so it becomes status = 3 (obsolete/missing)
    std::fs::remove_file(&p6).unwrap();
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db.to_str().unwrap(),
        "--json",
        "scan",
        root.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "rescan failed: {stdout} {stderr}");

    (tmp, db, root)
}

#[test]
fn albums_and_tags_list_counts_hierarchies_and_hide_internal_tags_by_default() {
    let (_tmp, db, root) = setup_sample_catalog();
    let db_str = db.to_str().unwrap();

    // albums --json
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "albums"]);
    assert_eq!(code, 0, "albums failed: stderr={stderr}");
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");

    let albums_json: Value = serde_json::from_str(&stdout).unwrap();
    let roots = albums_json["collection_roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0]["item_count"], 5);
    assert_eq!(
        roots[0]["resolved_path"].as_str().unwrap(),
        std::fs::canonicalize(&root).unwrap().to_str().unwrap()
    );

    let albums = albums_json["albums"].as_array().unwrap();
    let tokyo = albums
        .iter()
        .find(|a| a["relative_path"] == "/2026/tokyo")
        .expect("missing /2026/tokyo album");
    assert_eq!(tokyo["item_count"], 2);
    assert_eq!(tokyo["obsolete_count"], 1);

    let home = albums
        .iter()
        .find(|a| a["relative_path"] == "/2025/home")
        .expect("missing /2025/home album");
    assert_eq!(home["item_count"], 2);

    // albums table
    let (code, table_out, stderr) = run_cli(&["--db", db_str, "albums"]);
    assert_eq!(code, 0, "albums table failed: stderr={stderr}");
    assert!(table_out.contains("/2026/tokyo"));
    assert!(table_out.contains("/2025/home"));

    // tags (default excludes _Digikam_Internal_Tags_)
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "tags"]);
    assert_eq!(code, 0, "tags failed: stderr={stderr}");
    let tags_json: Value = serde_json::from_str(&stdout).unwrap();
    let tags = tags_json.as_array().unwrap();
    let paths: Vec<&str> = tags.iter().map(|t| t["path"].as_str().unwrap()).collect();
    assert_eq!(
        paths,
        vec![
            "People",
            "People/Alice",
            "People/Bob",
            "Places",
            "Places/Tokyo"
        ]
    );

    let people = tags.iter().find(|t| t["path"] == "People").unwrap();
    assert_eq!(people["item_count"], 0);
    assert_eq!(people["recursive_item_count"], 2);

    let tokyo_tag = tags.iter().find(|t| t["path"] == "Places/Tokyo").unwrap();
    assert_eq!(tokyo_tag["item_count"], 2);
    assert_eq!(tokyo_tag["recursive_item_count"], 2);

    // tags --all includes _Digikam_Internal_Tags_
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "tags", "--all"]);
    assert_eq!(code, 0, "tags --all failed: stderr={stderr}");
    let all_tags: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert!(all_tags
        .iter()
        .any(|t| t["path"] == "_Digikam_Internal_Tags_"));
    assert!(all_tags.iter().any(
        |t| t["path"] == "_Digikam_Internal_Tags_/Pick Label Accepted" && t["item_count"] == 1
    ));

    // Read-only warning on non-v17 schema version
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE Settings SET value = '18' WHERE keyword = 'DBVersion'",
            [],
        )
        .unwrap();
    }
    let (code, _stdout, stderr) = run_cli(&["--db", db_str, "--json", "tags"]);
    assert_eq!(code, 0);
    assert!(
        stderr.contains("v18"),
        "expected non-v17 warning in stderr, got: {stderr}"
    );
}

#[test]
fn stats_reports_category_album_tag_rating_tagged_and_duplicate_counts() {
    let (_tmp, db, _root) = setup_sample_catalog();
    let db_str = db.to_str().unwrap();

    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "stats"]);
    assert_eq!(code, 0, "stats failed: stderr={stderr}");
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");

    let stats: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(stats["total_items"], 5);
    assert_eq!(stats["obsolete_items"], 1);
    assert_eq!(stats["by_category"]["images"], 4);
    assert_eq!(stats["by_category"]["videos"], 1);
    assert_eq!(stats["by_category"]["audio"], 0);
    assert_eq!(stats["by_category"]["other"], 0);
    assert_eq!(stats["collection_roots"], 1);
    assert_eq!(stats["albums"], 6);
    assert_eq!(stats["tags"], 5);
    assert_eq!(stats["internal_tags"], 15);
    assert_eq!(stats["rated_items"], 3);
    assert_eq!(stats["unrated_items"], 2);
    assert_eq!(stats["tagged_items"], 3);
    assert_eq!(stats["untagged_items"], 2);
    assert_eq!(stats["duplicate_groups"], 1);
    assert_eq!(stats["duplicate_items"], 2);

    let (code, table_out, stderr) = run_cli(&["--db", db_str, "stats"]);
    assert_eq!(code, 0, "stats table failed: stderr={stderr}");
    assert!(table_out.contains("Items:"));
    assert!(table_out.contains("Duplicates:"));
}

#[test]
fn query_filters_album_hierarchical_tag_untagged_obsolete_pagination_and_formats() {
    let (_tmp, db, _root) = setup_sample_catalog();
    let db_str = db.to_str().unwrap();

    // Default query lists 5 visible items, excludes obsolete gone.png, excludes internal tags from item.tags
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query"]);
    assert_eq!(code, 0, "query failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(items.len(), 5);
    assert!(!items.iter().any(|it| it["name"] == "gone.png"));

    let shibuya = items.iter().find(|it| it["name"] == "shibuya.png").unwrap();
    assert!(shibuya["id"].as_i64().unwrap() > 0);
    assert_eq!(shibuya["album"], "/2026/tokyo");
    assert!(shibuya["full_path"]
        .as_str()
        .unwrap()
        .ends_with("/2026/tokyo/shibuya.png"));
    assert_eq!(shibuya["category"], "image");
    assert_eq!(shibuya["rating"], 5);
    assert_eq!(shibuya["pick"], "accepted");
    assert_eq!(shibuya["color"], "green");
    assert_eq!(
        shibuya["tags"],
        serde_json::json!(["People/Alice", "Places/Tokyo"])
    );
    assert_eq!(shibuya["has_gps"], true);
    assert!(!shibuya["unique_hash"].as_str().unwrap().is_empty());
    assert!(shibuya["file_size"].as_i64().unwrap() > 0);

    // --include-obsolete brings back gone.png (status = 3)
    let (code, stdout, stderr) =
        run_cli(&["--db", db_str, "--json", "query", "--include-obsolete"]);
    assert_eq!(code, 0, "query --include-obsolete failed: stderr={stderr}");
    let all_items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(all_items.len(), 6);
    assert!(all_items
        .iter()
        .any(|it| it["name"] == "gone.png" && it["status"] == 3));

    // --album prefix filter (/2026 matches /2026/tokyo and /2026/video, not /2025/home)
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--album", "/2026"]);
    assert_eq!(code, 0, "query --album failed: stderr={stderr}");
    let album_items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let names: Vec<&str> = album_items
        .iter()
        .map(|it| it["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 3);
    assert!(names.contains(&"shibuya.png"));
    assert!(names.contains(&"ramen.png"));
    assert!(names.contains(&"clip.mp4"));

    // --tag People matches both People/Alice and People/Bob via TagsTree
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--tag", "People"]);
    assert_eq!(code, 0, "query --tag People failed: stderr={stderr}");
    let people_items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let names: Vec<&str> = people_items
        .iter()
        .map(|it| it["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"shibuya.png"));
    assert!(names.contains(&"portrait_copy.png"));

    // --tag People/Alice matches only shibuya.png
    let (code, stdout, stderr) =
        run_cli(&["--db", db_str, "--json", "query", "--tag", "People/Alice"]);
    assert_eq!(code, 0, "query --tag People/Alice failed: stderr={stderr}");
    let alice_items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(alice_items.len(), 1);
    assert_eq!(alice_items[0]["name"], "shibuya.png");

    // --untagged ignores _Digikam_Internal_Tags_ (portrait.png has PickLabel + ColorLabel, still untagged!)
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--untagged"]);
    assert_eq!(code, 0, "query --untagged failed: stderr={stderr}");
    let untagged: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let names: Vec<&str> = untagged
        .iter()
        .map(|it| it["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"portrait.png"));
    assert!(names.contains(&"clip.mp4"));

    // --limit and --offset pagination
    let (code, stdout, stderr) = run_cli(&[
        "--db", db_str, "--json", "query", "--limit", "2", "--offset", "1",
    ]);
    assert_eq!(code, 0, "query pagination failed: stderr={stderr}");
    let paged: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(paged.len(), 2);
    assert_eq!(paged[0]["id"], items[1]["id"]);
    assert_eq!(paged[1]["id"], items[2]["id"]);

    // --ndjson emits one JSON object per line with id field
    let (code, ndjson_out, stderr) = run_cli(&["--db", db_str, "--ndjson", "query"]);
    assert_eq!(code, 0, "query --ndjson failed: stderr={stderr}");
    let lines: Vec<&str> = ndjson_out.lines().collect();
    assert_eq!(lines.len(), 5);
    for line in lines {
        let obj: Value = serde_json::from_str(line).unwrap();
        assert!(obj["id"].is_i64());
        assert!(obj["name"].is_string());
    }

    // Default table format
    let (code, table_out, stderr) = run_cli(&["--db", db_str, "query", "--tag", "People/Alice"]);
    assert_eq!(code, 0, "query table failed: stderr={stderr}");
    assert!(table_out.contains("shibuya.png"));
    assert!(table_out.contains("People/Alice"));
}

#[test]
fn query_filters_rating_pick_color_dates_camera_gps_duplicates_and_validates_inputs() {
    let (_tmp, db, _root) = setup_sample_catalog();
    let db_str = db.to_str().unwrap();

    // --rating >=4 -> shibuya.png (5)
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--rating", ">=4"]);
    assert_eq!(code, 0, "rating >=4 failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"], "shibuya.png");

    // --rating 3..5 -> shibuya.png (5), ramen.png (3)
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--rating", "3..5"]);
    assert_eq!(code, 0, "rating 3..5 failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(items.len(), 2);

    // --rating 0 -> portrait_copy.png (0)
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--rating", "0"]);
    assert_eq!(code, 0, "rating 0 failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"], "portrait_copy.png");

    // --unrated -> portrait.png, clip.mp4
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--unrated"]);
    assert_eq!(code, 0, "unrated failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let names: Vec<&str> = items.iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"portrait.png"));
    assert!(names.contains(&"clip.mp4"));

    // --pick accepted -> shibuya.png
    let (code, stdout, stderr) =
        run_cli(&["--db", db_str, "--json", "query", "--pick", "accepted"]);
    assert_eq!(code, 0, "pick accepted failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"], "shibuya.png");

    // --pick none -> portrait_copy.png, clip.mp4
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--pick", "none"]);
    assert_eq!(code, 0, "pick none failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let names: Vec<&str> = items.iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"portrait_copy.png"));
    assert!(names.contains(&"clip.mp4"));

    // --color green -> shibuya.png
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--color", "green"]);
    assert_eq!(code, 0, "color green failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"], "shibuya.png");

    // --color none -> portrait_copy.png, clip.mp4
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--color", "none"]);
    assert_eq!(code, 0, "color none failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let names: Vec<&str> = items.iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"portrait_copy.png"));
    assert!(names.contains(&"clip.mp4"));

    // --after and --before inclusive date range
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "query",
        "--after",
        "2026-05-01",
        "--before",
        "2026-05-12",
    ]);
    assert_eq!(code, 0, "date range failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let names: Vec<&str> = items.iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"shibuya.png"));
    assert!(names.contains(&"ramen.png"));

    // --camera canon (case-insensitive across make/model) -> shibuya.png, portrait.png
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--camera", "canon"]);
    assert_eq!(code, 0, "camera canon failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let names: Vec<&str> = items.iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"shibuya.png"));
    assert!(names.contains(&"portrait.png"));

    // --camera r5 -> shibuya.png
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--camera", "r5"]);
    assert_eq!(code, 0, "camera r5 failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"], "shibuya.png");

    // --has-gps -> shibuya.png
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--has-gps"]);
    assert_eq!(code, 0, "has-gps failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"], "shibuya.png");

    // --duplicates -> portrait.png + portrait_copy.png
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--duplicates"]);
    assert_eq!(code, 0, "duplicates failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let names: Vec<&str> = items.iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"portrait.png"));
    assert!(names.contains(&"portrait_copy.png"));
    assert_eq!(items[0]["unique_hash"], items[1]["unique_hash"]);
    assert_eq!(items[0]["file_size"], items[1]["file_size"]);

    // Invalid expressions return usage error (exit code 2)
    let (code, _out, _err) = run_cli(&["--db", db_str, "query", "--rating", "5..2"]);
    assert_eq!(code, 2);
    let (code, _out, _err) = run_cli(&["--db", db_str, "query", "--rating", "99"]);
    assert_eq!(code, 2);
    let (code, _out, _err) = run_cli(&["--db", db_str, "query", "--after", "not-a-date"]);
    assert_eq!(code, 2);
    let (code, _out, _err) = run_cli(&["--db", db_str, "query", "--color", "purple"]);
    assert_eq!(code, 2);
}

#[test]
fn query_include_obsolete_handles_null_album_and_albums_ndjson_includes_roots() {
    let (_tmp, db, _root) = setup_sample_catalog();
    let db_str = db.to_str().unwrap();

    // Simulate digiKam CoreDB obsolete/trashed row with album = NULL and orphan TagProperties
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO Images (album, name, status, category, fileSize, uniqueHash)
             VALUES (NULL, 'orphan_trashed.png', 3, 1, 1234, 'deadbeef')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO TagProperties (tagid, property, value) VALUES (999999, 'internalTag', '')",
            [],
        )
        .unwrap();
    }

    // Default query hides NULL-album obsolete item
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query"]);
    assert_eq!(code, 0, "query failed: stderr={stderr}");
    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert!(!items.iter().any(|i| i["name"] == "orphan_trashed.png"));

    // --include-obsolete includes NULL-album item with null album/full_path
    let (code, stdout, stderr) =
        run_cli(&["--db", db_str, "--json", "query", "--include-obsolete"]);
    assert_eq!(code, 0, "query --include-obsolete failed: stderr={stderr}");
    let all_items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let orphan = all_items
        .iter()
        .find(|i| i["name"] == "orphan_trashed.png")
        .expect("NULL-album obsolete item should be returned with --include-obsolete");
    assert_eq!(orphan["status"], 3);
    assert!(orphan["album"].is_null());
    assert!(orphan["full_path"].is_null());

    // stats remains consistent despite orphan TagProperties row
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "stats"]);
    assert_eq!(code, 0, "stats failed: stderr={stderr}");
    let stats: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(stats["tags"], 5);
    assert_eq!(stats["internal_tags"], 15);

    // albums --ndjson emits both collection_root and album records
    let (code, ndjson_out, stderr) = run_cli(&["--db", db_str, "--ndjson", "albums"]);
    assert_eq!(code, 0, "albums --ndjson failed: stderr={stderr}");
    let records: Vec<Value> = ndjson_out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(records.iter().any(|r| r["kind"] == "collection_root"));
    assert!(records
        .iter()
        .any(|r| r["kind"] == "album" && r["relative_path"] == "/2026/tokyo"));
}

#[test]
fn query_duplicates_handles_obsolete_null_size_and_scales_linearly() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("digikam4.db");
    let db_str = db.to_str().unwrap();

    let (code, _out, stderr) = run_cli(&["--db", db_str, "init"]);
    assert_eq!(code, 0, "init failed: stderr={stderr}");

    {
        let mut conn = Connection::open(&db).unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute(
            "INSERT INTO AlbumRoots (id, label, status, type, identifier, specificPath)
             VALUES (1, 'root', 0, 1, 'volumeid:?path=/tmp', '/')",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO Albums (id, albumRoot, relativePath) VALUES (1, 1, '/bulk')",
            [],
        )
        .unwrap();

        let mut stmt = tx
            .prepare(
                "INSERT INTO Images (album, name, status, category, fileSize, uniqueHash)
                 VALUES (1, ?1, ?2, 1, ?3, ?4)",
            )
            .unwrap();

        // 10,000 unique visible rows to guard against O(N^2) correlated-EXISTS regressions
        for i in 0..10_000_i64 {
            stmt.execute(rusqlite::params![
                format!("unique_{i:05}.jpg"),
                1_i64,
                10_000 + i,
                format!("uniqhash_{i:08x}"),
            ])
            .unwrap();
        }

        // 5 exact duplicate pairs (10 visible items)
        for g in 0..5_i64 {
            let hash = format!("duphash_{g:04x}");
            let size = 50_000 + g;
            stmt.execute(rusqlite::params![
                format!("dup_{g}_a.jpg"),
                1_i64,
                size,
                hash
            ])
            .unwrap();
            stmt.execute(rusqlite::params![
                format!("dup_{g}_b.jpg"),
                1_i64,
                size,
                hash
            ])
            .unwrap();
        }

        // Same hash, different fileSize -> NOT duplicates
        stmt.execute(rusqlite::params![
            "diffsize_a.jpg",
            1_i64,
            1111_i64,
            "diffsize_hash"
        ])
        .unwrap();
        stmt.execute(rusqlite::params![
            "diffsize_b.jpg",
            1_i64,
            2222_i64,
            "diffsize_hash"
        ])
        .unwrap();

        // Same hash, both fileSize IS NULL -> duplicates (1 group, 2 items)
        stmt.execute(rusqlite::params![
            "nullsize_a.jpg",
            1_i64,
            Option::<i64>::None,
            "nullsize_hash"
        ])
        .unwrap();
        stmt.execute(rusqlite::params![
            "nullsize_b.jpg",
            1_i64,
            Option::<i64>::None,
            "nullsize_hash"
        ])
        .unwrap();

        // Visible + obsolete sharing (uniqueHash, fileSize): duplicate only with --include-obsolete
        stmt.execute(rusqlite::params![
            "obs_vis.jpg",
            1_i64,
            7777_i64,
            "obsolete_pair_hash"
        ])
        .unwrap();
        stmt.execute(rusqlite::params![
            "obs_gone.jpg",
            3_i64,
            7777_i64,
            "obsolete_pair_hash"
        ])
        .unwrap();

        drop(stmt);
        tx.commit().unwrap();
    }

    // Default visible duplicates: 5 sized pairs + 1 NULL-size pair = 12 items, fast (linear)
    let start = std::time::Instant::now();
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "query", "--duplicates"]);
    let elapsed = start.elapsed();
    assert_eq!(code, 0, "query --duplicates failed: stderr={stderr}");
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "query --duplicates on 10k rows took {elapsed:?} (possible O(N^2) regression)"
    );

    let items: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let names: Vec<&str> = items.iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert_eq!(
        names.len(),
        12,
        "expected 12 visible duplicate items, got {names:?}"
    );
    assert!(names.contains(&"nullsize_a.jpg"));
    assert!(names.contains(&"nullsize_b.jpg"));
    assert!(!names.contains(&"diffsize_a.jpg"));
    assert!(!names.contains(&"obs_vis.jpg"));

    // With --include-obsolete: also includes the visible+obsolete pair -> 14 items
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "query",
        "--duplicates",
        "--include-obsolete",
    ]);
    assert_eq!(
        code, 0,
        "query --duplicates --include-obsolete failed: stderr={stderr}"
    );
    let items_all: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    let names_all: Vec<&str> = items_all
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(names_all.len(), 14);
    assert!(names_all.contains(&"obs_vis.jpg"));
    assert!(names_all.contains(&"obs_gone.jpg"));

    // stats agrees with visible duplicates: 6 groups, 12 items
    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "stats"]);
    assert_eq!(code, 0, "stats failed: stderr={stderr}");
    let stats: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(stats["duplicate_groups"], 6);
    assert_eq!(stats["duplicate_items"], 12);
}
