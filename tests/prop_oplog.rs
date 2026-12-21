use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use proptest::prelude::*;
use rusqlite::Connection;
use tempfile::TempDir;
use walkdir::WalkDir;

use digikam_cli::catalog::{
    list_tags, mutate_caption, mutate_label, mutate_rate, mutate_tag_add, mutate_tag_create,
    mutate_tag_move, mutate_tag_remove, mutate_tag_rename, query_items, ColorLabelFilter,
    PickLabelFilter, QueryOptions,
};
use digikam_cli::doctor::run_doctor;
use digikam_cli::error::CliError;
use digikam_cli::fs_ops::{mutate_move_to, mutate_rename_manifest, mutate_rename_single};
use digikam_cli::oplog::{read_journal, resolve_oplog_path, run_undo, MutationOptions};
use digikam_cli::scanner::{run_scan, MediaFilter, ScanOptions};
use digikam_cli::schema::init_catalog;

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

fn minimal_png() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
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
    let mut sc = media_path.as_os_str().to_os_string();
    sc.push(".xmp");
    fs::write(Path::new(&sc), xml).unwrap();
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ItemSnapshot {
    album_rel: String,
    name: String,
    rating: Option<i64>,
    pick: String,
    color: String,
    caption: Option<String>,
    user_tags: BTreeSet<String>,
    internal_tag_ids: BTreeSet<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CatalogSnapshot {
    items: BTreeMap<i64, ItemSnapshot>,
    user_tag_paths: BTreeSet<String>,
    disk_files: BTreeMap<PathBuf, Vec<u8>>,
}

fn verify_tagstree_closure(conn: &Connection) -> Result<(), TestCaseError> {
    let mut stmt = conn
        .prepare("SELECT id, COALESCE(pid, 0) FROM Tags")
        .unwrap();
    let rows: Vec<(i64, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();

    let parent_map: BTreeMap<i64, i64> = rows.iter().copied().collect();
    let mut expected_pairs: BTreeSet<(i64, i64)> = BTreeSet::new();

    for &id in parent_map.keys() {
        let mut cur = id;
        let mut steps = 0usize;
        while let Some(&pid) = parent_map.get(&cur) {
            expected_pairs.insert((id, pid));
            if pid == 0 {
                break;
            }
            cur = pid;
            steps += 1;
            if steps > parent_map.len() {
                return Err(TestCaseError::fail(format!(
                    "cycle detected in Tags table starting at tag #{id}"
                )));
            }
        }
    }

    let mut tree_stmt = conn.prepare("SELECT id, pid FROM TagsTree").unwrap();
    let actual_pairs: BTreeSet<(i64, i64)> = tree_stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<BTreeSet<_>, _>>()
        .unwrap();

    if actual_pairs != expected_pairs {
        return Err(TestCaseError::fail(format!(
            "TagsTree closure mismatch!\nmissing={:?}\nextra={:?}",
            expected_pairs.difference(&actual_pairs).collect::<Vec<_>>(),
            actual_pairs.difference(&expected_pairs).collect::<Vec<_>>()
        )));
    }
    Ok(())
}

fn take_snapshot(db_path: &Path, root_dir: &Path) -> Result<CatalogSnapshot, TestCaseError> {
    let mut sink = std::io::sink();
    let doc = run_doctor(db_path, &mut sink).unwrap();
    if !doc.healthy || !doc.integrity_ok || doc.orphans.total() != 0 {
        return Err(TestCaseError::fail(format!("doctor unhealthy: {doc:?}")));
    }

    let conn = Connection::open(db_path).unwrap();
    verify_tagstree_closure(&conn)?;

    let queried = query_items(db_path, &QueryOptions::default(), &mut sink).unwrap();
    let mut items = BTreeMap::new();
    for qi in queried {
        let caption: Option<String> = conn
            .query_row(
                "SELECT comment FROM ImageComments
                 WHERE imageid = ?1 AND type = 1 AND language = 'x-default' AND author = ''",
                [qi.id],
                |r| r.get(0),
            )
            .ok();
        let mut it_stmt = conn
            .prepare(
                "SELECT it.tagid
                 FROM ImageTags it
                 JOIN TagProperties tp ON tp.tagid = it.tagid AND tp.property = 'internalTag'
                 WHERE it.imageid = ?1",
            )
            .unwrap();
        let internal_tag_ids: BTreeSet<i64> = it_stmt
            .query_map([qi.id], |r| r.get(0))
            .unwrap()
            .collect::<Result<BTreeSet<_>, _>>()
            .unwrap();

        items.insert(
            qi.id,
            ItemSnapshot {
                album_rel: qi.album.unwrap_or_default(),
                name: qi.name,
                rating: qi.rating,
                pick: qi.pick,
                color: qi.color,
                caption,
                user_tags: qi.tags.into_iter().collect(),
                internal_tag_ids,
            },
        );
    }

    let user_tag_paths: BTreeSet<String> = list_tags(db_path, false, &mut sink)
        .unwrap()
        .into_iter()
        .map(|t| t.path)
        .collect();

    let mut disk_files = BTreeMap::new();
    for entry in WalkDir::new(root_dir) {
        let entry = entry.unwrap();
        if entry.file_type().is_file() {
            let rel = entry.path().strip_prefix(root_dir).unwrap().to_path_buf();
            disk_files.insert(rel, fs::read(entry.path()).unwrap());
        }
    }

    Ok(CatalogSnapshot {
        items,
        user_tag_paths,
        disk_files,
    })
}

struct TestLibrary {
    _tmp: TempDir,
    db_path: PathBuf,
    root_dir: PathBuf,
    item_ids: Vec<i64>,
}

fn setup_library() -> TestLibrary {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("digikam4.db");
    let root_dir = tmp.path().join("photos");
    fs::create_dir_all(root_dir.join("2026")).unwrap();
    fs::create_dir_all(root_dir.join("archive")).unwrap();
    init_catalog(&db_path, false).unwrap();

    let p0 = root_dir.join("2026/a.png");
    let mut b0 = minimal_png();
    b0.extend_from_slice(b"item-0");
    fs::write(&p0, &b0).unwrap();
    write_xmp_sidecar(
        &p0,
        Some(2),
        Some(2),
        Some(1),
        Some("Init A"),
        &["Places/Tokyo"],
    );

    let p1 = root_dir.join("2026/b.png");
    let mut b1 = minimal_png();
    b1.extend_from_slice(b"item-1");
    fs::write(&p1, &b1).unwrap();

    let p2 = root_dir.join("2026/c.png");
    let mut b2 = minimal_png();
    b2.extend_from_slice(b"item-2");
    fs::write(&p2, &b2).unwrap();
    write_xmp_sidecar(&p2, Some(5), Some(3), Some(4), None, &["People/Alice"]);

    let p3 = root_dir.join("archive/d.png");
    let mut b3 = minimal_png();
    b3.extend_from_slice(b"item-3");
    fs::write(&p3, &b3).unwrap();
    fs::write(p3.with_extension("xmp"), b"<xmp>base-d</xmp>").unwrap();

    let mut sink = std::io::sink();
    run_scan(
        &ScanOptions {
            db_path: db_path.clone(),
            root_path: root_dir.clone(),
            media: MediaFilter::All,
            full_rescan: false,
            no_exiftool: true,
            exiftool_only: false,
            prune_missing: false,
            ignore_globs: Vec::new(),
            include_hidden: false,
            jobs: Some(1),
            force: false,
            progress: digikam_cli::scanner::ProgressStyle::None,
        },
        &mut sink,
    )
    .unwrap();

    let conn = Connection::open(&db_path).unwrap();
    let item_ids = ["a.png", "b.png", "c.png", "d.png"]
        .iter()
        .map(|name| {
            conn.query_row("SELECT id FROM Images WHERE name = ?1", [name], |r| {
                r.get(0)
            })
            .unwrap()
        })
        .collect();
    TestLibrary {
        _tmp: tmp,
        db_path,
        root_dir,
        item_ids,
    }
}

#[derive(Debug, Clone)]
enum JournalBatchOp {
    Rate {
        rating: i64,
        item_mask: u8,
    },
    Label {
        pick: Option<PickLabelFilter>,
        color: Option<ColorLabelFilter>,
        item_mask: u8,
    },
    Caption {
        text: String,
        item_mask: u8,
    },
    TagCreate {
        path_idx: usize,
    },
    TagAdd {
        path_idx: usize,
        item_mask: u8,
    },
    TagRemove {
        tag_choice: usize,
        item_mask: u8,
    },
    TagRename {
        tag_choice: usize,
        new_name_idx: usize,
    },
    TagMove {
        tag_choice: usize,
        under_choice: usize,
    },
    Move {
        item_mask: u8,
        album_idx: usize,
    },
    RenameSingle {
        item_idx: usize,
        name_idx: usize,
    },
    RenameSwap {
        item_a: usize,
        item_b: usize,
    },
}

const TAG_PATHS: &[&str] = &[
    "Trips",
    "Trips/2026",
    "Trips/2026/Japan",
    "Places/Asia/Kyoto",
    "People/Bob",
    "Events/Summer",
];
const TAG_NAMES: &[&str] = &["Renamed1", "Renamed2", "Renamed3", "KyotoOld"];
const ALBUMS: &[&str] = &["/2026", "/archive", "/Trash", "/2026/picked"];
const FILE_NAMES: &[&str] = &[
    "a.png", "b.png", "c.png", "d.png", "x1.png", "x2.png", "x3.png",
];

fn pick_strategy() -> impl Strategy<Value = Option<PickLabelFilter>> {
    prop_oneof![
        Just(None),
        Just(Some(PickLabelFilter::None)),
        Just(Some(PickLabelFilter::Rejected)),
        Just(Some(PickLabelFilter::Pending)),
        Just(Some(PickLabelFilter::Accepted)),
    ]
}

fn color_strategy() -> impl Strategy<Value = Option<ColorLabelFilter>> {
    prop_oneof![
        Just(None),
        Just(Some(ColorLabelFilter::None)),
        Just(Some(ColorLabelFilter::Red)),
        Just(Some(ColorLabelFilter::Orange)),
        Just(Some(ColorLabelFilter::Yellow)),
        Just(Some(ColorLabelFilter::Green)),
        Just(Some(ColorLabelFilter::Blue)),
        Just(Some(ColorLabelFilter::Magenta)),
        Just(Some(ColorLabelFilter::Gray)),
        Just(Some(ColorLabelFilter::Black)),
        Just(Some(ColorLabelFilter::White)),
    ]
}

fn caption_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        Just("Sunset in Kyoto 🌸".to_string()),
        Just("Line1\nLine2 \"quoted\" & <xml>".to_string()),
        "[a-zA-Z0-9 _-]{1,20}",
    ]
}

