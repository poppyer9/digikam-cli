use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::CliError;
use crate::metadata::{format_gps_dms_string, normalize_exif_datetime, ExtractedMetadata};

pub fn find_sidecar_path(media_path: &Path) -> Option<PathBuf> {
    let mut dot_xmp = media_path.as_os_str().to_os_string();
    dot_xmp.push(".xmp");
    let p1 = PathBuf::from(dot_xmp);
    if p1.is_file() {
        return Some(p1);
    }
    let p2 = media_path.with_extension("xmp");
    if p2 != media_path && p2.is_file() {
        return Some(p2);
    }
    None
}

pub fn parse_xmp_file(path: &Path) -> Result<ExtractedMetadata, CliError> {
    let xml = fs::read_to_string(path)?;
    Ok(parse_xmp_str(&xml))
}

/// Parses raw XMP sidecar bytes (decoding non-UTF-8 sequences lossily, matching embedded XMP).
pub fn parse_xmp_bytes(bytes: &[u8]) -> ExtractedMetadata {
    let xml = String::from_utf8_lossy(bytes);
    parse_xmp_str(&xml)
}

pub fn clean_tag_path(raw: &str) -> Option<String> {
    let mut s = raw.trim().replace('|', "/");
    for pat in [
        "_Digikam_root_tag_/",
        "/_Digikam_root_tag_",
        "_Digikam_root_tag_",
    ] {
        if s.contains(pat) {
            s = s.replace(pat, "");
        }
    }
    let trimmed = s.trim_matches('/').trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn parse_xmp_gps_coord(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let last = s.chars().last()?;
    let (body, sign) = if matches!(last, 'N' | 'S' | 'E' | 'W' | 'n' | 's' | 'e' | 'w') {
        let sign = if matches!(last, 'S' | 'W' | 's' | 'w') {
            -1.0
        } else {
            1.0
        };
        (&s[..s.len() - 1], sign)
    } else {
        (s, 1.0)
    };
    if let Ok(decimal) = body.trim().parse::<f64>() {
        let coord = decimal * sign;
        return coord.is_finite().then_some(coord);
    }
    let parts: Vec<f64> = body
        .split(',')
        .filter_map(|p| p.trim().parse::<f64>().ok().filter(|v| v.is_finite()))
        .collect();
    match parts.as_slice() {
        [d, m] => {
            let coord = (d + m / 60.0) * sign;
            coord.is_finite().then_some(coord)
        }
        [d, m, sec] => {
            let coord = (d + m / 60.0 + sec / 3600.0) * sign;
            coord.is_finite().then_some(coord)
        }
        _ => None,
    }
}

fn extract_alt_or_text(node: roxmltree::Node<'_, '_>) -> Option<String> {
    let mut first_li: Option<String> = None;
    for desc in node.descendants() {
        if desc.tag_name().name() == "li" {
            if let Some(txt) = desc.text().map(str::trim).filter(|t| !t.is_empty()) {
                let is_default = desc
                    .attributes()
                    .any(|a| a.name() == "lang" && a.value() == "x-default");
                if is_default {
                    return Some(txt.to_string());
                }
                if first_li.is_none() {
                    first_li = Some(txt.to_string());
                }
            }
        }
    }
    first_li.or_else(|| {
        node.text()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    })
}

fn collect_list_items(
    node: roxmltree::Node<'_, '_>,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
) {
    let mut found_li = false;
    for desc in node.descendants() {
        if desc.tag_name().name() == "li" {
            found_li = true;
            if let Some(txt) = desc.text().and_then(clean_tag_path) {
                if seen.insert(txt.clone()) {
                    out.push(txt);
                }
            }
        }
    }
    if !found_li {
        if let Some(txt) = node.text().and_then(clean_tag_path) {
            if seen.insert(txt.clone()) {
                out.push(txt);
            }
        }
    }
}

fn apply_xmp_scalar(out: &mut ExtractedMetadata, name: &str, raw_val: &str) {
    let val = raw_val.trim();
    if val.is_empty() {
        return;
    }
    match name {
        "Rating" => {
            if let Ok(r) = val.parse::<i64>() {
                if (0..=5).contains(&r) {
                    out.rating = Some(r);
                }
            }
        }
        "PickLabel" => {
            if let Ok(p) = val.parse::<i64>() {
                if (0..=3).contains(&p) {
                    out.pick_label = Some(p);
                }
            }
        }
        "ColorLabel" => {
            if let Ok(c) = val.parse::<i64>() {
                if (0..=9).contains(&c) {
                    out.color_label = Some(c);
                }
            }
        }
        "Orientation" => {
            if let Ok(o) = val.parse::<i64>() {
                if (1..=8).contains(&o) {
                    out.orientation = Some(o);
                }
            }
        }
        "Make" => out.make = Some(val.to_string()),
        "Model" => out.model = Some(val.to_string()),
        "Lens" | "LensModel" => out.lens = Some(val.to_string()),
        "DateTimeOriginal" | "CreateDate" | "DateCreated" if out.creation_date.is_none() => {
            out.creation_date = normalize_exif_datetime(val);
        }
        "DateTimeDigitized" if out.digitization_date.is_none() => {
            out.digitization_date = normalize_exif_datetime(val);
        }
        "Headline" => out.headline = Some(val.to_string()),
        "GPSLatitude" => {
            if let Some(lat) = parse_xmp_gps_coord(val) {
                out.latitude_number = Some(lat);
                out.latitude = Some(format_gps_dms_string(lat, 'N', 'S'));
            }
        }
        "GPSLongitude" => {
            if let Some(lon) = parse_xmp_gps_coord(val) {
                out.longitude_number = Some(lon);
                out.longitude = Some(format_gps_dms_string(lon, 'E', 'W'));
            }
        }
        _ => {}
    }
}

const MAX_XMP_DEPTH: usize = 256;
const MAX_XMP_NODES: u32 = 50_000;

/// Fast upper-bound check on XML element nesting depth before invoking `roxmltree`,
/// which parses elements recursively on the call stack and would overflow on deep nesting.
fn exceeds_max_xml_depth(xml: &str, max_depth: usize) -> bool {
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    let mut depth = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            match xml[i + 4..].find("-->") {
                Some(end) => i += 4 + end + 3,
                None => return false,
            }
            continue;
        }
        if bytes[i..].starts_with(b"<![CDATA[") {
            match xml[i + 9..].find("]]>") {
                Some(end) => i += 9 + end + 3,
                None => return false,
            }
            continue;
        }
        if bytes[i..].starts_with(b"<?") {
            match xml[i + 2..].find("?>") {
                Some(end) => i += 2 + end + 2,
                None => return false,
            }
            continue;
        }
        if bytes[i..].starts_with(b"<!") {
            i += 2;
            while i < bytes.len() && bytes[i] != b'>' {
                i += 1;
            }
            i = i.saturating_add(1);
            continue;
        }
        if bytes[i..].starts_with(b"</") {
            depth = depth.saturating_sub(1);
            i += 2;
            while i < bytes.len() && bytes[i] != b'>' {
                i += 1;
            }
            i = i.saturating_add(1);
            continue;
        }

        // Opening element `<name ...>` or self-closing `<name .../>`
        i += 1;
        let mut quote: Option<u8> = None;
        let mut last_non_ws = b'<';
        let mut closed = false;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
                last_non_ws = b;
            } else if b == b'>' {
                closed = true;
                i += 1;
                break;
            } else if !b.is_ascii_whitespace() {
                last_non_ws = b;
            }
            i += 1;
        }
        if !closed {
            return false;
        }
        if last_non_ws != b'/' {
            depth += 1;
            if depth > max_depth {
                return true;
            }
        }
    }
    false
}

