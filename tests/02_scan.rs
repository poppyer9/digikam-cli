use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use digikam_cli::error::CliError;
use digikam_cli::metadata::{ExtractedMetadata, MetadataFallback};
use digikam_cli::scanner::{run_scan_with_fallback, MediaFilter, ScanOptions};
use md5::{Digest, Md5};
use rusqlite::Connection;
use serde_json::Value;
use tempfile::TempDir;

/// Independent reference matching digiKam `DImg::createUniqueHashV3` (`dimg_metadata.cpp:598-647`).
fn expected_digikam_v3_hash(data: &[u8]) -> String {
    const FIRST: usize = 100 * 1024;
    const NEXT: usize = 25 * 1024;
    let len = data.len();
    let fsize = len.min(FIRST);
    let bsize = len - fsize;
    let block = bsize.min(NEXT);
    let step = (bsize - block) / 5 + 1;

    let mut hasher = Md5::new();
    if fsize > 0 {
        for sp in 0..6 {
            let rsize = if sp == 0 { fsize } else { block };
            let rstep = if sp == 0 { 0 } else { step * sp + fsize };
            let start = rstep.min(len - rsize);
            let end = start + rsize;
            hasher.update(&data[start..end]);
            if end >= len {
                break;
            }
        }
    }
    format!("{:x}", hasher.finalize())
}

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

fn init_db(tmp: &TempDir) -> std::path::PathBuf {
    let db = tmp.path().join("digikam4.db");
    let (code, stdout, stderr) = run_cli(&["init", db.to_str().unwrap()]);
    assert_eq!(code, 0, "init failed: {stdout} {stderr}");
    db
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

#[test]
fn scan_records_unique_hash_v3_matching_digikam_across_all_size_regimes() {
    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("hash_corpus");

    // Empty (0 B), <100 KiB (1 KiB), exactly 100 KiB, 100..125 KiB, 125..225 KiB, and >225 KiB
    let sizes = [0usize, 1024, 100 * 1024, 110 * 1024, 175 * 1024, 512 * 1024];
    let mut expected = Vec::new();
    for size in sizes {
        let mut data = minimal_png();
        if size == 0 {
            data.clear();
        } else if data.len() < size {
            let pad_len = size - data.len();
            data.extend((0..pad_len).map(|i| ((i * 31 + i / 257) & 0xFF) as u8));
        } else {
            data.truncate(size);
        }
        let name = format!("sample_{size}.png");
        write_file(&root.join(&name), &data);
        expected.push((name, size as i64, expected_digikam_v3_hash(&data)));
    }

    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db.to_str().unwrap(),
        "--json",
        "scan",
        root.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "scan failed: stdout={stdout} stderr={stderr}");

    let conn = Connection::open(&db).unwrap();
    for (name, size, exp_hash) in expected {
        let (db_size, db_hash): (i64, String) = conn
            .query_row(
                "SELECT fileSize, uniqueHash FROM Images WHERE name = ?1",
                [&name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(db_size, size);
        assert_eq!(db_hash, exp_hash, "uniqueHash mismatch for {name}");
    }
}

#[test]
fn scan_indexes_photos_and_videos_respects_media_filter_and_ignores_nas_junk() {
    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("library");

    write_file(&root.join("2026/a.png"), &minimal_png());
    write_file(
        &root.join("2026/clip.mp4"),
        b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom",
    );
    write_file(&root.join(".DS_Store"), b"junk");
    write_file(&root.join("2026/Thumbs.db"), b"junk");
    write_file(&root.join(".dtrash/deleted.png"), &minimal_png());
    write_file(&root.join("2026/@eaDir/thumb.png"), &minimal_png());
    write_file(&root.join("2026/.@__thumb/t.png"), &minimal_png());
    write_file(&root.join(".hidden/secret.png"), &minimal_png());
    write_file(&root.join("2026/skip_me/ignored.png"), &minimal_png());

    let db_str = db.to_str().unwrap();
    let root_str = root.to_str().unwrap();

    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "scan",
        root_str,
        "--media",
        "photos",
        "--ignore",
        "**/skip_me/**",
        "--jobs",
        "2",
    ]);
    assert_eq!(code, 0, "scan photos failed: stderr={stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["items_added"], 1);

    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "scan",
        root_str,
        "--media",
        "all",
        "--ignore",
        "**/skip_me/**",
    ]);
    assert_eq!(code, 0, "scan all failed: stderr={stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["items_added"], 1);
    assert_eq!(report["items_skipped"], 1);

    let conn = Connection::open(&db).unwrap();
    let rows: Vec<(String, i64, i64)> = {
        let mut stmt = conn
            .prepare("SELECT name, category, status FROM Images ORDER BY name")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert_eq!(
        rows,
        vec![("a.png".to_string(), 1, 1), ("clip.mp4".to_string(), 2, 1)]
    );

    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "scan",
        root_str,
        "--include-hidden",
        "--ignore",
        "**/skip_me/**",
    ]);
    assert_eq!(code, 0, "scan include-hidden failed: stderr={stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["items_added"], 1);
}