fn non_empty_caption_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("Sunset in Kyoto 🌸".to_string()),
        Just("Line1\nLine2 \"quoted\" & <xml>".to_string()),
        "[a-zA-Z0-9 _-]{1,20}".prop_filter("must differ from initial caption", |s| s != "Init A"),
    ]
}

fn non_empty_pick_strategy() -> impl Strategy<Value = PickLabelFilter> {
    prop_oneof![
        Just(PickLabelFilter::Rejected),
        Just(PickLabelFilter::Pending),
        Just(PickLabelFilter::Accepted),
    ]
}

fn non_empty_color_strategy() -> impl Strategy<Value = ColorLabelFilter> {
    prop_oneof![
        Just(ColorLabelFilter::Red),
        Just(ColorLabelFilter::Orange),
        Just(ColorLabelFilter::Yellow),
        Just(ColorLabelFilter::Green),
        Just(ColorLabelFilter::Blue),
        Just(ColorLabelFilter::Magenta),
        Just(ColorLabelFilter::Gray),
        Just(ColorLabelFilter::Black),
        Just(ColorLabelFilter::White),
    ]
}

fn non_noop_step_op_strategy(step_idx: usize) -> impl Strategy<Value = JournalBatchOp> {
    let target_item = match step_idx {
        0 => 1usize,
        1 => 3usize,
        _ => 2usize,
    };
    let target_mask = 1u8 << target_item;
    let rating_strategy = if target_item == 2 {
        (0i64..=4).boxed()
    } else {
        (0i64..=5).boxed()
    };
    let label_strategy = if target_item == 2 {
        prop_oneof![
            Just(PickLabelFilter::Rejected),
            Just(PickLabelFilter::Pending),
        ]
        .prop_map(move |pick| JournalBatchOp::Label {
            pick: Some(pick),
            color: None,
            item_mask: target_mask,
        })
        .boxed()
    } else {
        (
            prop_oneof![Just(None), non_empty_pick_strategy().prop_map(Some)],
            prop_oneof![Just(None), non_empty_color_strategy().prop_map(Some)],
        )
            .prop_map(move |(pick, color)| {
                let pick = if pick.is_none() && color.is_none() {
                    Some(PickLabelFilter::Accepted)
                } else {
                    pick
                };
                JournalBatchOp::Label {
                    pick,
                    color,
                    item_mask: target_mask,
                }
            })
            .boxed()
    };

    let tag_range = match step_idx {
        0 => 0usize..2,
        1 => 2usize..4,
        _ => 4usize..6,
    };
    let move_op = match step_idx {
        0 => (1usize..=2)
            .prop_map(|album_idx| JournalBatchOp::Move {
                item_mask: 0b0001,
                album_idx,
            })
            .boxed(),
        1 => Just(JournalBatchOp::Move {
            item_mask: 0b0010,
            album_idx: 3,
        })
        .boxed(),
        _ => (1usize..=2)
            .prop_map(|album_idx| JournalBatchOp::Move {
                item_mask: 0b0100,
                album_idx,
            })
            .boxed(),
    };
    let rename_single_op = Just(JournalBatchOp::RenameSingle {
        item_idx: step_idx,
        name_idx: 4 + step_idx,
    });
    let rename_swap_op =
        (0usize..4, 1usize..4).prop_map(|(item_a, offset)| JournalBatchOp::RenameSwap {
            item_a,
            item_b: (item_a + offset) % 4,
        });

    if step_idx == 0 {
        prop_oneof![
            rating_strategy.prop_map(move |rating| JournalBatchOp::Rate {
                rating,
                item_mask: target_mask,
            }),
            label_strategy,
            non_empty_caption_strategy().prop_map(move |text| JournalBatchOp::Caption {
                text,
                item_mask: target_mask,
            }),
            tag_range
                .clone()
                .prop_map(|path_idx| JournalBatchOp::TagCreate { path_idx }),
            (tag_range, 1u8..16).prop_map(|(path_idx, item_mask)| JournalBatchOp::TagAdd {
                path_idx,
                item_mask,
            }),
            prop_oneof![
                Just(JournalBatchOp::TagRemove {
                    tag_choice: 3,
                    item_mask: 0b0001,
                }),
                Just(JournalBatchOp::TagRemove {
                    tag_choice: 1,
                    item_mask: 0b0100,
                }),
            ],
            (0usize..4, 0usize..TAG_NAMES.len()).prop_map(|(tag_choice, new_name_idx)| {
                JournalBatchOp::TagRename {
                    tag_choice,
                    new_name_idx,
                }
            }),
            prop_oneof![
                Just(JournalBatchOp::TagMove {
                    tag_choice: 3,
                    under_choice: 0,
                }),
                Just(JournalBatchOp::TagMove {
                    tag_choice: 3,
                    under_choice: 2,
                }),
                Just(JournalBatchOp::TagMove {
                    tag_choice: 1,
                    under_choice: 0,
                }),
                Just(JournalBatchOp::TagMove {
                    tag_choice: 1,
                    under_choice: 4,
                }),
            ],
            move_op,
            rename_single_op,
            rename_swap_op,
        ]
        .boxed()
    } else {
        prop_oneof![
            rating_strategy.prop_map(move |rating| JournalBatchOp::Rate {
                rating,
                item_mask: target_mask,
            }),
            label_strategy,
            non_empty_caption_strategy().prop_map(move |text| JournalBatchOp::Caption {
                text,
                item_mask: target_mask,
            }),
            tag_range
                .clone()
                .prop_map(|path_idx| JournalBatchOp::TagCreate { path_idx }),
            tag_range.prop_map(move |path_idx| JournalBatchOp::TagAdd {
                path_idx,
                item_mask: target_mask,
            }),
            move_op,
            rename_single_op,
            rename_swap_op,
        ]
        .boxed()
    }
}

