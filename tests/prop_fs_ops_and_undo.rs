use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use proptest::prelude::*;
use rusqlite::Connection;
use tempfile::TempDir;
use walkdir::WalkDir;

use digikam_cli::doctor::run_doctor;
use digikam_cli::fs_ops::{
    mutate_move_manifest, mutate_move_to, mutate_rename_manifest, mutate_rename_single,
};
use digikam_cli::oplog::{read_journal, resolve_oplog_path, run_undo, MutationOptions};
use digikam_cli::relocate::{run_relocate, RelocateOptions, RelocateType};
use digikam_cli::scanner::{run_scan, MediaFilter, ScanOptions};
use digikam_cli::schema::{init_catalog, resolve_album_root_path};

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

const ALBUMS: &[&str] = &[
    "/",
    "/2026",
    "/archive",
    "/2026/picked",
    "/Trash",
    "/Trips/Japan",
];

const NAMES: &[&str] = &[
    "a.png", "b.png", "c.png", "d.png", "e.png", "f.png", "g.png",
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct ItemLoc {
    album_rel: String,
    name: String,
}

#[derive(Debug, Clone)]
struct ExpectedItem {
    id: i64,
    loc: ItemLoc,
    media_bytes: Vec<u8>,
    dot_xmp_bytes: Option<Vec<u8>>,
    base_xmp_bytes: Option<Vec<u8>>,
    file_size: i64,
    unique_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MountState {
    root_path: String,
    is_network: bool,
    case_sensitive: Option<bool>,
}

#[derive(Debug, Clone)]
struct ModelTx {
    tx_id: String,
    reverted: bool,
    is_undo: bool,
    item_changes: Vec<(i64, ItemLoc, ItemLoc)>,
    mount_change: Option<(MountState, MountState)>,
}

struct LibraryModel {
    db_path: PathBuf,
    mount_paths: Vec<PathBuf>,
    current_mount: MountState,
    known_albums: BTreeSet<String>,
    items: Vec<ExpectedItem>,
    history: Vec<ModelTx>,
}

impl LibraryModel {
    fn new(tmp: &TempDir) -> Self {
        let db_path = tmp.path().join("digikam4.db");
        init_catalog(&db_path, false).unwrap();

        let storage = tmp.path().join("storage");
        fs::create_dir_all(storage.join("2026")).unwrap();
        fs::create_dir_all(storage.join("archive")).unwrap();

        #[cfg(unix)]
        let mount_paths = {
            let m0 = tmp.path().join("mount_0");
            let m1 = tmp.path().join("mount_1");
            let m2 = tmp.path().join("mount_2");
            std::os::unix::fs::symlink(&storage, &m0).unwrap();
            std::os::unix::fs::symlink(&storage, &m1).unwrap();
            std::os::unix::fs::symlink(&storage, &m2).unwrap();
            vec![m0, m1, m2]
        };
        #[cfg(not(unix))]
        let mount_paths = vec![storage.clone()];

        let specs: &[(&str, &str, bool, bool)] = &[
            ("/2026", "a.png", true, false),
            ("/2026", "b.png", false, true),
            ("/2026", "c.png", true, true),
            ("/archive", "d.png", false, false),
            ("/archive", "e.png", true, false),
        ];

        let mut raw_items = Vec::new();
        for (idx, &(alb, name, has_dot, has_base)) in specs.iter().enumerate() {
            let rel_dir = alb.trim_start_matches('/');
            let dir = if rel_dir.is_empty() {
                storage.clone()
            } else {
                storage.join(rel_dir)
            };
            let media_path = dir.join(name);
            let mut media_bytes = minimal_png();
            media_bytes.extend_from_slice(format!("payload-{idx}").as_bytes());
            fs::write(&media_path, &media_bytes).unwrap();

            let dot_xmp_bytes = if has_dot {
                let bytes = format!("<xmp>dot-{idx}</xmp>").into_bytes();
                let mut p = media_path.as_os_str().to_os_string();
                p.push(".xmp");
                fs::write(Path::new(&p), &bytes).unwrap();
                Some(bytes)
            } else {
                None
            };

            let base_xmp_bytes = if has_base {
                let bytes = format!("<xmp>base-{idx}</xmp>").into_bytes();
                fs::write(media_path.with_extension("xmp"), &bytes).unwrap();
                Some(bytes)
            } else {
                None
            };

            raw_items.push((alb, name, media_bytes, dot_xmp_bytes, base_xmp_bytes));
        }

        let mut sink = std::io::sink();
        let scan_opts = ScanOptions {
            db_path: db_path.clone(),
            root_path: mount_paths[0].clone(),
            media: MediaFilter::All,
            full_rescan: false,
            no_exiftool: true,
            exiftool_only: false,
            prune_missing: false,
            ignore_globs: Vec::new(),
            include_hidden: false,
            jobs: Some(1),
            force: false,
        };
        let scan_report = run_scan(&scan_opts, &mut sink).unwrap();
        assert_eq!(scan_report.items_added, raw_items.len());

        let conn = Connection::open(&db_path).unwrap();
        let mut items = Vec::new();
        for (alb, name, media_bytes, dot_xmp_bytes, base_xmp_bytes) in raw_items {
            let (id, file_size, unique_hash): (i64, i64, String) = conn
                .query_row(
                    "SELECT i.id, i.fileSize, i.uniqueHash
                     FROM Images i JOIN Albums a ON a.id = i.album
                     WHERE a.relativePath = ?1 AND i.name = ?2",
                    rusqlite::params![alb, name],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            items.push(ExpectedItem {
                id,
                loc: ItemLoc {
                    album_rel: alb.to_string(),
                    name: name.to_string(),
                },
                media_bytes,
                dot_xmp_bytes,
                base_xmp_bytes,
                file_size,
                unique_hash,
            });
        }

        let mut known_albums = BTreeSet::new();
        known_albums.insert("/".to_string());
        known_albums.insert("/2026".to_string());
        known_albums.insert("/archive".to_string());

        let initial_resolved_root = fs::canonicalize(&mount_paths[0])
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let current_mount = MountState {
            root_path: initial_resolved_root,
            is_network: false,
            case_sensitive: None,
        };

        Self {
            db_path,
            mount_paths,
            current_mount,
            known_albums,
            items,
            history: Vec::new(),
        }
    }

    fn verify_invariants(&self) -> Result<(), TestCaseError> {
        let oplog_path = resolve_oplog_path(&self.db_path, None);
        let expected_journal_len = self.history.len();
        let actual_journal = read_journal(&oplog_path).unwrap();
        if actual_journal.len() != expected_journal_len {
            return Err(TestCaseError::fail(format!(
                "oplog length mismatch: actual={} expected={}",
                actual_journal.len(),
                expected_journal_len
            )));
        }

        // 1. Verify doctor passes with zero errors.
        let mut sink = std::io::sink();
        let doc = run_doctor(&self.db_path, &mut sink).unwrap();
        if !doc.healthy || !doc.integrity_ok || !doc.schema_ok || doc.orphans.total() != 0 {
            return Err(TestCaseError::fail(format!("doctor unhealthy: {doc:?}")));
        }
        if doc.orphans.images_with_null_album != 0 {
            return Err(TestCaseError::fail(format!(
                "images_with_null_album={}",
                doc.orphans.images_with_null_album
            )));
        }
        if doc.album_roots.len() != 1 || doc.album_roots[0].status != "ok" {
            return Err(TestCaseError::fail(format!(
                "album_roots unexpected: {:?}",
                doc.album_roots
            )));
        }
        let resolved_root = doc.album_roots[0]
            .resolved_path
            .clone()
            .ok_or_else(|| TestCaseError::fail("missing resolved_path"))?;
        if resolved_root != self.current_mount.root_path {
            return Err(TestCaseError::fail(format!(
                "resolved root mismatch: got {resolved_root}, expected {}",
                self.current_mount.root_path
            )));
        }

        // 2. Verify Catalog Images rows match expected items (zero lost or duplicated).
        let conn = Connection::open(&self.db_path).unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT i.id, a.relativePath, i.name, i.status, i.fileSize, i.uniqueHash,
                        ar.identifier, ar.specificPath
                 FROM Images i
                 JOIN Albums a ON a.id = i.album
                 JOIN AlbumRoots ar ON ar.id = a.albumRoot
                 ORDER BY i.id",
            )
            .unwrap();
        type DbImageRow = (
            i64,
            String,
            String,
            i64,
            i64,
            String,
            Option<String>,
            Option<String>,
        );
        let db_rows: Vec<DbImageRow> = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();

        if db_rows.len() != self.items.len() {
            return Err(TestCaseError::fail(format!(
                "Images row count mismatch: got {}, expected {}",
                db_rows.len(),
                self.items.len()
            )));
        }

        let mut seen_db_keys = BTreeSet::new();
        for (id, alb, name, status, fsize, hash, ident, spec) in &db_rows {
            if name.starts_with("__digikam_cli_tmp_") {
                return Err(TestCaseError::fail(format!(
                    "leftover temp name in DB: {name}"
                )));
            }
            if *status != 1 {
                return Err(TestCaseError::fail(format!(
                    "unexpected status {status} on item #{id}"
                )));
            }
            if !seen_db_keys.insert((alb.clone(), name.clone())) {
                return Err(TestCaseError::fail(format!(
                    "duplicate (album, name): {alb}/{name}"
                )));
            }
            let expected = self
                .items
                .iter()
                .find(|it| it.id == *id)
                .ok_or_else(|| TestCaseError::fail(format!("unexpected DB item #{id}")))?;
            if expected.loc.album_rel != *alb || expected.loc.name != *name {
                return Err(TestCaseError::fail(format!(
                    "item #{id} location mismatch: DB=({alb}, {name}) expected={:?}",
                    expected.loc
                )));
            }
            if expected.file_size != *fsize || expected.unique_hash != *hash {
                return Err(TestCaseError::fail(format!(
                    "item #{id} fingerprint/size changed: DB=({fsize}, {hash}) expected=({}, {})",
                    expected.file_size, expected.unique_hash
                )));
            }
            let rpath = resolve_album_root_path(ident.as_deref(), spec.as_deref());
            if rpath.as_deref() != Some(self.current_mount.root_path.as_str()) {
                return Err(TestCaseError::fail(format!(
                    "item #{id} resolved root {rpath:?} != {}",
                    self.current_mount.root_path
                )));
            }
        }

        // 3. Walk disk under resolved root and assert exact 1-to-1 file & sidecar parity.
        let root_path = Path::new(&resolved_root);
        let mut expected_files: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new();
        for item in &self.items {
            let trimmed = item.loc.album_rel.trim_start_matches('/');
            let dir = if trimmed.is_empty() {
                root_path.to_path_buf()
            } else {
                root_path.join(trimmed)
            };
            let media_path = dir.join(&item.loc.name);
            expected_files.insert(media_path.clone(), item.media_bytes.clone());
            if let Some(dot) = &item.dot_xmp_bytes {
                let mut sc = media_path.as_os_str().to_os_string();
                sc.push(".xmp");
                expected_files.insert(PathBuf::from(sc), dot.clone());
            }
            if let Some(base) = &item.base_xmp_bytes {
                expected_files.insert(media_path.with_extension("xmp"), base.clone());
            }
        }

        let mut actual_files: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new();
        for entry in WalkDir::new(root_path).follow_links(true) {
            let entry = entry.unwrap();
            let path = entry.path();
            if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
                if fname.starts_with(".digikam-cli-stage-") {
                    return Err(TestCaseError::fail(format!(
                        "leftover staging file on disk: {}",
                        path.display()
                    )));
                }
            }
            if entry.file_type().is_file() {
                actual_files.insert(path.to_path_buf(), fs::read(path).unwrap());
            }
        }

        if actual_files != expected_files {
            let actual_keys: BTreeSet<_> = actual_files.keys().collect();
            let expected_keys: BTreeSet<_> = expected_files.keys().collect();
            return Err(TestCaseError::fail(format!(
                "disk files mismatch!\nmissing={:?}\nextra={:?}",
                expected_keys.difference(&actual_keys).collect::<Vec<_>>(),
                actual_keys.difference(&expected_keys).collect::<Vec<_>>()
            )));
        }

        Ok(())
    }

    fn apply_item_moves(
        &mut self,
        tx_id: String,
        changes: Vec<(i64, ItemLoc, ItemLoc)>,
        created_albums: &[String],
    ) {
        for alb in created_albums {
            let mut built = String::new();
            for seg in alb
                .trim_start_matches('/')
                .split('/')
                .filter(|s| !s.is_empty())
            {
                built.push('/');
                built.push_str(seg);
                self.known_albums.insert(built.clone());
            }
        }
        for (id, _before, after) in &changes {
            let item = self.items.iter_mut().find(|i| i.id == *id).unwrap();
            item.loc = after.clone();
        }
        self.history.push(ModelTx {
            tx_id,
            reverted: false,
            is_undo: false,
            item_changes: changes,
            mount_change: None,
        });
    }
}

#[derive(Debug, Clone)]
enum FsAction {
    MoveTo {
        item_idxs: Vec<usize>,
        album_idx: usize,
        create_album: bool,
    },
    MoveSwapOrChain {
        item_a: usize,
        item_b: usize,
        item_c: usize,
        three_way: bool,
    },
    MoveManifest {
        pairs: Vec<(usize, usize)>,
        create_album: bool,
    },
    RenameSingle {
        item_idx: usize,
        name_idx: usize,
    },
    RenameSwapOrCycle {
        item_idxs: Vec<usize>,
        shift: usize,
    },
    RenameChain {
        item_a: usize,
        item_b: usize,
        fresh_name_idx: usize,
    },
    Relocate {
        mount_idx: usize,
        is_network: bool,
        case_sensitive: Option<bool>,
    },
    UndoLast,
    UndoByOffset {
        rev_offset: usize,
    },
}

fn action_strategy() -> impl Strategy<Value = FsAction> {
    prop_oneof![
        3 => (
            prop::collection::vec(0usize..5, 1..=3),
            0usize..ALBUMS.len(),
            any::<bool>(),
        ).prop_map(|(item_idxs, album_idx, create_album)| FsAction::MoveTo {
            item_idxs,
            album_idx,
            create_album,
        }),
        2 => (0usize..5, 0usize..5, 0usize..5, any::<bool>()).prop_map(
            |(item_a, item_b, item_c, three_way)| FsAction::MoveSwapOrChain {
                item_a,
                item_b,
                item_c,
                three_way,
            },
        ),
        2 => (
            prop::collection::vec((0usize..5, 0usize..ALBUMS.len()), 1..=4),
            any::<bool>(),
        ).prop_map(|(pairs, create_album)| FsAction::MoveManifest {
            pairs,
            create_album,
        }),
        2 => (0usize..5, 0usize..NAMES.len()).prop_map(|(item_idx, name_idx)| {
            FsAction::RenameSingle { item_idx, name_idx }
        }),
        3 => (prop::collection::vec(0usize..5, 2..=4), 1usize..=2).prop_map(
            |(item_idxs, shift)| FsAction::RenameSwapOrCycle { item_idxs, shift },
        ),
        2 => (0usize..5, 0usize..5, 0usize..NAMES.len()).prop_map(
            |(item_a, item_b, fresh_name_idx)| FsAction::RenameChain {
                item_a,
                item_b,
                fresh_name_idx,
            },
        ),
        2 => (
            0usize..3,
            any::<bool>(),
            prop_oneof![Just(None), Just(Some(true)), Just(Some(false))],
        ).prop_map(|(mount_idx, is_network, case_sensitive)| FsAction::Relocate {
            mount_idx,
            is_network,
            case_sensitive,
        }),
        3 => Just(FsAction::UndoLast),
        2 => (0usize..8).prop_map(|rev_offset| FsAction::UndoByOffset { rev_offset }),
    ]
}

fn check_batch_valid_against_model(
    model: &LibraryModel,
    proposed: &[(i64, ItemLoc)],
    create_album: bool,
) -> bool {
    let mut vacated = BTreeSet::new();
    let mut actual_moves = Vec::new();
    for (id, dst) in proposed {
        let cur = &model.items.iter().find(|i| i.id == *id).unwrap().loc;
        if cur != dst {
            vacated.insert((cur.album_rel.clone(), cur.name.clone()));
            actual_moves.push((*id, cur.clone(), dst.clone()));
        }
    }

    let mut targets = BTreeSet::new();
    for (_id, _src, dst) in &actual_moves {
        if !create_album && !model.known_albums.contains(&dst.album_rel) {
            return false;
        }
        let key = (dst.album_rel.clone(), dst.name.clone());
        if !targets.insert(key.clone()) {
            return false;
        }
        let occupied_by_other = model.items.iter().any(|it| {
            let cur_key = (it.loc.album_rel.clone(), it.loc.name.clone());
            cur_key == key && !vacated.contains(&cur_key)
        });
        if occupied_by_other {
            return false;
        }
    }
    true
}

fn try_execute_undo(model: &mut LibraryModel, target_idx: usize) -> Result<(), TestCaseError> {
    let tx_id = model.history[target_idx].tx_id.clone();
    let is_reverted = model.history[target_idx].reverted;
    let item_changes = model.history[target_idx].item_changes.clone();
    let mount_change = model.history[target_idx].mount_change.clone();

    let mut sink = std::io::sink();
    let res = run_undo(
        &model.db_path,
        Some(&tx_id),
        false,
        &MutationOptions::default(),
        &mut sink,
    );

    if is_reverted {
        prop_assert!(res.is_err(), "re-undoing {tx_id} must fail");
        return Ok(());
    }

    // Check whether all items are still at their post-tx locations and pre-tx destinations are unblocked.
    let mut items_match_after = true;
    let mut vacated = BTreeSet::new();
    for (id, _before, after) in &item_changes {
        let cur = &model.items.iter().find(|i| i.id == *id).unwrap().loc;
        if cur != after {
            items_match_after = false;
            break;
        }
        vacated.insert((cur.album_rel.clone(), cur.name.clone()));
    }

    let mut dest_clear = true;
    if items_match_after {
        for (_id, before, _after) in &item_changes {
            if !model.known_albums.contains(&before.album_rel) {
                dest_clear = false;
                break;
            }
            let key = (before.album_rel.clone(), before.name.clone());
            let blocked = model.items.iter().any(|it| {
                let cur_key = (it.loc.album_rel.clone(), it.loc.name.clone());
                cur_key == key && !vacated.contains(&cur_key)
            });
            if blocked {
                dest_clear = false;
                break;
            }
        }
    }

    if !items_match_after || !dest_clear {
        prop_assert!(
            res.is_err(),
            "conflicting out-of-order undo of {tx_id} must be rejected"
        );
        return Ok(());
    }

    let report =
        res.map_err(|e| TestCaseError::fail(format!("expected undo of {tx_id} to succeed: {e}")))?;
    prop_assert!(report.committed);
    let undo_tx_id = report.tx_id.unwrap();

    model.history[target_idx].reverted = true;
    if let Some((before_m, _after_m)) = &mount_change {
        model.current_mount = before_m.clone();
    }
    let mut inv_changes = Vec::with_capacity(item_changes.len());
    for (id, before, after) in item_changes {
        let item = model.items.iter_mut().find(|i| i.id == id).unwrap();
        item.loc = before.clone();
        inv_changes.push((id, after, before));
    }
    let inv_mount = mount_change.map(|(b, a)| (a, b));
    model.history.push(ModelTx {
        tx_id: undo_tx_id,
        reverted: false,
        is_undo: true,
        item_changes: inv_changes,
        mount_change: inv_mount,
    });
    Ok(())
}

proptest! {
    #![proptest_config(prop_config(64))]

    #[test]
    fn prop_fs_ops_relocate_undo_state_machine(
        actions in prop::collection::vec(action_strategy(), 6..=16)
    ) {
        let tmp = TempDir::new().unwrap();
        let mut model = LibraryModel::new(&tmp);
        model.verify_invariants()?;
        let mut sink = std::io::sink();

        for action in actions {
            match action {
                FsAction::MoveTo {
                    item_idxs,
                    album_idx,
                    create_album,
                } => {
                    let mut uniq_ids = Vec::new();
                    let mut seen = BTreeSet::new();
                    for idx in item_idxs {
                        let id = model.items[idx % model.items.len()].id;
                        if seen.insert(id) {
                            uniq_ids.push(id);
                        }
                    }
                    let target_alb = ALBUMS[album_idx % ALBUMS.len()].to_string();
                    let proposed: Vec<(i64, ItemLoc)> = uniq_ids
                        .iter()
                        .map(|&id| {
                            let cur = &model.items.iter().find(|i| i.id == id).unwrap().loc;
                            (
                                id,
                                ItemLoc {
                                    album_rel: target_alb.clone(),
                                    name: cur.name.clone(),
                                },
                            )
                        })
                        .collect();

                    let valid = check_batch_valid_against_model(&model, &proposed, create_album);
                    let res = mutate_move_to(
                        &model.db_path,
                        &target_alb,
                        &uniq_ids,
                        create_album,
                        &MutationOptions::default(),
                        &mut sink,
                    );
                    if valid {
                        let report = res.unwrap();
                        let changes: Vec<_> = proposed
                            .into_iter()
                            .filter_map(|(id, dst)| {
                                let src = model.items.iter().find(|i| i.id == id).unwrap().loc.clone();
                                (src != dst).then_some((id, src, dst))
                            })
                            .collect();
                        if changes.is_empty() {
                            prop_assert!(!report.committed);
                        } else {
                            prop_assert!(report.committed);
                            let created = if create_album {
                                vec![target_alb]
                            } else {
                                Vec::new()
                            };
                            model.apply_item_moves(report.tx_id.unwrap(), changes, &created);
                        }
                    } else {
                        prop_assert!(res.is_err());
                    }
                }
                FsAction::MoveSwapOrChain {
                    item_a,
                    item_b,
                    item_c,
                    three_way,
                } => {
                    let mut chosen = vec![item_a % 5];
                    for idx in [item_b % 5, item_c % 5] {
                        if !chosen.contains(&idx) && (chosen.len() < 2 || three_way) {
                            chosen.push(idx);
                        }
                    }
                    if chosen.len() >= 2 {
                        // Rotate albums among chosen items (only if no collision with unmoved items).
                        let ids: Vec<i64> = chosen.iter().map(|&i| model.items[i].id).collect();
                        let old_albs: Vec<String> =
                            chosen.iter().map(|&i| model.items[i].loc.album_rel.clone()).collect();
                        let mut proposed = Vec::new();
                        let mut manifest = Vec::new();
                        for (pos, &item_i) in chosen.iter().enumerate() {
                            let next_alb = old_albs[(pos + 1) % chosen.len()].clone();
                            let name = model.items[item_i].loc.name.clone();
                            proposed.push((
                                ids[pos],
                                ItemLoc {
                                    album_rel: next_alb.clone(),
                                    name,
                                },
                            ));
                            manifest.push(serde_json::json!({"id": ids[pos], "album": next_alb}));
                        }
                        let valid = check_batch_valid_against_model(&model, &proposed, false);
                        let json_str = serde_json::Value::Array(manifest).to_string();
                        let mut cursor = std::io::Cursor::new(json_str.as_bytes());
                        let res = mutate_move_manifest(
                            &model.db_path,
                            "-",
                            false,
                            &MutationOptions::default(),
                            &mut cursor,
                            &mut sink,
                        );
                        if valid {
                            let report = res.unwrap();
                            let changes: Vec<_> = proposed
                                .into_iter()
                                .filter_map(|(id, dst)| {
                                    let src = model.items.iter().find(|i| i.id == id).unwrap().loc.clone();
                                    (src != dst).then_some((id, src, dst))
                                })
                                .collect();
                            if changes.is_empty() {
                                prop_assert!(!report.committed);
                            } else {
                                prop_assert!(report.committed);
                                model.apply_item_moves(report.tx_id.unwrap(), changes, &[]);
                            }
                        } else {
                            prop_assert!(res.is_err());
                        }
                    }
                }
                FsAction::MoveManifest {
                    pairs,
                    create_album,
                } => {
                    let mut seen = BTreeSet::new();
                    let mut dedup = Vec::new();
                    for (item_i, alb_i) in pairs {
                        let id = model.items[item_i % model.items.len()].id;
                        if seen.insert(id) {
                            dedup.push((id, ALBUMS[alb_i % ALBUMS.len()].to_string()));
                        }
                    }
                    let proposed: Vec<(i64, ItemLoc)> = dedup
                        .iter()
                        .map(|(id, alb)| {
                            let cur = &model.items.iter().find(|i| i.id == *id).unwrap().loc;
                            (
                                *id,
                                ItemLoc {
                                    album_rel: alb.clone(),
                                    name: cur.name.clone(),
                                },
                            )
                        })
                        .collect();
                    let manifest: Vec<_> = dedup
                        .iter()
                        .map(|(id, alb)| serde_json::json!({"id": id, "album": alb}))
                        .collect();
                    let json_str = serde_json::Value::Array(manifest).to_string();
                    let mut cursor = std::io::Cursor::new(json_str.as_bytes());
                    let valid = check_batch_valid_against_model(&model, &proposed, create_album);
                    let res = mutate_move_manifest(
                        &model.db_path,
                        "-",
                        create_album,
                        &MutationOptions::default(),
                        &mut cursor,
                        &mut sink,
                    );
                    if valid {
                        let report = res.unwrap();
                        let changes: Vec<_> = proposed
                            .into_iter()
                            .filter_map(|(id, dst)| {
                                let src = model.items.iter().find(|i| i.id == id).unwrap().loc.clone();
                                (src != dst).then_some((id, src, dst))
                            })
                            .collect();
                        if changes.is_empty() {
                            prop_assert!(!report.committed);
                        } else {
                            prop_assert!(report.committed);
                            let created: Vec<String> = if create_album {
                                changes.iter().map(|(_, _, d)| d.album_rel.clone()).collect()
                            } else {
                                Vec::new()
                            };
                            model.apply_item_moves(report.tx_id.unwrap(), changes, &created);
                        }
                    } else {
                        prop_assert!(res.is_err());
                    }
                }
                FsAction::RenameSingle { item_idx, name_idx } => {
                    let item = &model.items[item_idx % model.items.len()];
                    let id = item.id;
                    let new_name = NAMES[name_idx % NAMES.len()].to_string();
                    let proposed = vec![(
                        id,
                        ItemLoc {
                            album_rel: item.loc.album_rel.clone(),
                            name: new_name.clone(),
                        },
                    )];
                    let valid = check_batch_valid_against_model(&model, &proposed, false);
                    let res = mutate_rename_single(
                        &model.db_path,
                        id,
                        &new_name,
                        &MutationOptions::default(),
                        &mut sink,
                    );
                    if valid {
                        let report = res.unwrap();
                        let src = model.items.iter().find(|i| i.id == id).unwrap().loc.clone();
                        let dst = proposed[0].1.clone();
                        if src == dst {
                            prop_assert!(!report.committed);
                        } else {
                            prop_assert!(report.committed);
                            model.apply_item_moves(report.tx_id.unwrap(), vec![(id, src, dst)], &[]);
                        }
                    } else {
                        prop_assert!(res.is_err());
                    }
                }
                FsAction::RenameSwapOrCycle { item_idxs, shift } => {
                    let mut chosen = Vec::new();
                    for idx in item_idxs {
                        let i = idx % model.items.len();
                        if !chosen.contains(&i) {
                            chosen.push(i);
                        }
                    }
                    if chosen.len() >= 2 {
                        let n = chosen.len();
                        let mut proposed = Vec::with_capacity(n);
                        let mut manifest = Vec::with_capacity(n);
                        for (pos, &i) in chosen.iter().enumerate() {
                            let target_name = model.items[chosen[(pos + shift) % n]].loc.name.clone();
                            let id = model.items[i].id;
                            let alb = model.items[i].loc.album_rel.clone();
                            proposed.push((
                                id,
                                ItemLoc {
                                    album_rel: alb,
                                    name: target_name.clone(),
                                },
                            ));
                            manifest.push(serde_json::json!({"id": id, "name": target_name}));
                        }
                        let valid = check_batch_valid_against_model(&model, &proposed, false);
                        let json_str = serde_json::Value::Array(manifest).to_string();
                        let mut cursor = std::io::Cursor::new(json_str.as_bytes());
                        let res = mutate_rename_manifest(
                            &model.db_path,
                            "-",
                            &MutationOptions::default(),
                            &mut cursor,
                            &mut sink,
                        );
                        if valid {
                            let report = res.unwrap();
                            let changes: Vec<_> = proposed
                                .into_iter()
                                .filter_map(|(id, dst)| {
                                    let src = model.items.iter().find(|i| i.id == id).unwrap().loc.clone();
                                    (src != dst).then_some((id, src, dst))
                                })
                                .collect();
                            if changes.is_empty() {
                                prop_assert!(!report.committed);
                            } else {
                                prop_assert!(report.committed);
                                model.apply_item_moves(report.tx_id.unwrap(), changes, &[]);
                            }
                        } else {
                            prop_assert!(res.is_err());
                        }
                    }
                }
                FsAction::RenameChain {
                    item_a,
                    item_b,
                    fresh_name_idx,
                } => {
                    let a = item_a % model.items.len();
                    let b = item_b % model.items.len();
                    if a != b {
                        let id_a = model.items[a].id;
                        let id_b = model.items[b].id;
                        let name_b = model.items[b].loc.name.clone();
                        let fresh = NAMES[fresh_name_idx % NAMES.len()].to_string();
                        let proposed = vec![
                            (
                                id_a,
                                ItemLoc {
                                    album_rel: model.items[a].loc.album_rel.clone(),
                                    name: name_b.clone(),
                                },
                            ),
                            (
                                id_b,
                                ItemLoc {
                                    album_rel: model.items[b].loc.album_rel.clone(),
                                    name: fresh.clone(),
                                },
                            ),
                        ];
                        let manifest = serde_json::json!([
                            {"id": id_a, "name": name_b},
                            {"id": id_b, "name": fresh},
                        ])
                        .to_string();
                        let mut cursor = std::io::Cursor::new(manifest.as_bytes());
                        let valid = check_batch_valid_against_model(&model, &proposed, false);
                        let res = mutate_rename_manifest(
                            &model.db_path,
                            "-",
                            &MutationOptions::default(),
                            &mut cursor,
                            &mut sink,
                        );
                        if valid {
                            let report = res.unwrap();
                            let changes: Vec<_> = proposed
                                .into_iter()
                                .filter_map(|(id, dst)| {
                                    let src = model.items.iter().find(|i| i.id == id).unwrap().loc.clone();
                                    (src != dst).then_some((id, src, dst))
                                })
                                .collect();
                            if changes.is_empty() {
                                prop_assert!(!report.committed);
                            } else {
                                prop_assert!(report.committed);
                                model.apply_item_moves(report.tx_id.unwrap(), changes, &[]);
                            }
                        } else {
                            prop_assert!(res.is_err());
                        }
                    }
                }
                FsAction::Relocate {
                    mount_idx,
                    is_network,
                    case_sensitive,
                } => {
                    let target_path = model.mount_paths[mount_idx % model.mount_paths.len()]
                        .to_str()
                        .unwrap()
                        .to_string();
                    let next_mount = MountState {
                        root_path: target_path.clone(),
                        is_network,
                        case_sensitive,
                    };
                    let rtype = if is_network {
                        RelocateType::Network
                    } else {
                        RelocateType::LocalPath
                    };
                    let opts = RelocateOptions {
                        from: &model.current_mount.root_path,
                        to: &target_path,
                        relocate_type: rtype,
                        uuid: None,
                        case_sensitive,
                        mutation: MutationOptions::default(),
                    };
                    let report = run_relocate(&model.db_path, &opts, &mut sink).unwrap();
                    if report.committed {
                        let before_m = model.current_mount.clone();
                        model.current_mount = next_mount.clone();
                        model.history.push(ModelTx {
                            tx_id: report.tx_id.unwrap(),
                            reverted: false,
                            is_undo: false,
                            item_changes: Vec::new(),
                            mount_change: Some((before_m, next_mount)),
                        });
                    }
                }
                FsAction::UndoLast => {
                    if let Some(target_idx) = model
                        .history
                        .iter()
                        .rposition(|tx| !tx.reverted && !tx.is_undo)
                    {
                        try_execute_undo(&mut model, target_idx)?;
                    } else {
                        let res = run_undo(
                            &model.db_path,
                            None,
                            true,
                            &MutationOptions::default(),
                            &mut sink,
                        );
                        prop_assert!(res.is_err());
                    }
                }
                FsAction::UndoByOffset { rev_offset } => {
                    let undoable: Vec<usize> = model
                        .history
                        .iter()
                        .enumerate()
                        .filter(|(_, tx)| !tx.reverted && !tx.is_undo)
                        .map(|(idx, _)| idx)
                        .collect();
                    if !undoable.is_empty() {
                        let pos = undoable.len() - 1 - (rev_offset % undoable.len());
                        try_execute_undo(&mut model, undoable[pos])?;
                    }
                }
            }

            // Assert all 3 invariants after EVERY step (both success and rejected failure).
            model.verify_invariants()?;
        }
    }
}