fn build_minimal_jpeg_with_exif() -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II\x2A\x00\x08\x00\x00\x00");

    let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, val: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&ty.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&val.to_le_bytes());
    };

    let ifd0_count: u16 = 5;
    tiff.extend_from_slice(&ifd0_count.to_le_bytes());
    let mut data_off: u32 = 8 + 2 + u32::from(ifd0_count) * 12 + 4;
    let mut extra_data = Vec::new();

    let make = b"Fujifilm\0";
    let make_off = data_off;
    extra_data.extend_from_slice(make);
    data_off += make.len() as u32;

    let model = b"X-T5\0";
    let model_off = data_off;
    extra_data.extend_from_slice(model);
    data_off += model.len() as u32;

    let dt_orig = b"2026:05:01 12:30:00\0";
    let dt_off = data_off;
    extra_data.extend_from_slice(dt_orig);
    data_off += dt_orig.len() as u32;

    let fnum_off = data_off;
    extra_data.extend_from_slice(&28u32.to_le_bytes());
    extra_data.extend_from_slice(&10u32.to_le_bytes());
    data_off += 8;

    let exp_off = data_off;
    extra_data.extend_from_slice(&1u32.to_le_bytes());
    extra_data.extend_from_slice(&250u32.to_le_bytes());
    data_off += 8;

    let exif_ifd_off = data_off;
    let gps_ifd_off = exif_ifd_off + 54;
    let gps_data_off = gps_ifd_off + 2 + 4 * 12 + 4;

    push_entry(&mut tiff, 0x010F, 2, make.len() as u32, make_off);
    push_entry(&mut tiff, 0x0110, 2, model.len() as u32, model_off);
    push_entry(&mut tiff, 0x0112, 3, 1, 6);
    push_entry(&mut tiff, 0x8769, 4, 1, exif_ifd_off);
    push_entry(&mut tiff, 0x8825, 4, 1, gps_ifd_off);
    tiff.extend_from_slice(&0u32.to_le_bytes());

    tiff.extend_from_slice(&extra_data);
    assert_eq!(tiff.len() as u32, exif_ifd_off);

    tiff.extend_from_slice(&4u16.to_le_bytes());
    push_entry(&mut tiff, 0x829A, 5, 1, exp_off);
    push_entry(&mut tiff, 0x829D, 5, 1, fnum_off);
    push_entry(&mut tiff, 0x8827, 3, 1, 400);
    push_entry(&mut tiff, 0x9003, 2, dt_orig.len() as u32, dt_off);
    tiff.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(tiff.len() as u32, gps_ifd_off);

    let lat_off = gps_data_off;
    let lon_off = lat_off + 24;
    tiff.extend_from_slice(&4u16.to_le_bytes());
    push_entry(&mut tiff, 0x0001, 2, 2, u32::from_le_bytes(*b"N\0\0\0"));
    push_entry(&mut tiff, 0x0002, 5, 3, lat_off);
    push_entry(&mut tiff, 0x0003, 2, 2, u32::from_le_bytes(*b"E\0\0\0"));
    push_entry(&mut tiff, 0x0004, 5, 3, lon_off);
    tiff.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(tiff.len() as u32, lat_off);

    for (num, den) in [(35u32, 1u32), (40, 1), (30, 1), (139, 1), (46, 1), (0, 1)] {
        tiff.extend_from_slice(&num.to_le_bytes());
        tiff.extend_from_slice(&den.to_le_bytes());
    }

    let mut jpg = Vec::new();
    jpg.extend_from_slice(&[0xFF, 0xD8]);
    let app1_len = (2 + 6 + tiff.len()) as u16;
    jpg.extend_from_slice(&[0xFF, 0xE1]);
    jpg.extend_from_slice(&app1_len.to_be_bytes());
    jpg.extend_from_slice(b"Exif\0\0");
    jpg.extend_from_slice(&tiff);
    jpg.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x0C, 0x00, 0x10, 0x03, 0x01, 0x11, 0x00, 0x02, 0x11,
        0x00, 0x03, 0x11, 0x00,
    ]);
    jpg.extend_from_slice(&[0xFF, 0xD9]);
    jpg
}

fn build_minimal_tiff_with_xmp(xmp_xml: &str) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II\x2A\x00\x08\x00\x00\x00");
    // IFD0: ImageWidth (0x0100), ImageLength (0x0101), XMP tag 700 (0x02BC)
    let count: u16 = 3;
    tiff.extend_from_slice(&count.to_le_bytes());
    let xmp_off: u32 = 8 + 2 + u32::from(count) * 12 + 4;
    let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, cnt: u32, val: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&ty.to_le_bytes());
        buf.extend_from_slice(&cnt.to_le_bytes());
        buf.extend_from_slice(&val.to_le_bytes());
    };
    push_entry(&mut tiff, 0x0100, 4, 1, 320); // Width 320
    push_entry(&mut tiff, 0x0101, 4, 1, 240); // Height 240
    push_entry(&mut tiff, 0x02BC, 1, xmp_xml.len() as u32, xmp_off); // Tag 700 XMP
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.extend_from_slice(xmp_xml.as_bytes());
    tiff
}

fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

fn build_minimal_mp4() -> Vec<u8> {
    let ftyp = mp4_box(b"ftyp", b"mp42\x00\x00\x00\x00mp42isom");

    let mut mvhd_payload = vec![0u8; 96];
    mvhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
    mvhd_payload[16..20].copy_from_slice(&5000u32.to_be_bytes());
    let mvhd = mp4_box(b"mvhd", &mvhd_payload);

    let mut tkhd_payload = vec![0u8; 84];
    tkhd_payload[76..80].copy_from_slice(&(1920u32 << 16).to_be_bytes());
    tkhd_payload[80..84].copy_from_slice(&(1080u32 << 16).to_be_bytes());
    let tkhd = mp4_box(b"tkhd", &tkhd_payload);

    let mut mdhd_payload = vec![0u8; 24];
    mdhd_payload[12..16].copy_from_slice(&30000u32.to_be_bytes());
    let mdhd = mp4_box(b"mdhd", &mdhd_payload);

    let mut stsd_payload = vec![0u8; 8];
    stsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
    stsd_payload.extend_from_slice(&mp4_box(b"avc1", &[0u8; 8]));
    let stsd = mp4_box(b"stsd", &stsd_payload);

    let mut stts_payload = vec![0u8; 16];
    stts_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
    stts_payload[8..12].copy_from_slice(&150u32.to_be_bytes());
    stts_payload[12..16].copy_from_slice(&1000u32.to_be_bytes()); // 30000/1000 = 30.00 fps
    let stts = mp4_box(b"stts", &stts_payload);

    let mut stbl_payload = stsd;
    stbl_payload.extend_from_slice(&stts);
    let stbl = mp4_box(b"stbl", &stbl_payload);
    let minf = mp4_box(b"minf", &stbl);
    let mut mdia_payload = mdhd;
    mdia_payload.extend_from_slice(&minf);
    let mdia = mp4_box(b"mdia", &mdia_payload);

    let mut trak_payload = tkhd;
    trak_payload.extend_from_slice(&mdia);
    let trak = mp4_box(b"trak", &trak_payload);

    let mut moov_payload = mvhd;
    moov_payload.extend_from_slice(&trak);
    let moov = mp4_box(b"moov", &moov_payload);

    let mut mp4 = ftyp;
    mp4.extend_from_slice(&moov);
    mp4
}