fn non_noop_batch_vec_strategy() -> impl Strategy<Value = Vec<JournalBatchOp>> {
    prop_oneof![
        non_noop_step_op_strategy(0).prop_map(|op0| vec![op0]),
        (non_noop_step_op_strategy(0), non_noop_step_op_strategy(1))
            .prop_map(|(op0, op1)| vec![op0, op1]),
        (
            non_noop_step_op_strategy(0),
            non_noop_step_op_strategy(1),
            non_noop_step_op_strategy(2),
        )
            .prop_map(|(op0, op1, op2)| vec![op0, op1, op2]),
    ]
}

fn batch_op_strategy() -> impl Strategy<Value = JournalBatchOp> {
    prop_oneof![
        (0i64..=5, 1u8..16)
            .prop_map(|(rating, item_mask)| JournalBatchOp::Rate { rating, item_mask }),
        (pick_strategy(), color_strategy(), 1u8..16).prop_map(|(pick, color, item_mask)| {
            let pick = if pick.is_none() && color.is_none() {
                Some(PickLabelFilter::Accepted)
            } else {
                pick
            };
            JournalBatchOp::Label {
                pick,
                color,
                item_mask,
            }
        }),
        (caption_strategy(), 1u8..16)
            .prop_map(|(text, item_mask)| JournalBatchOp::Caption { text, item_mask }),
        (0usize..TAG_PATHS.len()).prop_map(|path_idx| JournalBatchOp::TagCreate { path_idx }),
        (0usize..TAG_PATHS.len(), 1u8..16).prop_map(|(path_idx, item_mask)| {
            JournalBatchOp::TagAdd {
                path_idx,
                item_mask,
            }
        }),
        (0usize..8, 1u8..16).prop_map(|(tag_choice, item_mask)| JournalBatchOp::TagRemove {
            tag_choice,
            item_mask,
        }),
        (0usize..8, 0usize..TAG_NAMES.len()).prop_map(|(tag_choice, new_name_idx)| {
            JournalBatchOp::TagRename {
                tag_choice,
                new_name_idx,
            }
        }),
        (0usize..8, 0usize..8).prop_map(|(tag_choice, under_choice)| JournalBatchOp::TagMove {
            tag_choice,
            under_choice,
        }),
        (1u8..16, 0usize..ALBUMS.len()).prop_map(|(item_mask, album_idx)| JournalBatchOp::Move {
            item_mask,
            album_idx,
        }),
        (0usize..4, 0usize..FILE_NAMES.len()).prop_map(|(item_idx, name_idx)| {
            JournalBatchOp::RenameSingle { item_idx, name_idx }
        }),
        (0usize..4, 0usize..4)
            .prop_map(|(item_a, item_b)| JournalBatchOp::RenameSwap { item_a, item_b }),
    ]
}

