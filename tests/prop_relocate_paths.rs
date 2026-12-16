use std::fs;
use std::io::Sink;
use std::path::Path;

use proptest::prelude::*;
use rusqlite::Connection;
use tempfile::TempDir;

use digikam_cli::doctor::run_doctor;
use digikam_cli::oplog::{run_undo, MutationOptions};
use digikam_cli::relocate::{
    percent_encode_query_value, run_relocate, CaseSensitivity, CollectionRootType, RelocateOptions,
    RelocateType,
};
use digikam_cli::schema::{init_catalog, percent_decode, resolve_album_root_path};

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

fn trim_trailing_slash_oracle(raw: &str) -> String {
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

fn special_segment_strategy() -> impl Strategy<Value = String> {
    let token = prop_oneof![
        "[a-zA-Z0-9._~-]{1,6}",
        Just(" ".to_string()),
        Just("%".to_string()),
        Just("%20".to_string()),
        Just("%25".to_string()),
        Just("&".to_string()),
        Just("=".to_string()),
        Just("?".to_string()),
        Just("#".to_string()),
        Just("+".to_string()),
        Just("写真".to_string()),
        Just("café".to_string()),
        Just("🌸".to_string()),
    ];
    prop::collection::vec(token, 1..=5).prop_map(|parts| parts.concat())
}

fn abs_path_with_optional_trailing_slash() -> impl Strategy<Value = String> {
    prop_oneof![
        1 => Just("/".to_string()),
        9 => (
            prop::collection::vec(special_segment_strategy(), 1..=4),
            0usize..=3
        ).prop_map(|(segs, trailing)| {
            format!("/{}{}", segs.join("/"), "/".repeat(trailing))
        })
    ]
}

fn disk_safe_special_dir_name() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("Photos".to_string()),
        Just("My Photos & Videos".to_string()),
        Just("100% Pure".to_string()),
        Just("key=val#frag".to_string()),
        Just("query?plus+space".to_string()),
        Just("写真_café_2026".to_string()),
        Just("Archive (v2)".to_string()),
    ]
}

#[derive(Debug, Clone)]
struct RelocateStepSpec {
    relocate_type: RelocateType,
    dir_idx: usize,
    trailing_slashes: usize,
    case_sensitive: Option<bool>,
    with_dtrash_uuid: bool,
    from_mode: u8,
}

fn relocate_step_strategy(num_dirs: usize) -> impl Strategy<Value = RelocateStepSpec> {
    (
        prop_oneof![
            Just(RelocateType::Network),
            Just(RelocateType::LocalPath),
            Just(RelocateType::LocalUuid),
        ],
        0usize..num_dirs,
        0usize..=2,
        prop_oneof![Just(None), Just(Some(true)), Just(Some(false))],
        any::<bool>(),
        0u8..3,
    )
        .prop_map(
            |(
                relocate_type,
                dir_idx,
                trailing_slashes,
                case_sensitive,
                with_dtrash_uuid,
                from_mode,
            )| {
                RelocateStepSpec {
                    relocate_type,
                    dir_idx,
                    trailing_slashes,
                    case_sensitive,
                    with_dtrash_uuid,
                    from_mode,
                }
            },
        )
}

#[test]
fn percent_decode_handles_malformed_sequences_without_panicking() {
    for raw in ["%", "%2", "%ZZ", "%G0", "abc%2", "%%20", "\u{00e9}%"] {
        let decoded = percent_decode(raw);
        assert!(!decoded.is_empty());
    }
    assert_eq!(percent_decode(""), "");
    assert_eq!(
        percent_decode(&percent_encode_query_value("/a b/100%&x=y#z?q+1/写真/")),
        "/a b/100%&x=y#z?q+1/写真/"
    );
}