#[test]
fn scan_extracts_exif_tiff_video_and_overlays_xmp_sidecar_with_max_mtime() {
    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("media");

    let jpg_path = root.join("tokyo/shot.jpg");
    write_file(&jpg_path, &build_minimal_jpeg_with_exif());

    // Embedded XMP in TIFF with element-form GPS + Make
    let tiff_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
          xmlns:tiff="http://ns.adobe.com/tiff/1.0/"
          xmlns:exif="http://ns.adobe.com/exif/1.0/">
  <rdf:Description>
   <tiff:Make>Leica</tiff:Make>
   <exif:GPSLatitude>48,51.40N</exif:GPSLatitude>
   <exif:GPSLongitude>2,21.10E</exif:GPSLongitude>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>"#;
    write_file(
        &root.join("tokyo/scan.tif"),
        &build_minimal_tiff_with_xmp(tiff_xmp),
    );

    let xmp_path = root.join("tokyo/shot.jpg.xmp");
    let xmp_body = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
          xmlns:xmp="http://ns.adobe.com/xap/1.0/"
          xmlns:dc="http://purl.org/dc/elements/1.1/"
          xmlns:digiKam="http://www.digikam.org/ns/1.0/">
  <rdf:Description xmp:Rating="4" digiKam:PickLabel="3" digiKam:ColorLabel="4">
   <digiKam:TagsList>
    <rdf:Seq>
     <rdf:li>Places/Japan/Tokyo</rdf:li>
     <rdf:li>Street</rdf:li>
    </rdf:Seq>
   </digiKam:TagsList>
   <dc:description>
    <rdf:Alt>
     <rdf:li xml:lang="x-default">Tokyo dusk</rdf:li>
    </rdf:Alt>
   </dc:description>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>"#;
    std::thread::sleep(std::time::Duration::from_secs(2));
    write_file(&xmp_path, xmp_body.as_bytes());

    let xmp_mtime_epoch = std::fs::metadata(&xmp_path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    write_file(&root.join("tokyo/clip.mp4"), &build_minimal_mp4());

    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db.to_str().unwrap(),
        "--json",
        "scan",
        root.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "scan failed: stdout={stdout} stderr={stderr}");

    let conn = Connection::open(&db).unwrap();

    struct InfoRow {
        id: i64,
        mod_date: String,
        rating: Option<i64>,
        creation: String,
        orientation: Option<i64>,
        width: Option<i64>,
        height: Option<i64>,
        format: Option<String>,
    }
    let info = conn
        .query_row(
            "SELECT Images.id, Images.modificationDate, ImageInformation.rating, ImageInformation.creationDate,
                    ImageInformation.orientation, ImageInformation.width, ImageInformation.height, ImageInformation.format
             FROM Images
             INNER JOIN ImageInformation ON ImageInformation.imageid = Images.id
             WHERE Images.name = 'shot.jpg'",
            [],
            |r| {
                Ok(InfoRow {
                    id: r.get(0)?,
                    mod_date: r.get(1)?,
                    rating: r.get(2)?,
                    creation: r.get(3)?,
                    orientation: r.get(4)?,
                    width: r.get(5)?,
                    height: r.get(6)?,
                    format: r.get(7)?,
                })
            },
        )
        .unwrap();

    let stored_epoch = chrono::DateTime::parse_from_rfc3339(&info.mod_date)
        .unwrap()
        .timestamp();
    assert!((stored_epoch - xmp_mtime_epoch).abs() <= 1);
    assert_eq!(info.rating, Some(4));
    assert_eq!(info.creation, "2026-05-01T12:30:00Z");
    assert_eq!(info.orientation, Some(6));
    assert_eq!(info.width, Some(16));
    assert_eq!(info.height, Some(12));
    assert_eq!(info.format.as_deref(), Some("JPG"));

    let (make, model, iso): (Option<String>, Option<String>, Option<i64>) = conn
        .query_row(
            "SELECT make, model, sensitivity FROM ImageMetadata WHERE imageid = ?1",
            [info.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(make.as_deref(), Some("Fujifilm"));
    assert_eq!(model.as_deref(), Some("X-T5"));
    assert_eq!(iso, Some(400));

    let (lat, lon): (f64, f64) = conn
        .query_row(
            "SELECT latitudeNumber, longitudeNumber FROM ImagePositions WHERE imageid = ?1",
            [info.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!((lat - 35.675).abs() < 1e-3);
    assert!((lon - 139.7666).abs() < 1e-3);

    let comment: String = conn
        .query_row(
            "SELECT comment FROM ImageComments WHERE imageid = ?1 AND type = 1",
            [info.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(comment, "Tokyo dusk");

    let tag_names: Vec<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT Tags.name FROM Tags
                 INNER JOIN ImageTags ON ImageTags.tagid = Tags.id
                 WHERE ImageTags.imageid = ?1
                 ORDER BY Tags.name",
            )
            .unwrap();
        stmt.query_map([info.id], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert_eq!(
        tag_names,
        vec![
            "Color Label Green".to_string(),
            "Pick Label Accepted".to_string(),
            "Street".to_string(),
            "Tokyo".to_string(),
        ]
    );

    // Verify TIFF element-form XMP + dimensions
    let (tw, th, tfmt, tmake, tlat): (i64, i64, String, String, f64) = conn
        .query_row(
            "SELECT ImageInformation.width, ImageInformation.height, ImageInformation.format,
                    ImageMetadata.make, ImagePositions.latitudeNumber
             FROM Images
             INNER JOIN ImageInformation ON ImageInformation.imageid = Images.id
             INNER JOIN ImageMetadata ON ImageMetadata.imageid = Images.id
             INNER JOIN ImagePositions ON ImagePositions.imageid = Images.id
             WHERE Images.name = 'scan.tif'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(
        (tw, th, tfmt.as_str(), tmake.as_str()),
        (320, 240, "TIFF", "Leica")
    );
    assert!((tlat - 48.8566).abs() < 1e-2);

    // Verify VideoMetadata for clip.mp4
    let (vw, vh, vdur, vfps, vcodec): (i64, i64, String, String, String) = conn
        .query_row(
            "SELECT ImageInformation.width, ImageInformation.height, VideoMetadata.duration, VideoMetadata.frameRate, VideoMetadata.videoCodec
             FROM Images
             INNER JOIN ImageInformation ON ImageInformation.imageid = Images.id
             INNER JOIN VideoMetadata ON VideoMetadata.imageid = Images.id
             WHERE Images.name = 'clip.mp4'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(
        (vw, vh, vdur.as_str(), vfps.as_str(), vcodec.as_str()),
        (1920, 1080, "5000", "30.00", "avc1")
    );

    // Updating sidecar by removing Street + comment triggers stale cleanup on rescan
    let updated_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
          xmlns:xmp="http://ns.adobe.com/xap/1.0/"
          xmlns:digiKam="http://www.digikam.org/ns/1.0/">
  <rdf:Description xmp:Rating="5">
   <digiKam:TagsList><rdf:Seq><rdf:li>Places/Japan/Tokyo</rdf:li></rdf:Seq></digiKam:TagsList>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>"#;
    std::thread::sleep(std::time::Duration::from_secs(2));
    write_file(&xmp_path, updated_xmp.as_bytes());
    let (code, _, stderr) =
        run_cli(&["--db", db.to_str().unwrap(), "scan", root.to_str().unwrap()]);
    assert_eq!(code, 0, "rescan after sidecar edit failed: stderr={stderr}");

    let comment_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ImageComments WHERE imageid = ?1",
            [info.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        comment_count, 0,
        "stale comment should be cleared on rescan"
    );
    let street_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ImageTags INNER JOIN Tags ON Tags.id = ImageTags.tagid WHERE imageid = ?1 AND Tags.name = 'Street'",
            [info.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(street_count, 0, "removed tag should be cleared on rescan");
}

#[test]
fn scan_incremental_full_rescan_and_missing_item_obsolete_vs_prune() {
    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("inc_lib");

    let keep_path = root.join("keep.jpg");
    let modify_path = root.join("modify.png");
    let delete_path = root.join("gone.png");
    write_file(&keep_path, &build_minimal_jpeg_with_exif());
    write_file(&modify_path, &minimal_png());
    write_file(&delete_path, &minimal_png());

    let db_str = db.to_str().unwrap();
    let root_str = root.to_str().unwrap();

    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "scan", root_str]);
    assert_eq!(code, 0, "stderr={stderr}");
    let r1: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(r1["items_added"], 3);

    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "scan", root_str]);
    assert_eq!(code, 0, "stderr={stderr}");
    let r2: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(r2["items_skipped"], 3);
    assert_eq!(r2["items_added"], 0);
    assert_eq!(r2["items_updated"], 0);

    std::thread::sleep(std::time::Duration::from_secs(2));
    write_file(&modify_path, &build_minimal_jpeg_with_exif());
    std::fs::remove_file(&delete_path).unwrap();

    let (code, stdout, stderr) = run_cli(&["--db", db_str, "--json", "scan", root_str]);
    assert_eq!(code, 0, "stderr={stderr}");
    let r3: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(r3["items_skipped"], 1);
    assert_eq!(r3["items_updated"], 1);
    assert_eq!(r3["items_obsoleted"], 1);
    assert_eq!(r3["items_pruned"], 0);

    {
        let conn = Connection::open(&db).unwrap();
        let status: i64 = conn
            .query_row(
                "SELECT status FROM Images WHERE name = 'gone.png'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, 3);
    }

    let (code, stdout, stderr) =
        run_cli(&["--db", db_str, "--json", "scan", root_str, "--full-rescan"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let r4: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(r4["items_skipped"], 0);
    assert_eq!(r4["items_updated"], 2);

    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db_str,
        "--json",
        "scan",
        root_str,
        "--prune-missing",
    ]);
    assert_eq!(code, 0, "stderr={stderr}");
    let r5: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(r5["items_pruned"], 1);

    let conn = Connection::open(&db).unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM Images WHERE name = 'gone.png'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

struct StubFallback {
    available: bool,
    fail_with: Option<&'static str>,
    calls: AtomicUsize,
}

impl MetadataFallback for StubFallback {
    fn is_available(&self) -> bool {
        self.available
    }

    fn extract(&self, _path: &Path) -> Result<ExtractedMetadata, CliError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(msg) = self.fail_with {
            return Err(CliError::Other(msg.to_string()));
        }
        Ok(ExtractedMetadata {
            make: Some("StubCamera".to_string()),
            model: Some("StubRAW".to_string()),
            width: Some(6000),
            height: Some(4000),
            ..Default::default()
        })
    }
}

#[test]
fn metadata_fallback_seam_respects_default_no_exiftool_exiftool_only_and_errors() {
    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("raws");
    write_file(&root.join("native.png"), &minimal_png());
    write_file(&root.join("photo.cr2"), b"fake raw bytes");

    let base_opts = |no_exiftool: bool, exiftool_only: bool| ScanOptions {
        db_path: db.clone(),
        root_path: root.clone(),
        media: MediaFilter::All,
        full_rescan: true,
        no_exiftool,
        exiftool_only,
        prune_missing: false,
        ignore_globs: vec![],
        include_hidden: false,
        jobs: Some(1),
        force: false,
        progress: digikam_cli::scanner::ProgressStyle::None,
    };

    // 1. --no-exiftool skips fallback
    let stub = StubFallback {
        available: true,
        fail_with: None,
        calls: AtomicUsize::new(0),
    };
    let mut err_buf = Vec::new();
    let r1 = run_scan_with_fallback(&base_opts(true, false), Some(&stub), &mut err_buf).unwrap();
    assert_eq!(stub.calls.load(Ordering::SeqCst), 0);
    assert!(!r1.exiftool_used);

    // 2. Default mode uses fallback ONLY for photo.cr2 and normalizes format to RAW-CR2
    let stub = StubFallback {
        available: true,
        fail_with: None,
        calls: AtomicUsize::new(0),
    };
    let r2 = run_scan_with_fallback(&base_opts(false, false), Some(&stub), &mut err_buf).unwrap();
    assert_eq!(stub.calls.load(Ordering::SeqCst), 1);
    assert!(r2.exiftool_used);

    let conn = Connection::open(&db).unwrap();
    let (make, w, h, fmt): (String, i64, i64, String) = conn
        .query_row(
            "SELECT ImageMetadata.make, ImageInformation.width, ImageInformation.height, ImageInformation.format
             FROM Images
             INNER JOIN ImageMetadata ON ImageMetadata.imageid = Images.id
             INNER JOIN ImageInformation ON ImageInformation.imageid = Images.id
             WHERE Images.name = 'photo.cr2'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        (make.as_str(), w, h, fmt.as_str()),
        ("StubCamera", 6000, 4000, "RAW-CR2")
    );

    // 3. --exiftool-only routes BOTH items through fallback
    let stub = StubFallback {
        available: true,
        fail_with: None,
        calls: AtomicUsize::new(0),
    };
    let r3 = run_scan_with_fallback(&base_opts(false, true), Some(&stub), &mut err_buf).unwrap();
    assert_eq!(stub.calls.load(Ordering::SeqCst), 2);
    assert!(r3.exiftool_used);

    // 4. Fallback timeout/error logs warning and indexes file in default mode, fails in --exiftool-only
    let failing = StubFallback {
        available: true,
        fail_with: Some("exiftool timed out after 30s"),
        calls: AtomicUsize::new(0),
    };
    err_buf.clear();
    let r4 =
        run_scan_with_fallback(&base_opts(false, false), Some(&failing), &mut err_buf).unwrap();
    assert_eq!(r4.warnings, 1);
    assert!(String::from_utf8_lossy(&err_buf).contains("timed out"));

    let err =
        run_scan_with_fallback(&base_opts(false, true), Some(&failing), &mut err_buf).unwrap_err();
    assert_ne!(err.exit_code(), 0);

    // 5. Absent exiftool: default mode succeeds with 0 errors; --exiftool-only fails
    let absent = StubFallback {
        available: false,
        fail_with: None,
        calls: AtomicUsize::new(0),
    };
    let r5 = run_scan_with_fallback(&base_opts(false, false), Some(&absent), &mut err_buf).unwrap();
    assert!(!r5.exiftool_used);
    assert_eq!(r5.warnings, 0);

    let err =
        run_scan_with_fallback(&base_opts(false, true), Some(&absent), &mut err_buf).unwrap_err();
    assert_ne!(err.exit_code(), 0);
}

#[test]
fn scan_records_digikam_compatible_album_root_case_sensitivity() {
    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("case_root");
    write_file(&root.join("shot.png"), &minimal_png());

    let db_str = db.to_str().unwrap();
    let (code, stdout, stderr) =
        run_cli(&["--db", db_str, "--json", "scan", root.to_str().unwrap()]);
    assert_eq!(code, 0, "scan failed: stdout={stdout} stderr={stderr}");

    // digiKam CollectionLocation::CaseSensitivity: CaseInsensitive = 1, CaseSensitive = 2
    let expected: i64 = if cfg!(target_os = "macos") { 1 } else { 2 };

    let conn = Connection::open(&db).unwrap();
    let persisted: i64 = conn
        .query_row("SELECT caseSensitivity FROM AlbumRoots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        persisted, expected,
        "AlbumRoots.caseSensitivity must match digiKam CollectionLocation::CaseSensitivity"
    );

    let (code, albums_out, albums_err) = run_cli(&["--db", db_str, "--json", "albums"]);
    assert_eq!(code, 0, "albums failed: stderr={albums_err}");
    let albums_json: Value = serde_json::from_str(&albums_out).unwrap();
    assert_eq!(
        albums_json["collection_roots"][0]["case_sensitivity"],
        expected
    );
}

#[cfg(unix)]
fn install_stay_open_exiftool_stub(
    stub_dir: &Path,
    spawn_log: Option<&Path>,
    execute_body: &str,
) -> std::ffi::OsString {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(stub_dir).unwrap();
    let spawn_line = spawn_log
        .map(|p| format!("echo \"spawn\" >> \"{}\"\n", p.display()))
        .unwrap_or_default();
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "-ver" ]; then
    echo "12.76"
    exit 0
fi
{spawn_line}file=""
while IFS= read -r line; do
    case "$line" in
        -stay_open) IFS= read -r next; [ "$next" = "False" ] && exit 0 ;;
        -json|-n) ;;
        -execute*)
            id="${{line#-execute}}"
{execute_body}
            ;;
        *) file="$line" ;;
    esac
done
"#
    );
    let path = stub_dir.join("exiftool");
    std::fs::write(&path, script).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();

    let orig = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![stub_dir.to_path_buf()];
    paths.extend(std::env::split_paths(&orig));
    std::env::join_paths(paths).unwrap()
}