pub fn parse_xmp_str(xml: &str) -> ExtractedMetadata {
    let mut out = ExtractedMetadata::default();
    if exceeds_max_xml_depth(xml, MAX_XMP_DEPTH) {
        return out;
    }
    let opts = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_XMP_NODES,
    };
    let Ok(doc) = roxmltree::Document::parse_with_options(xml, opts) else {
        return out;
    };

    let mut seen_tags = HashSet::new();
    let mut current = doc.root().first_child();
    while let Some(node) = current {
        let mut descend = true;
        if node.is_element() {
            for attr in node.attributes() {
                apply_xmp_scalar(&mut out, attr.name(), attr.value());
            }

            let name = node.tag_name().name();
            match name {
                "TagsList" | "hierarchicalSubject" | "subject" => {
                    collect_list_items(node, &mut out.tag_paths, &mut seen_tags);
                    descend = false;
                }
                "description" => {
                    if let Some(text) = extract_alt_or_text(node) {
                        out.comment = Some(text);
                    }
                    descend = false;
                }
                "title" => {
                    if let Some(text) = extract_alt_or_text(node) {
                        out.title = Some(text);
                    }
                    descend = false;
                }
                _ => {
                    if let Some(text) = node.text() {
                        apply_xmp_scalar(&mut out, name, text);
                    }
                }
            }
        }

        if descend {
            if let Some(child) = node.first_child() {
                current = Some(child);
                continue;
            }
        }
        let mut cursor = Some(node);
        current = loop {
            let Some(c) = cursor else {
                break None;
            };
            if let Some(sib) = c.next_sibling() {
                break Some(sib);
            }
            cursor = c.parent();
        };
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_xmp_bytes_handles_valid_truncated_and_invalid_utf8() {
        let empty = parse_xmp_bytes(b"");
        assert!(empty.rating.is_none());
        assert!(empty.tag_paths.is_empty());

        let invalid_utf8 = parse_xmp_bytes(b"\xff\xfe<x:xmpmeta><Rating>5</Rating>");
        assert!(invalid_utf8.rating.is_none());

        let valid = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
            <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
                     xmlns:dc="http://purl.org/dc/elements/1.1/"
                     xmlns:digiKam="http://www.digikam.org/ns/1.0/"
                     xmlns:xmp="http://ns.adobe.com/xap/1.0/"
                     xmlns:exif="http://ns.adobe.com/exif/1.0/">
                <rdf:Description xmp:Rating="4" digiKam:PickLabel="2" digiKam:ColorLabel="5" exif:GPSLatitude="inf" exif:GPSLongitude="NaN">
                    <dc:description><rdf:Alt><rdf:li xml:lang="x-default">Hello</rdf:li></rdf:Alt></dc:description>
                    <digiKam:TagsList><rdf:Seq><rdf:li>Places/Tokyo</rdf:li></rdf:Seq></digiKam:TagsList>
                </rdf:Description>
            </rdf:RDF>
        </x:xmpmeta>"#;
        let meta = parse_xmp_bytes(valid);
        assert_eq!(meta.rating, Some(4));
        assert_eq!(meta.pick_label, Some(2));
        assert_eq!(meta.color_label, Some(5));
        assert_eq!(meta.comment.as_deref(), Some("Hello"));
        assert_eq!(meta.tag_paths, vec!["Places/Tokyo"]);
        assert!(meta.latitude_number.is_none());
        assert!(meta.longitude_number.is_none());
    }

    #[test]
    fn parse_xmp_handles_deeply_nested_xml_without_overflow_or_quadratic_hang() {
        let depth = 1500;
        let mut xml = String::with_capacity(depth * 30);
        for _ in 0..depth {
            xml.push_str("<description>");
        }
        xml.push_str("leaf");
        for _ in 0..depth {
            xml.push_str("</description>");
        }
        let meta = parse_xmp_bytes(xml.as_bytes());
        // Should finish rapidly without stack overflow or quadratic hang
        assert!(meta.rating.is_none());
    }
}