proptest! {
    #![proptest_config(prop_config(128))]

    #[test]
    fn prop_percent_encode_decode_roundtrip(
        s in prop_oneof![
            any::<String>(),
            prop::collection::vec(special_segment_strategy(), 1..=6).prop_map(|v| v.join("/")),
        ]
    ) {
        let encoded = percent_encode_query_value(&s);

        // Encoding invariant: pure ASCII, no unencoded URL query delimiters or spaces.
        prop_assert!(encoded.is_ascii(), "encoded output must be ASCII: {encoded}");
        for ch in [' ', '&', '=', '?', '#', '+'] {
            prop_assert!(!encoded.contains(ch), "unencoded delimiter '{ch}' in '{encoded}'");
        }
        let bytes = encoded.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                prop_assert!(i + 2 < bytes.len(), "truncated % escape in '{encoded}'");
                prop_assert!(
                    bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit(),
                    "invalid hex escape in '{encoded}'"
                );
                prop_assert!(
                    !bytes[i + 1].is_ascii_lowercase() && !bytes[i + 2].is_ascii_lowercase(),
                    "expected uppercase hex in '{encoded}'"
                );
                i += 3;
            } else {
                i += 1;
            }
        }

        // Roundtrip fidelity.
        prop_assert_eq!(percent_decode(&encoded), s);
    }

    #[test]
    fn prop_resolve_album_root_path_roundtrip(
        raw_path in abs_path_with_optional_trailing_slash(),
        is_network in any::<bool>(),
        extra_before in any::<bool>(),
        extra_after in any::<bool>(),
        spec_kind in 0u8..4,
        sub_seg in special_segment_strategy(),
    ) {
        let clean = trim_trailing_slash_oracle(&raw_path);
        let encoded = percent_encode_query_value(&clean);
        let key = if is_network { "mountpath" } else { "path" };
        let scheme = if is_network { "networkshareid" } else { "volumeid" };

        let mut query_parts = Vec::new();
        if extra_before {
            query_parts.push("foo=bar%26baz".to_string());
        }
        query_parts.push(format!("{key}={encoded}"));
        if extra_after {
            query_parts.push("uuid=1234-ABCD".to_string());
        }
        let ident = format!("{scheme}:?{}", query_parts.join("&"));

        let sub_path = format!("/{sub_seg}");
        let specific: Option<&str> = match spec_kind {
            0 => None,
            1 => Some(""),
            2 => Some("/"),
            _ => Some(sub_path.as_str()),
        };

        let resolved = resolve_album_root_path(Some(&ident), specific);
        let expected = match spec_kind {
            0..=2 => Some(clean),
            _ => Some(format!("{}/{}", clean.trim_end_matches('/'), sub_seg)),
        };
        prop_assert_eq!(resolved, expected);
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct ExpectedRoot {
    identifier: String,
    specific_path: String,
    case_sensitivity: i64,
    root_type: i64,
    resolved_path: Option<String>,
}

fn assert_db_root_matches(
    db_path: &Path,
    root_id: i64,
    expected: &ExpectedRoot,
    sink: &mut Sink,
) -> Result<(), TestCaseError> {
    let conn = Connection::open(db_path).unwrap();
    let (ident, spec, case_sens, rtype): (String, String, i64, i64) = conn
        .query_row(
            "SELECT identifier, specificPath, caseSensitivity, type FROM AlbumRoots WHERE id = ?1",
            [root_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();

    if ident != expected.identifier
        || spec != expected.specific_path
        || case_sens != expected.case_sensitivity
        || rtype != expected.root_type
    {
        return Err(TestCaseError::fail(format!(
            "AlbumRoots mismatch: got ({ident:?}, {spec:?}, {case_sens}, {rtype}), expected {expected:?}"
        )));
    }

    let resolved = resolve_album_root_path(Some(&ident), Some(&spec));
    if resolved != expected.resolved_path {
        return Err(TestCaseError::fail(format!(
            "resolve_album_root_path mismatch: got {resolved:?}, expected {:?}",
            expected.resolved_path
        )));
    }

    let doc = run_doctor(db_path, sink).unwrap();
    if !doc.healthy || !doc.integrity_ok || !doc.schema_ok || doc.orphans.total() != 0 {
        return Err(TestCaseError::fail(format!("doctor unhealthy: {doc:?}")));
    }
    let expected_status = if expected.resolved_path.is_some() {
        "ok"
    } else {
        "unverified"
    };
    if doc.album_roots.len() != 1 || doc.album_roots[0].status != expected_status {
        return Err(TestCaseError::fail(format!(
            "doctor album_root status mismatch: {:?}",
            doc.album_roots
        )));
    }

    Ok(())
}

proptest! {
    #![proptest_config(prop_config(64))]

    #[test]
    fn prop_relocate_and_undo_roundtrip_across_special_paths(
        dir_names in prop::collection::vec(disk_safe_special_dir_name(), 2..=4),
        steps in prop::collection::vec(relocate_step_strategy(4), 1..=5),
    ) {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("digikam4.db");
        init_catalog(&db_path, false).unwrap();

        // Build distinct real directories on disk with spaces, Unicode, %, &, =, #
        let mut dirs = Vec::with_capacity(dir_names.len());
        for (idx, name) in dir_names.iter().enumerate() {
            let p = tmp.path().join(format!("{idx}_{name}"));
            fs::create_dir_all(&p).unwrap();
            dirs.push(p);
        }

        let init_dir = dirs[0].to_str().unwrap().to_string();
        let init_ident = format!("volumeid:?path={}", percent_encode_query_value(&init_dir));
        let root_id: i64 = {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute(
                "INSERT INTO AlbumRoots (label, status, type, identifier, specificPath, caseSensitivity)
                 VALUES ('Main', 0, 1, ?1, '/', 2)",
                [&init_ident],
            )
            .unwrap();
            conn.last_insert_rowid()
        };

        let initial_state = ExpectedRoot {
            identifier: init_ident,
            specific_path: "/".to_string(),
            case_sensitivity: 2,
            root_type: CollectionRootType::VolumeHardWired as i64,
            resolved_path: Some(init_dir),
        };
        let mut state_stack = vec![initial_state.clone()];
        let mut sink = std::io::sink();
        let mut committed_steps = 0usize;

        for (step_idx, spec) in steps.iter().enumerate() {
            let target_dir = &dirs[spec.dir_idx % dirs.len()];
            let dtrash_uuid_file = target_dir.join(".dtrash").join("digikam.uuid");
            let file_uuid = format!("file-uuid-{step_idx}");
            if spec.relocate_type == RelocateType::LocalUuid && spec.with_dtrash_uuid {
                fs::create_dir_all(target_dir.join(".dtrash")).unwrap();
                fs::write(&dtrash_uuid_file, format!("{file_uuid}\n")).unwrap();
            } else if dtrash_uuid_file.exists() {
                fs::remove_file(&dtrash_uuid_file).unwrap();
            }

            let cur = state_stack.last().unwrap().clone();
            let from_arg = match (spec.from_mode, cur.resolved_path.as_deref()) {
                (0, _) => root_id.to_string(),
                (1, Some(resolved)) => format!("{resolved}/"),
                _ => cur.identifier.clone(),
            };

            let clean_to = target_dir.to_str().unwrap().to_string();
            let to_arg = format!("{clean_to}{}", "/".repeat(spec.trailing_slashes));
            let uuid_val = format!("VOL-UUID-{step_idx}");
            let uuid_opt = if spec.relocate_type == RelocateType::LocalUuid {
                Some(uuid_val.as_str())
            } else {
                None
            };

            let opts = RelocateOptions {
                from: &from_arg,
                to: &to_arg,
                relocate_type: spec.relocate_type,
                uuid: uuid_opt,
                case_sensitive: spec.case_sensitive,
                mutation: MutationOptions::default(),
            };

            let report = run_relocate(&db_path, &opts, &mut sink).unwrap();
            let expected_case = CaseSensitivity::from_override(spec.case_sensitive) as i64;
            let (exp_ident, exp_spec, exp_type, exp_resolved) = match spec.relocate_type {
                RelocateType::Network => (
                    format!("networkshareid:?mountpath={}", percent_encode_query_value(&clean_to)),
                    "/".to_string(),
                    CollectionRootType::Network as i64,
                    Some(clean_to.clone()),
                ),
                RelocateType::LocalPath => (
                    format!("volumeid:?path={}", percent_encode_query_value(&clean_to)),
                    "/".to_string(),
                    CollectionRootType::VolumeHardWired as i64,
                    Some(clean_to.clone()),
                ),
                RelocateType::LocalUuid => {
                    let mut ident = format!("volumeid:?uuid={}", percent_encode_query_value(&uuid_val));
                    if spec.with_dtrash_uuid {
                        ident.push_str("&fileuuid=");
                        ident.push_str(&percent_encode_query_value(&file_uuid));
                    }
                    (
                        ident,
                        clean_to.clone(),
                        CollectionRootType::VolumeHardWired as i64,
                        None,
                    )
                }
            };

            let expected = ExpectedRoot {
                identifier: exp_ident,
                specific_path: exp_spec,
                case_sensitivity: expected_case,
                root_type: exp_type,
                resolved_path: exp_resolved,
            };

            if expected != cur {
                prop_assert!(report.committed);
                state_stack.push(expected.clone());
                committed_steps += 1;
            } else {
                prop_assert!(!report.committed);
            }

            assert_db_root_matches(&db_path, root_id, &expected, &mut sink)?;
        }

        // Unwind every committed relocation and assert exact restoration at every step.
        for _ in 0..committed_steps {
            let report = run_undo(&db_path, None, true, &MutationOptions::default(), &mut sink).unwrap();
            prop_assert!(report.committed);
            state_stack.pop();
            let expected = state_stack.last().unwrap();
            assert_db_root_matches(&db_path, root_id, expected, &mut sink)?;
        }

        prop_assert_eq!(state_stack.len(), 1);
        prop_assert_eq!(&state_stack[0], &initial_state);
    }
}
