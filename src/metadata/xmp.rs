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

fn clean_keyword(raw: &str) -> Option<String> {
    let mut s = raw.trim().replace('|', "/");
    for pat in ["_Digikam_root_tag_/", "/_Digikam_root_tag_", "_Digikam_root_tag_"] {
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
        return Some(decimal * sign);
    }
    let parts: Vec<f64> = body
        .split(',')
        .filter_map(|p| p.trim().parse::<f64>().ok())
        .collect();
    match parts.as_slice() {
        [d, m] => Some((d + m / 60.0) * sign),
        [d, m, sec] => Some((d + m / 60.0 + sec / 3600.0) * sign),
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
    first_li.or_else(|| node.text().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string))
}

fn collect_list_items(node: roxmltree::Node<'_, '_>, out: &mut Vec<String>) {
    let mut found_li = false;
    for desc in node.descendants() {
        if desc.tag_name().name() == "li" {
            found_li = true;
            if let Some(txt) = desc.text().and_then(clean_keyword) {
                if !out.contains(&txt) {
                    out.push(txt);
                }
            }
        }
    }
    if !found_li {
        if let Some(txt) = node.text().and_then(clean_keyword) {
            if !out.contains(&txt) {
                out.push(txt);
            }
        }
    }
}

pub fn parse_xmp_str(xml: &str) -> ExtractedMetadata {
    let mut out = ExtractedMetadata::default();
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return out;
    };

    for node in doc.descendants().filter(|n| n.is_element()) {
        for attr in node.attributes() {
            let val = attr.value().trim();
            if val.is_empty() {
                continue;
            }
            match attr.name() {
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
                "DateTimeOriginal" | "CreateDate" | "DateCreated" => {
                    if out.creation_date.is_none() {
                        out.creation_date = normalize_exif_datetime(val);
                    }
                }
                "DateTimeDigitized" => {
                    if out.digitization_date.is_none() {
                        out.digitization_date = normalize_exif_datetime(val);
                    }
                }
                "Headline" => out.headline = Some(val.to_string()),
                "GPSLatitude" => {
                    if let Some(lat) = parse_xmp_gps_coord(val) {
                        out.latitude_number = Some(lat);
                        out.latitude = Some(format_gps_dms_string(lat.abs(), 'N', 'S', lat));
                    }
                }
                "GPSLongitude" => {
                    if let Some(lon) = parse_xmp_gps_coord(val) {
                        out.longitude_number = Some(lon);
                        out.longitude = Some(format_gps_dms_string(lon.abs(), 'E', 'W', lon));
                    }
                }
                _ => {}
            }
        }

        let name = node.tag_name().name();
        match name {
            "TagsList" | "hierarchicalSubject" | "subject" => {
                collect_list_items(node, &mut out.keywords);
            }
            "description" => {
                if let Some(text) = extract_alt_or_text(node) {
                    out.comment = Some(text);
                }
            }
            "title" => {
                if let Some(text) = extract_alt_or_text(node) {
                    out.title = Some(text);
                }
            }
            "Headline" => {
                if let Some(text) = node.text().map(str::trim).filter(|t| !t.is_empty()) {
                    out.headline = Some(text.to_string());
                }
            }
            "Rating" => {
                if let Some(r) = node.text().and_then(|t| t.trim().parse::<i64>().ok()) {
                    if (0..=5).contains(&r) {
                        out.rating = Some(r);
                    }
                }
            }
            "PickLabel" => {
                if let Some(p) = node.text().and_then(|t| t.trim().parse::<i64>().ok()) {
                    if (0..=3).contains(&p) {
                        out.pick_label = Some(p);
                    }
                }
            }
            "ColorLabel" => {
                if let Some(c) = node.text().and_then(|t| t.trim().parse::<i64>().ok()) {
                    if (0..=9).contains(&c) {
                        out.color_label = Some(c);
                    }
                }
            }
            "DateTimeOriginal" | "CreateDate" | "DateCreated" if out.creation_date.is_none() => {
                if let Some(txt) = node.text() {
                    out.creation_date = normalize_exif_datetime(txt);
                }
            }
            _ => {}
        }
    }

    out
}