#[cfg(unix)]
fn run_bin_with_env(args: &[&str], envs: &[(&str, &std::ffi::OsStr)]) -> std::process::Output {
    let bin = env!("CARGO_BIN_EXE_digikam-cli");
    let mut cmd = std::process::Command::new(bin);
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

#[cfg(unix)]
#[test]
fn stub_exiftool_extracts_raw_video_gps_comments_tags_and_labels() {
    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("stub_happy");
    write_file(&root.join("photo.cr2"), b"fake raw cr2 payload");
    write_file(&root.join("clip.mkv"), b"fake mkv video payload");

    let stub_dir = tmp.path().join("bin");
    let spawn_log = tmp.path().join("spawns.log");
    let execute_body = r#"            case "$file" in
                *photo.cr2)
                    cat <<'JSON'
[{
  "ImageWidth": 6000.0,
  "ImageHeight": "4000",
  "Orientation": 6,
  "Rating": 5,
  "DateTimeOriginal": "2026:06:15 09:45:12",
  "DateTimeDigitized": "2026:06:15 09:45:13",
  "Make": "Canon",
  "Model": "EOS R5",
  "LensModel": "RF 50mm F1.2L",
  "FNumber": "1.4",
  "FocalLength": 50.0,
  "FocalLengthIn35mmFormat": 50,
  "ExposureTime": 0.004,
  "ExposureProgram": 3,
  "ExposureMode": 0,
  "ISO": "800",
  "Flash": 16,
  "WhiteBalance": 0,
  "MeteringMode": 5,
  "Description": "Golden hour portrait",
  "Headline": "Summer Walk",
  "Title": 2026,
  "TagsList": ["People/Alice", "Places/Kyoto"],
  "Subject": "Places/Kyoto, Portrait",
  "PickLabel": 3,
  "ColorLabel": 2,
  "GPSLatitude": 35.0116,
  "GPSLongitude": -135.7681,
  "GPSAltitude": 55.5
}]
JSON
                    echo "{ready$id}"
                    ;;
                *clip.mkv)
                    cat <<'JSON'