fn select_ids(ids: &[i64], mask: u8) -> Vec<i64> {
    let mut selected: Vec<i64> = ids
        .iter()
        .enumerate()
        .filter(|(idx, _)| (mask & (1 << idx)) != 0)
        .map(|(_, &id)| id)
        .collect();
    if selected.is_empty() {
        selected.push(ids[0]);
    }
    selected
}

fn apply_batch_op(db_path: &Path, ids: &[i64], op: &JournalBatchOp) -> Option<String> {
    let mut sink = std::io::sink();
    let opts = MutationOptions::default();

    let res = match op {
        JournalBatchOp::Rate { rating, item_mask } => mutate_rate(
            db_path,
            *rating,
            &select_ids(ids, *item_mask),
            &opts,
            &mut sink,
        ),
        JournalBatchOp::Label {
            pick,
            color,
            item_mask,
        } => mutate_label(
            db_path,
            *pick,
            *color,
            &select_ids(ids, *item_mask),
            &opts,
            &mut sink,
        ),
        JournalBatchOp::Caption { text, item_mask } => mutate_caption(
            db_path,
            text,
            &select_ids(ids, *item_mask),
            &opts,
            &mut sink,
        ),
        JournalBatchOp::TagCreate { path_idx } => mutate_tag_create(
            db_path,
            TAG_PATHS[*path_idx % TAG_PATHS.len()],
            &opts,
            &mut sink,
        ),
        JournalBatchOp::TagAdd {
            path_idx,
            item_mask,
        } => mutate_tag_add(
            db_path,
            TAG_PATHS[*path_idx % TAG_PATHS.len()],
            &select_ids(ids, *item_mask),
            &opts,
            &mut sink,
        ),
        JournalBatchOp::TagRemove {
            tag_choice,
            item_mask,
        } => {
            let tags = list_tags(db_path, false, &mut sink).unwrap();
            if tags.is_empty() {
                return None;
            }
            let path = &tags[*tag_choice % tags.len()].path;
            mutate_tag_remove(
                db_path,
                path,
                &select_ids(ids, *item_mask),
                &opts,
                &mut sink,
            )
        }
        JournalBatchOp::TagRename {
            tag_choice,
            new_name_idx,
        } => {
            let tags = list_tags(db_path, false, &mut sink).unwrap();
            if tags.is_empty() {
                return None;
            }
            let path = &tags[*tag_choice % tags.len()].path;
            mutate_tag_rename(
                db_path,
                path,
                TAG_NAMES[*new_name_idx % TAG_NAMES.len()],
                &opts,
                &mut sink,
            )
        }
        JournalBatchOp::TagMove {
            tag_choice,
            under_choice,
        } => {
            let tags = list_tags(db_path, false, &mut sink).unwrap();
            if tags.is_empty() {
                return None;
            }
            let tag_path = &tags[*tag_choice % tags.len()].path;
            let under = if *under_choice % (tags.len() + 1) == 0 {
                "/"
            } else {
                &tags[(*under_choice - 1) % tags.len()].path
            };
            mutate_tag_move(db_path, tag_path, under, &opts, &mut sink)
        }
        JournalBatchOp::Move {
            item_mask,
            album_idx,
        } => mutate_move_to(
            db_path,
            ALBUMS[*album_idx % ALBUMS.len()],
            &select_ids(ids, *item_mask),
            true,
            &opts,
            &mut sink,
        ),
        JournalBatchOp::RenameSingle { item_idx, name_idx } => mutate_rename_single(
            db_path,
            ids[*item_idx % ids.len()],
            FILE_NAMES[*name_idx % FILE_NAMES.len()],
            &opts,
            &mut sink,
        ),
        JournalBatchOp::RenameSwap { item_a, item_b } => {
            let ia = *item_a % ids.len();
            let ib = *item_b % ids.len();
            if ia == ib {
                return None;
            }
            let items = query_items(db_path, &QueryOptions::default(), &mut sink).unwrap();
            let name_a = items.iter().find(|i| i.id == ids[ia]).unwrap().name.clone();
            let name_b = items.iter().find(|i| i.id == ids[ib]).unwrap().name.clone();
            let manifest = serde_json::json!([
                {"id": ids[ia], "name": name_b},
                {"id": ids[ib], "name": name_a},
            ])
            .to_string();
            let mut cursor = std::io::Cursor::new(manifest.as_bytes());
            mutate_rename_manifest(db_path, "-", &opts, &mut cursor, &mut sink)
        }
    };

    match res {
        Ok(report) if report.committed => report.tx_id,
        _ => None,
    }
}

