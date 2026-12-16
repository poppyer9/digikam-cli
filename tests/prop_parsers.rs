use proptest::prelude::*;

use digikam_cli::fingerprint::compute_unique_hash_v3_bytes;
use digikam_cli::metadata::image::extract_image_metadata_bytes;
use digikam_cli::metadata::video::extract_video_metadata_bytes;
use digikam_cli::metadata::xmp::parse_xmp_bytes;

fn prop_config(default_cases: u32) -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|&c| c > 0)
        .unwrap_or(default_cases);
    ProptestConfig {
        cases,
        ..ProptestConfig::default()
    }
}

fn jpeg_like_strategy() -> impl Strategy<Value = Vec<u8>> {
    (
        prop::collection::vec(any::<u8>(), 0..256),
        prop::collection::vec(any::<u8>(), 0..256),
    )
        .prop_map(|(app1, app13)| {
            let mut buf = vec![0xFF, 0xD8, 0xFF, 0xE1];
            let l1 = (app1.len().min(60000) + 2) as u16;
            buf.extend_from_slice(&l1.to_be_bytes());
            buf.extend_from_slice(&app1[..app1.len().min(60000)]);
            buf.extend_from_slice(&[0xFF, 0xED]);
            let l2 = (app13.len().min(60000) + 2) as u16;
            buf.extend_from_slice(&l2.to_be_bytes());
            buf.extend_from_slice(&app13[..app13.len().min(60000)]);
            buf.extend_from_slice(&[0xFF, 0xD9]);
            buf
        })
}

fn png_like_strategy() -> impl Strategy<Value = Vec<u8>> {
    (any::<[u8; 4]>(), prop::collection::vec(any::<u8>(), 0..256)).prop_map(|(chunk_len, body)| {
        let mut buf = b"\x89PNG\r\n\x1a\n".to_vec();
        buf.extend_from_slice(&chunk_len);
        buf.extend_from_slice(b"iTXt");
        buf.extend_from_slice(&body);
        buf
    })
}

fn tiff_like_strategy() -> impl Strategy<Value = Vec<u8>> {
    (any::<bool>(), prop::collection::vec(any::<u8>(), 0..256)).prop_map(|(le, rest)| {
        let mut buf = if le {
            b"II*\x00".to_vec()
        } else {
            b"MM\x00*".to_vec()
        };
        buf.extend_from_slice(&rest);
        buf
    })
}

fn mp4_like_strategy() -> impl Strategy<Value = Vec<u8>> {
    let box_kinds = prop::sample::select(vec![
        *b"ftyp", *b"moov", *b"trak", *b"mdia", *b"minf", *b"stbl", *b"mvhd", *b"tkhd", *b"mdhd",
        *b"stsd", *b"stts", *b"free", *b"wide", *b"mdat",
    ]);
    prop::collection::vec(
        (
            any::<u32>(),
            box_kinds,
            prop::collection::vec(any::<u8>(), 0..96),
        ),
        1..8,
    )
    .prop_map(|boxes| {
        let mut out = vec![0, 0, 0, 12];
        out.extend_from_slice(b"ftyp");
        out.extend_from_slice(b"isom");
        for (sz, kind, payload) in boxes {
            out.extend_from_slice(&sz.to_be_bytes());
            out.extend_from_slice(&kind);
            out.extend_from_slice(&payload);
        }
        out
    })
}

fn xmp_like_strategy() -> impl Strategy<Value = Vec<u8>> {
    let attrs = prop::sample::select(vec![
        "xmp:Rating",
        "digiKam:PickLabel",
        "digiKam:ColorLabel",
        "tiff:Orientation",
        "exif:GPSLatitude",
        "exif:GPSLongitude",
        "exif:DateTimeOriginal",
    ]);
    (attrs, ".*", ".*", ".*").prop_map(|(attr, val, tag, desc)| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:digiKam="http://www.digikam.org/ns/1.0/" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/"><rdf:Description {attr}="{val}"><dc:description><rdf:Alt><rdf:li xml:lang="x-default">{desc}</rdf:li></rdf:Alt></dc:description><digiKam:TagsList><rdf:Seq><rdf:li>{tag}</rdf:li></rdf:Seq></digiKam:TagsList></rdf:Description></rdf:RDF></x:xmpmeta>"#
        )
        .into_bytes()
    })
}

proptest! {
    #![proptest_config(prop_config(128))]

    #[test]
    fn prop_image_parser_never_panics_on_arbitrary_or_container_bytes(
        raw in prop::collection::vec(any::<u8>(), 0..512),
        jpeg in jpeg_like_strategy(),
        png in png_like_strategy(),
        tiff in tiff_like_strategy(),
    ) {
        for bytes in [&raw, &jpeg, &png, &tiff] {
            let (meta, _) = extract_image_metadata_bytes(bytes);
            if let Some(lat) = meta.latitude_number {
                prop_assert!(lat.is_finite());
            }
            if let Some(lon) = meta.longitude_number {
                prop_assert!(lon.is_finite());
            }
        }
    }

    #[test]
    fn prop_video_parser_never_panics_or_loops_on_arbitrary_or_mp4_bytes(
        raw in prop::collection::vec(any::<u8>(), 0..512),
        mp4 in mp4_like_strategy(),
    ) {
        let _ = extract_video_metadata_bytes(&raw);
        let _ = extract_video_metadata_bytes(&mp4);
    }

    #[test]
    fn prop_xmp_parser_never_panics_on_arbitrary_or_xml_bytes(
        raw in prop::collection::vec(any::<u8>(), 0..512),
        xmp in xmp_like_strategy(),
    ) {
        for bytes in [&raw, &xmp] {
            let meta = parse_xmp_bytes(bytes);
            if let Some(lat) = meta.latitude_number {
                prop_assert!(lat.is_finite());
            }
            if let Some(lon) = meta.longitude_number {
                prop_assert!(lon.is_finite());
            }
        }
    }

    #[test]
    fn prop_fingerprint_bytes_is_deterministic_and_returns_valid_md5_hex(
        small in prop::collection::vec(any::<u8>(), 0..4096),
        boundary_delta in 0usize..128,
        fill in any::<u8>(),
    ) {
        let (h1, s1) = compute_unique_hash_v3_bytes(&small);
        let (h2, s2) = compute_unique_hash_v3_bytes(&small);
        prop_assert_eq!(&h1, &h2);
        prop_assert_eq!(s1, small.len() as u64);
        prop_assert_eq!(s2, small.len() as u64);
        prop_assert_eq!(h1.len(), 32);
        prop_assert!(h1.bytes().all(|b| b.is_ascii_hexdigit()));

        let boundary_size = 100 * 1024 + boundary_delta;
        let large = vec![fill; boundary_size];
        let (lh, ls) = compute_unique_hash_v3_bytes(&large);
        prop_assert_eq!(ls, boundary_size as u64);
        prop_assert_eq!(lh.len(), 32);
    }
}