[{
  "ImageWidth": 3840,
  "ImageHeight": 2160,
  "CreateDate": "2026-06-15T10:00:00Z",
  "Duration": 12.345,
  "VideoFrameRate": 29.97,
  "CompressorID": "h265",
  "AudioFormat": "aac"
}]
JSON
                    echo "{ready$id}"
                    ;;
            esac"#;
    let path_env = install_stay_open_exiftool_stub(&stub_dir, Some(&spawn_log), execute_body);

    let out = run_bin_with_env(
        &[
            "--db",
            db.to_str().unwrap(),
            "--json",
            "scan",
            root.to_str().unwrap(),
            "--jobs",
            "1",
        ],
        &[("PATH", &path_env)],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout={stdout} stderr={stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["exiftool_used"], true);
    assert_eq!(report["warnings"], 0);
    assert_eq!(report["items_added"], 2);

    // Persistent worker handles both files in a single process spawn
    let spawns = std::fs::read_to_string(&spawn_log).unwrap();
    assert_eq!(
        spawns.lines().count(),
        1,
        "expected persistent worker reuse"
    );

    let conn = Connection::open(&db).unwrap();
    let (photo_id, w, h, rating, fmt): (i64, i64, i64, i64, String) = conn
        .query_row(
            "SELECT Images.id, ImageInformation.width, ImageInformation.height, ImageInformation.rating, ImageInformation.format
             FROM Images INNER JOIN ImageInformation ON ImageInformation.imageid = Images.id
             WHERE Images.name = 'photo.cr2'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!((w, h, rating, fmt.as_str()), (6000, 4000, 5, "RAW-CR2"));

    let (make, model, lens, fnum, iso): (String, String, String, f64, i64) = conn
        .query_row(
            "SELECT make, model, lens, aperture, sensitivity FROM ImageMetadata WHERE imageid = ?1",
            [photo_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(
        (make.as_str(), model.as_str(), lens.as_str(), iso),
        ("Canon", "EOS R5", "RF 50mm F1.2L", 800)
    );
    assert!((fnum - 1.4).abs() < 1e-6);

    let (lat_num, lon_num, alt): (f64, f64, f64) = conn
        .query_row(
            "SELECT latitudeNumber, longitudeNumber, altitude FROM ImagePositions WHERE imageid = ?1",
            [photo_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert!((lat_num - 35.0116).abs() < 1e-4);
    assert!((lon_num - (-135.7681)).abs() < 1e-4);
    assert!((alt - 55.5).abs() < 1e-4);

    let comment_cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ImageComments WHERE imageid = ?1",
            [photo_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(comment_cnt, 3);

    let tag_names: Vec<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT Tags.name FROM Tags
                 INNER JOIN ImageTags ON ImageTags.tagid = Tags.id
                 WHERE ImageTags.imageid = ?1
                 ORDER BY Tags.name",
            )
            .unwrap();
        stmt.query_map([photo_id], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert_eq!(
        tag_names,
        vec![
            "Alice",
            "Color Label Orange",
            "Kyoto",
            "Pick Label Accepted",
            "Portrait",
        ]
    );

    let (dur, fps, vcodec, acodec): (String, String, String, String) = conn
        .query_row(
            "SELECT VideoMetadata.duration, VideoMetadata.frameRate, VideoMetadata.videoCodec, VideoMetadata.audioCompressor
             FROM Images INNER JOIN VideoMetadata ON VideoMetadata.imageid = Images.id
             WHERE Images.name = 'clip.mkv'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        (dur.as_str(), fps.as_str(), vcodec.as_str(), acodec.as_str()),
        ("12345", "29.97", "h265", "aac")
    );
}

#[cfg(unix)]
#[test]
fn stub_exiftool_handles_malformed_json_and_unexpected_stdout() {
    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("malformed_raws");
    for name in ["a.cr2", "b.cr2", "c.cr2", "d.cr2"] {
        write_file(&root.join(name), b"fake raw bytes");
    }

    let stub_dir = tmp.path().join("bin");
    let queries = tmp.path().join("queries.log");
    let execute_body = format!(
        r#"            echo "q" >> "{queries}"
            qnum=$(wc -l < "{queries}" | tr -d ' ')
            if [ "$qnum" -eq 1 ]; then
                echo "{{corrupt json"
            elif [ "$qnum" -eq 2 ]; then
                echo '{{"unexpected":"object"}}'
            elif [ "$qnum" -eq 3 ]; then
                echo '[]'
            else
                echo '[{{"Make":"RecoveredAfterJsonErr"}}]'
            fi
            echo "{{ready$id}}""#,
        queries = queries.display()
    );
    let path_env = install_stay_open_exiftool_stub(&stub_dir, None, &execute_body);

    // 1. --exiftool-only fails cleanly with structured JSON error and rolls back all items
    let fail_out = run_bin_with_env(
        &[
            "--db",
            db.to_str().unwrap(),
            "--json",
            "scan",
            root.to_str().unwrap(),
            "--exiftool-only",
            "--jobs",
            "1",
        ],
        &[("PATH", &path_env)],
    );
    assert!(
        !fail_out.status.success(),
        "--exiftool-only must abort on malformed JSON"
    );
    let err_stderr = String::from_utf8_lossy(&fail_out.stderr);
    let err_json: Value = serde_json::from_str(err_stderr.trim()).unwrap();
    assert_eq!(err_json["code"], "INTERNAL_ERROR");
    assert!(
        err_json["error"]
            .as_str()
            .unwrap()
            .contains("Invalid exiftool JSON output"),
        "stderr={err_stderr}"
    );
    {
        let conn = Connection::open(&db).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM Images", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            count, 0,
            "failed --exiftool-only scan must leave 0 partial rows"
        );
    }

    // Reset query counter and test default mode (degrades gracefully with warning & recovers)
    std::fs::remove_file(&queries).unwrap();
    let ok_out = run_bin_with_env(
        &[
            "--db",
            db.to_str().unwrap(),
            "--json",
            "scan",
            root.to_str().unwrap(),
            "--jobs",
            "1",
        ],
        &[("PATH", &path_env)],
    );
    let stdout = String::from_utf8_lossy(&ok_out.stdout);
    let stderr = String::from_utf8_lossy(&ok_out.stderr);
    assert!(ok_out.status.success(), "stdout={stdout} stderr={stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["items_added"], 4);
    assert_eq!(report["warnings"], 1, "stderr={stderr}");
    assert!(
        stderr.contains("Invalid exiftool JSON output"),
        "stderr={stderr}"
    );

    let conn = Connection::open(&db).unwrap();
    let recovered: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ImageMetadata WHERE make = 'RecoveredAfterJsonErr'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(recovered, 1);
}

#[cfg(unix)]
#[test]
fn stub_exiftool_mid_batch_crash_respawns_and_continues() {
    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("crash_raws");
    for name in ["a.cr2", "b.cr2", "c.cr2"] {
        write_file(&root.join(name), b"fake raw bytes");
    }

    let stub_dir = tmp.path().join("bin");
    let spawns = tmp.path().join("spawns.log");
    let queries = tmp.path().join("queries.log");
    let execute_body = format!(
        r#"            echo "q" >> "{queries}"
            qnum=$(wc -l < "{queries}" | tr -d ' ')
            if [ "$qnum" -eq 2 ]; then
                # Crash mid-batch without emitting sentinel
                exit 42
            fi
            echo "[{{\"Make\":\"Make$qnum\"}}]"
            echo "{{ready$id}}""#,
        queries = queries.display()
    );
    let path_env = install_stay_open_exiftool_stub(&stub_dir, Some(&spawns), &execute_body);

    let out = run_bin_with_env(
        &[
            "--db",
            db.to_str().unwrap(),
            "--json",
            "scan",
            root.to_str().unwrap(),
            "--jobs",
            "1",
        ],
        &[("PATH", &path_env)],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout={stdout} stderr={stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["items_added"], 3);
    assert_eq!(report["warnings"], 1, "stderr={stderr}");
    assert!(
        stderr.contains("terminated unexpectedly"),
        "expected termination warning in stderr, got: {stderr}"
    );

    let spawn_count = std::fs::read_to_string(&spawns).unwrap().lines().count();
    assert_eq!(
        spawn_count, 2,
        "expected fresh worker spawn after mid-batch crash"
    );

    let conn = Connection::open(&db).unwrap();
    let mut makes: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT make FROM ImageMetadata ORDER BY make")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    makes.sort();
    assert_eq!(makes, vec!["Make1", "Make3"]);

    // Verify missing exiftool on PATH causes --exiftool-only to fail with exit code 4
    let empty_bin = tmp.path().join("empty_bin");
    std::fs::create_dir_all(&empty_bin).unwrap();
    let missing_out = run_bin_with_env(
        &[
            "--db",
            db.to_str().unwrap(),
            "scan",
            root.to_str().unwrap(),
            "--exiftool-only",
        ],
        &[("PATH", empty_bin.as_os_str())],
    );
    assert_eq!(missing_out.status.code(), Some(4));
}

#[cfg(unix)]
#[test]
fn stub_exiftool_timeout_kills_hung_worker_and_recovers_on_next_item() {
    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("timeout_raws");
    write_file(&root.join("01_hang.cr2"), b"fake raw 1");
    write_file(&root.join("02_fast.cr2"), b"fake raw 2");

    let stub_dir = tmp.path().join("bin");
    let state_file = tmp.path().join("invocations.log");
    let query_file = tmp.path().join("queries.log");
    let execute_body = format!(
        r#"            echo "q" >> "{queries}"
            qnum=$(wc -l < "{queries}" | tr -d ' ')
            if [ "$qnum" -eq 1 ]; then
                sleep 3
                echo '[{{"Make":"TooLate"}}]'
                echo "{{ready$id}}"
            else
                echo '[{{"Make":"RecoveredCam","Model":"M2","ImageWidth":4000,"ImageHeight":3000}}]'
                echo "{{ready$id}}"
            fi"#,
        queries = query_file.display()
    );
    let path_env = install_stay_open_exiftool_stub(&stub_dir, Some(&state_file), &execute_body);

    let start = std::time::Instant::now();
    let out = run_bin_with_env(
        &[
            "--db",
            db.to_str().unwrap(),
            "--json",
            "scan",
            root.to_str().unwrap(),
            "--jobs",
            "1",
        ],
        &[
            ("PATH", &path_env),
            (
                "DIGIKAM_CLI_EXIFTOOL_TIMEOUT_MS",
                std::ffi::OsStr::new("200"),
            ),
        ],
    );
    let elapsed = start.elapsed();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "default scan should degrade gracefully on timeout: stdout={stdout} stderr={stderr}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "scan should abort hung exiftool quickly via DIGIKAM_CLI_EXIFTOOL_TIMEOUT_MS, took {elapsed:?}"
    );
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["warnings"], 1, "stderr={stderr}");
    assert!(
        stderr.contains("timed out") && stderr.contains("200ms"),
        "expected timeout duration in stderr, got: {stderr}"
    );

    let spawns = std::fs::read_to_string(&state_file).unwrap();
    assert!(
        spawns.lines().count() >= 2,
        "expected worker respawn after timeout, spawns={spawns:?}"
    );

    let conn = Connection::open(&db).unwrap();
    let recovered_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ImageMetadata WHERE make = 'RecoveredCam'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(recovered_count, 1);
}

#[ignore = "Tier 3: requires host exiftool binary"]
#[test]
fn live_exiftool_integration_when_installed() {
    let has_exiftool = std::process::Command::new("exiftool")
        .arg("-ver")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_exiftool {
        eprintln!("skipping live_exiftool_integration_when_installed: exiftool not on PATH");
        return;
    }

    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("live");
    write_file(&root.join("shot.jpg"), &build_minimal_jpeg_with_exif());

    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db.to_str().unwrap(),
        "--json",
        "scan",
        root.to_str().unwrap(),
        "--exiftool-only",
    ]);
    assert_eq!(code, 0, "stderr={stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["exiftool_used"], true);
}

#[test]
fn scan_progress_writes_to_stderr_respecting_mode_tty_and_quiet() {
    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("progress_corpus");
    for i in 0..5 {
        write_file(&root.join(format!("img_{i}.png")), &minimal_png());
    }

    // 1. Default (--progress auto) on non-TTY emits no progress to stderr.
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db.to_str().unwrap(),
        "--json",
        "scan",
        root.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(
        stderr.is_empty(),
        "non-TTY auto mode should keep stderr clean, got: {stderr:?}"
    );
    let r1: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(r1["items_added"], 5);

    // 2. --progress always on non-TTY writes progress lines to stderr while keeping JSON stdout pure.
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db.to_str().unwrap(),
        "--json",
        "scan",
        root.to_str().unwrap(),
        "--full-rescan",
        "--progress",
        "always",
    ]);
    assert_eq!(code, 0, "stderr={stderr}");
    let r2: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(r2["items_updated"], 5);
    assert!(
        stderr.contains("Scanning:") && stderr.contains("5/5"),
        "expected progress summary in stderr, got: {stderr:?}"
    );
    assert!(
        !stderr.contains('\r'),
        "non-TTY --progress always should use newline updates, not CR: {stderr:?}"
    );

    // 3. TTY auto mode writes CR-based progress to stderr and clears the line.
    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    let code = digikam_cli::run_with_tty(
        [
            "digikam-cli",
            "--db",
            db.to_str().unwrap(),
            "--json",
            "scan",
            root.to_str().unwrap(),
            "--full-rescan",
        ],
        Cursor::new(Vec::<u8>::new()),
        &mut stdout_buf,
        &mut stderr_buf,
        true,
    );
    let stdout = String::from_utf8(stdout_buf).unwrap();
    let stderr = String::from_utf8(stderr_buf).unwrap();
    assert_eq!(code, 0, "stderr={stderr}");
    let r3: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(r3["items_updated"], 5);
    assert!(
        stderr.contains('\r') && stderr.contains("Scanning:"),
        "expected TTY CR progress in stderr, got: {stderr:?}"
    );

    // 4. --progress never and --quiet suppress progress even on TTY.
    for extra in [&["--progress", "never"][..], &["--quiet"][..]] {
        let mut args = vec![
            "digikam-cli",
            "--db",
            db.to_str().unwrap(),
            "scan",
            root.to_str().unwrap(),
            "--full-rescan",
        ];
        args.extend_from_slice(extra);
        let mut stdout_buf = Vec::new();
        let mut stderr_buf = Vec::new();
        let code = digikam_cli::run_with_tty(
            args,
            Cursor::new(Vec::<u8>::new()),
            &mut stdout_buf,
            &mut stderr_buf,
            true,
        );
        let stderr = String::from_utf8(stderr_buf).unwrap();
        assert_eq!(code, 0, "stderr={stderr}");
        assert!(
            stderr.is_empty(),
            "expected empty stderr for {extra:?} on TTY, got: {stderr:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn scan_sigint_stops_safely_saves_completed_chunk_and_resumes_on_rerun() {
    let tmp = TempDir::new().unwrap();
    let db = init_db(&tmp);
    let root = tmp.path().join("sigint_corpus");
    let png = minimal_png();
    for i in 0..260 {
        let mut bytes = png.clone();
        bytes.extend_from_slice(format!("item-{i:03}").as_bytes());
        write_file(&root.join(format!("img_{i:03}.png")), &bytes);
    }

    let stub_dir = tmp.path().join("bin");
    let counter_file = tmp.path().join("count.txt");
    let marker_file = tmp.path().join("ready.marker");
    let execute_body = format!(
        r#"            n=0
            if [ -f "{counter}" ]; then
                n=$(cat "{counter}")
            fi
            n=$((n + 1))
            printf '%s' "$n" > "{counter}"
            if [ "$n" -eq 252 ]; then
                printf 'ready' > "{marker}"
                sleep 3
            fi
            printf '[{{}}]\n'
            echo "{{ready$id}}""#,
        counter = counter_file.display(),
        marker = marker_file.display(),
    );
    let path_env = install_stay_open_exiftool_stub(&stub_dir, None, &execute_body);

    let child = std::process::Command::new(env!("CARGO_BIN_EXE_digikam-cli"))
        .args([
            "--db",
            db.to_str().unwrap(),
            "scan",
            root.to_str().unwrap(),
            "--exiftool-only",
            "--jobs",
            "1",
            "--progress",
            "always",
        ])
        .env("PATH", &path_env)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn digikam-cli scan");

    // Wait for chunk 1 (250 items) to commit and item 252 to reach the stub pause.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !marker_file.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for scan to reach chunk 2"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // Send real SIGINT (Ctrl-C) to the scan process.
    let pid = child.id() as libc::pid_t;
    unsafe {
        assert_eq!(libc::kill(pid, libc::SIGINT), 0, "failed to send SIGINT");
    }

    let out = child.wait_with_output().expect("wait for scan child");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "interrupted scan should exit non-zero, stderr={stderr}"
    );
    assert!(
        stderr.contains("Scanning:")
            && stderr.contains("interrupted by signal")
            && stderr.contains("resume"),
        "expected progress + safe interrupt/resume message in stderr, got: {stderr}"
    );

    let conn = Connection::open(&db).unwrap();
    let saved_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM Images WHERE status = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(
        (250..260).contains(&saved_count),
        "expected at least first chunk (250) saved and fewer than 260, got {saved_count}"
    );

    // Catalog must remain healthy after Ctrl-C.
    let (doc_code, doc_out, doc_err) = run_cli(&["--db", db.to_str().unwrap(), "--json", "doctor"]);
    assert_eq!(doc_code, 0, "doctor failed: {doc_out} {doc_err}");
    let doc_json: Value = serde_json::from_str(&doc_out).unwrap();
    assert_eq!(doc_json["healthy"], true);

    // Resume by re-running scan normally: already-saved items are skipped, rest are added.
    let (code, stdout, stderr) = run_cli(&[
        "--db",
        db.to_str().unwrap(),
        "--json",
        "scan",
        root.to_str().unwrap(),
        "--no-exiftool",
    ]);
    assert_eq!(
        code, 0,
        "resume scan failed: stdout={stdout} stderr={stderr}"
    );
    let resumed: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(resumed["items_skipped"].as_i64().unwrap(), saved_count);
    assert_eq!(resumed["items_added"].as_i64().unwrap(), 260 - saved_count);

    let final_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM Images WHERE status = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(final_count, 260);
}