#[derive(Debug, Clone, Copy)]
enum ConflictScenario {
    TagCreateThenChild,
    TagCreateThenTagAdd,
    TagRenameThenOccupyOldName,
    TagMoveThenOccupyOldPath,
    TagMoveThenInvertParentCycle,
    MoveItemThenMoveAgain,
    RenameItemThenOccupyOldName,
}

fn conflict_scenario_strategy() -> impl Strategy<Value = ConflictScenario> {
    prop_oneof![
        Just(ConflictScenario::TagCreateThenChild),
        Just(ConflictScenario::TagCreateThenTagAdd),
        Just(ConflictScenario::TagRenameThenOccupyOldName),
        Just(ConflictScenario::TagMoveThenOccupyOldPath),
        Just(ConflictScenario::TagMoveThenInvertParentCycle),
        Just(ConflictScenario::MoveItemThenMoveAgain),
        Just(ConflictScenario::RenameItemThenOccupyOldName),
    ]
}

proptest! {
    #![proptest_config(prop_config(64))]

    #[test]
    fn prop_oplog_batch_apply_and_full_undo_restores_exact_state(
        ops in prop::collection::vec(batch_op_strategy(), 1..=8),
    ) {
        let lib = setup_library();
        let oplog_path = resolve_oplog_path(&lib.db_path, None);
        let mut sink = std::io::sink();

        let s0 = take_snapshot(&lib.db_path, &lib.root_dir)?;
        let mut snapshots = vec![s0.clone()];
        let mut committed_tx_ids = Vec::new();

        for op in &ops {
            let before = snapshots.last().unwrap().clone();
            if let Some(tx_id) = apply_batch_op(&lib.db_path, &lib.item_ids, op) {
                let after = take_snapshot(&lib.db_path, &lib.root_dir)?;
                snapshots.push(after);
                committed_tx_ids.push(tx_id);
            } else {
                // Failed or no-op batch must leave state completely unchanged.
                let still = take_snapshot(&lib.db_path, &lib.root_dir)?;
                prop_assert_eq!(still, before);
            }
        }

        // Unwind entire stack via undo --last and verify exact intermediate + initial states.
        for expected_tx in committed_tx_ids.iter().rev() {
            let report = run_undo(&lib.db_path, None, true, &MutationOptions::default(), &mut sink)
                .map_err(|e| TestCaseError::fail(format!("undo --last failed: {e}")))?;
            prop_assert!(report.committed);
            let undo_tx = report.tx_id.unwrap();
            snapshots.pop();
            let current = take_snapshot(&lib.db_path, &lib.root_dir)?;
            prop_assert_eq!(&current, snapshots.last().unwrap());

            let journal = read_journal(&oplog_path).unwrap();
            let entry = journal.iter().find(|e| e.tx_id == *expected_tx).unwrap();
            prop_assert_eq!(entry.reverted_by.as_deref(), Some(undo_tx.as_str()));
        }

        prop_assert_eq!(snapshots.len(), 1);
        prop_assert_eq!(&snapshots[0], &s0);

        // No further undoable tx remains.
        prop_assert!(run_undo(&lib.db_path, None, true, &MutationOptions::default(), &mut sink).is_err());
    }

    #[test]
    fn prop_oplog_undo_of_undo_reinstates_and_re_undoes(
        op in non_noop_step_op_strategy(0),
    ) {
        let lib = setup_library();
        let oplog_path = resolve_oplog_path(&lib.db_path, None);
        let mut sink = std::io::sink();
        let opts = MutationOptions::default();

        let initial_snapshot = take_snapshot(&lib.db_path, &lib.root_dir)?;
        let maybe_tx_id = apply_batch_op(&lib.db_path, &lib.item_ids, &op);
        prop_assert!(maybe_tx_id.is_some(), "generated non-noop op {:?} must commit", op);
        let tx_id = maybe_tx_id.unwrap();
        let post_apply_snapshot = take_snapshot(&lib.db_path, &lib.root_dir)?;

        // 1. Undo tx_id -> initial_snapshot; double-undo of tx_id must be rejected.
        let undo_report = run_undo(&lib.db_path, Some(&tx_id), false, &opts, &mut sink).unwrap();
        let undo_tx_id = undo_report.tx_id.unwrap();
        prop_assert_eq!(take_snapshot(&lib.db_path, &lib.root_dir)?, initial_snapshot.clone());
        prop_assert!(run_undo(&lib.db_path, Some(&tx_id), false, &opts, &mut sink).is_err());

        // 2. Undo undo_tx_id (redo!) -> post_apply_snapshot; tx_id must be reinstated (reverted_by == None).
        let redo_report = run_undo(&lib.db_path, Some(&undo_tx_id), false, &opts, &mut sink).unwrap();
        let redo_tx_id = redo_report.tx_id.unwrap();
        prop_assert_eq!(take_snapshot(&lib.db_path, &lib.root_dir)?, post_apply_snapshot);

        let journal_after_redo = read_journal(&oplog_path).unwrap();
        let tx_entry_after_redo = journal_after_redo.iter().find(|e| e.tx_id == tx_id).unwrap();
        let undo_entry_after_redo = journal_after_redo.iter().find(|e| e.tx_id == undo_tx_id).unwrap();
        prop_assert_eq!(tx_entry_after_redo.reverted_by.as_deref(), None);
        prop_assert_eq!(undo_entry_after_redo.reverted_by.as_deref(), Some(redo_tx_id.as_str()));

        // 3. `undo --last` picks reinstated tx_id and restores initial_snapshot cleanly.
        let reundo_report = run_undo(&lib.db_path, None, true, &opts, &mut sink).unwrap();
        let reundo_tx_id = reundo_report.tx_id.unwrap();
        prop_assert_eq!(take_snapshot(&lib.db_path, &lib.root_dir)?, initial_snapshot);
        let journal_after_reundo = read_journal(&oplog_path).unwrap();
        let tx_entry_after_reundo = journal_after_reundo.iter().find(|e| e.tx_id == tx_id).unwrap();
        prop_assert_eq!(tx_entry_after_reundo.reverted_by.as_deref(), Some(reundo_tx_id.as_str()));
    }

    #[test]
    fn prop_oplog_multi_batch_undo_of_undo_reinstates_and_re_undoes(
        ops in non_noop_batch_vec_strategy(),
    ) {
        let lib = setup_library();
        let oplog_path = resolve_oplog_path(&lib.db_path, None);
        let mut sink = std::io::sink();
        let opts = MutationOptions::default();

        let initial_snapshot = take_snapshot(&lib.db_path, &lib.root_dir)?;
        let mut snapshots = vec![initial_snapshot.clone()];
        let mut tx_ids = Vec::with_capacity(ops.len());

        for op in &ops {
            let maybe_tx_id = apply_batch_op(&lib.db_path, &lib.item_ids, op);
            prop_assert!(maybe_tx_id.is_some(), "generated non-noop op {:?} must commit", op);
            tx_ids.push(maybe_tx_id.unwrap());
            snapshots.push(take_snapshot(&lib.db_path, &lib.root_dir)?);
        }

        // 1. Unwind the whole batch stack via `undo --last`; double-undo must fail.
        let mut undo_tx_ids = Vec::with_capacity(tx_ids.len());
        for idx in (0..tx_ids.len()).rev() {
            let undo_report = run_undo(&lib.db_path, None, true, &opts, &mut sink).unwrap();
            let undo_tx_id = undo_report.tx_id.unwrap();
            prop_assert_eq!(take_snapshot(&lib.db_path, &lib.root_dir)?, snapshots[idx].clone());
            prop_assert!(run_undo(&lib.db_path, Some(&tx_ids[idx]), false, &opts, &mut sink).is_err());

            let journal = read_journal(&oplog_path).unwrap();
            let entry = journal.iter().find(|e| e.tx_id == tx_ids[idx]).unwrap();
            prop_assert_eq!(entry.reverted_by.as_deref(), Some(undo_tx_id.as_str()));
            undo_tx_ids.push(undo_tx_id);
        }

        // 2. Undo each undo entry in chronological order (redo!) to reinstate the entire batch.
        for (idx, undo_tx_id) in undo_tx_ids.iter().rev().enumerate() {
            let redo_report = run_undo(&lib.db_path, Some(undo_tx_id), false, &opts, &mut sink).unwrap();
            let redo_tx_id = redo_report.tx_id.unwrap();
            prop_assert_eq!(take_snapshot(&lib.db_path, &lib.root_dir)?, snapshots[idx + 1].clone());

            let journal = read_journal(&oplog_path).unwrap();
            let reinstated_entry = journal.iter().find(|e| e.tx_id == tx_ids[idx]).unwrap();
            let undo_entry = journal.iter().find(|e| e.tx_id == *undo_tx_id).unwrap();
            prop_assert_eq!(reinstated_entry.reverted_by.as_deref(), None);
            prop_assert_eq!(undo_entry.reverted_by.as_deref(), Some(redo_tx_id.as_str()));
        }

        // 3. Unwind again via `undo --last` to confirm all reinstated batches re-undo cleanly.
        for idx in (0..tx_ids.len()).rev() {
            let reundo_report = run_undo(&lib.db_path, None, true, &opts, &mut sink).unwrap();
            let reundo_tx_id = reundo_report.tx_id.unwrap();
            prop_assert_eq!(take_snapshot(&lib.db_path, &lib.root_dir)?, snapshots[idx].clone());

            let journal = read_journal(&oplog_path).unwrap();
            let entry = journal.iter().find(|e| e.tx_id == tx_ids[idx]).unwrap();
            prop_assert_eq!(entry.reverted_by.as_deref(), Some(reundo_tx_id.as_str()));
        }

        prop_assert!(run_undo(&lib.db_path, None, true, &opts, &mut sink).is_err());
    }

    #[test]
    fn prop_oplog_rejects_conflicting_out_of_order_undo_safely(
        scenario in conflict_scenario_strategy(),
        suffix in "[a-z]{1,4}",
    ) {
        let lib = setup_library();
        let oplog_path = resolve_oplog_path(&lib.db_path, None);
        let mut sink = std::io::sink();
        let opts = MutationOptions::default();

        let tx1 = match scenario {
            ConflictScenario::TagCreateThenChild => {
                let p = format!("Root_{suffix}");
                let t1 = mutate_tag_create(&lib.db_path, &p, &opts, &mut sink)
                    .unwrap()
                    .tx_id
                    .unwrap();
                mutate_tag_create(&lib.db_path, &format!("{p}/Child"), &opts, &mut sink).unwrap();
                t1
            }
            ConflictScenario::TagCreateThenTagAdd => {
                let p = format!("Root_{suffix}");
                let t1 = mutate_tag_create(&lib.db_path, &p, &opts, &mut sink)
                    .unwrap()
                    .tx_id
                    .unwrap();
                mutate_tag_add(&lib.db_path, &p, &[lib.item_ids[0]], &opts, &mut sink).unwrap();
                t1
            }
            ConflictScenario::TagRenameThenOccupyOldName => {
                let p = format!("Orig_{suffix}");
                mutate_tag_create(&lib.db_path, &p, &opts, &mut sink).unwrap();
                let t1 = mutate_tag_rename(&lib.db_path, &p, &format!("New_{suffix}"), &opts, &mut sink)
                    .unwrap()
                    .tx_id
                    .unwrap();
                mutate_tag_create(&lib.db_path, &p, &opts, &mut sink).unwrap();
                t1
            }
            ConflictScenario::TagMoveThenOccupyOldPath => {
                let pa = format!("ParA_{suffix}");
                let pb = format!("ParB_{suffix}");
                let leaf = format!("Leaf_{suffix}");
                mutate_tag_create(&lib.db_path, &format!("{pa}/{leaf}"), &opts, &mut sink).unwrap();
                mutate_tag_create(&lib.db_path, &pb, &opts, &mut sink).unwrap();
                let t1 = mutate_tag_move(&lib.db_path, &format!("{pa}/{leaf}"), &pb, &opts, &mut sink)
                    .unwrap()
                    .tx_id
                    .unwrap();
                mutate_tag_create(&lib.db_path, &format!("{pa}/{leaf}"), &opts, &mut sink).unwrap();
                t1
            }
            ConflictScenario::TagMoveThenInvertParentCycle => {
                let parent = format!("Parent_{suffix}");
                let child = format!("Child_{suffix}");
                mutate_tag_create(&lib.db_path, &format!("{parent}/{child}"), &opts, &mut sink).unwrap();
                let t1 = mutate_tag_move(&lib.db_path, &format!("{parent}/{child}"), "/", &opts, &mut sink)
                    .unwrap()
                    .tx_id
                    .unwrap();
                mutate_tag_move(&lib.db_path, &parent, &child, &opts, &mut sink).unwrap();
                t1
            }
            ConflictScenario::MoveItemThenMoveAgain => {
                let t1 = mutate_move_to(&lib.db_path, "/archive", &[lib.item_ids[0]], true, &opts, &mut sink)
                    .unwrap()
                    .tx_id
                    .unwrap();
                mutate_move_to(&lib.db_path, "/Trash", &[lib.item_ids[0]], true, &opts, &mut sink).unwrap();
                t1
            }
            ConflictScenario::RenameItemThenOccupyOldName => {
                let t1 = mutate_rename_single(&lib.db_path, lib.item_ids[0], "temp_a.png", &opts, &mut sink)
                    .unwrap()
                    .tx_id
                    .unwrap();
                mutate_rename_single(&lib.db_path, lib.item_ids[1], "a.png", &opts, &mut sink).unwrap();
                t1
            }
        };

        let before_snap = take_snapshot(&lib.db_path, &lib.root_dir)?;
        let journal_len_before = read_journal(&oplog_path).unwrap().len();

        let res = run_undo(&lib.db_path, Some(&tx1), false, &opts, &mut sink);
        prop_assert!(
            matches!(res, Err(CliError::Usage(_) | CliError::AlreadyExists(_))),
            "conflicting out-of-order undo must fail with Usage/AlreadyExists for {:?}, got {:?}",
            scenario,
            res
        );

        let after_snap = take_snapshot(&lib.db_path, &lib.root_dir)?;
        let journal_len_after = read_journal(&oplog_path).unwrap().len();
        prop_assert_eq!(after_snap, before_snap);
        prop_assert_eq!(journal_len_after, journal_len_before);
    }

    #[test]
    fn prop_oplog_non_conflicting_out_of_order_undo_preserves_other_tx(
        r1 in 0i64..=5,
        r2 in 0i64..=5,
        cap2 in "[a-zA-Z0-9 ]{1,12}",
    ) {
        let lib = setup_library();
        let mut sink = std::io::sink();
        let opts = MutationOptions::default();

        let s0 = take_snapshot(&lib.db_path, &lib.root_dir)?;
        let tx1 = mutate_rate(&lib.db_path, r1, &[lib.item_ids[1]], &opts, &mut sink)
            .unwrap()
            .tx_id
            .unwrap();
        let _tx2 = mutate_rate(&lib.db_path, r2, &[lib.item_ids[3]], &opts, &mut sink).unwrap();
        let _tx3 = mutate_caption(&lib.db_path, &cap2, &[lib.item_ids[3]], &opts, &mut sink).unwrap();

        run_undo(&lib.db_path, Some(&tx1), false, &opts, &mut sink).unwrap();
        let after = take_snapshot(&lib.db_path, &lib.root_dir)?;
        // Item item_ids[1] is back to S0, while item_ids[3] retains tx2 & tx3 mutations.
        prop_assert_eq!(&after.items[&lib.item_ids[1]], &s0.items[&lib.item_ids[1]]);
        prop_assert_eq!(after.items[&lib.item_ids[3]].rating, Some(r2));
        prop_assert_eq!(after.items[&lib.item_ids[3]].caption.as_deref(), Some(cap2.as_str()));
    }
}
