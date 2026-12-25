# digikam-cli — v1 Design

## 1. Goals & Constraints

- **Target NAS:** TrueNAS (4 GB RAM, ZFS). Single static `x86_64-unknown-linux-musl` binary with bundled SQLite (`rusqlite`), ~15–25 MB RAM, zero mandatory host dependencies.
- **Scope:** digiKam Core Database (`digikam4.db`, schema v17) only ([ADR 0002](./adr/0002-core-database-only-scope.md)).
- **Interface:** CLI-first (`--json` / `--ndjson`, `--dry-run`, batch multi-file targeting) for humans, cron, and coding agents ([ADR 0003](./adr/0003-cli-first-over-mcp.md)).
- **Schema Guard:** Refuse writes against unknown/newer schema versions (≠ v17) unless `--force` is passed; allow read-only queries with a warning.

---

## 2. Crate Layout

Keep domain logic decoupled from CLI argument parsing so future wrappers (e.g. `mcp`) remain thin:

```text
digikam-cli/
├── Cargo.toml
├── GLOSSARY.md
├── docs/
│   ├── DESIGN.md
│   ├── BACKLOG.md
│   └── adr/
└── src/
    ├── main.rs            # clap CLI entrypoint + table/json/ndjson formatters
    ├── lib.rs             # library re-exports
    ├── schema/            # exact digiKam v17 SQLite DDL + triggers + version guard
    ├── fingerprint.rs     # uniqueHash v3 (first 100 KiB + 5×25 KiB sampled MD5)
    ├── metadata/          # native Rust EXIF/XMP/video parser + optional exiftool -stay_open
    ├── scanner.rs         # parallel directory walk + incremental/resumable scan
    ├── relocate.rs        # WAL checkpoint + AlbumRoots identifier/path rewriting
    ├── catalog.rs         # query, albums, tags, stats, tag/rate/label/caption mutations
    └── fs_ops.rs          # pre-flight validated batch move & rename (disk + Catalog)
```

---

## 3. CLI Command Surface (v1)

Global flags: `--db <path>` (or `DIGIKAM_DB`), `--json`, `--ndjson`, `--quiet`.

### Lifecycle
- `init <db-path>` — Create an empty schema v17 `digikam4.db` using digiKam's exact SQLite tables, indexes, triggers (`insert_tagstree`, `move_tagstree`, `delete_tagstree`, `delete_image`, `delete_album`, `delete_tag`, `delete_albumroot`), and seed `_Digikam_Internal_Tags_` + `Settings` (`DBVersion=17`, `DBVersionRequired=16`).
- `scan <root-path>` — Add or incrementally scan a **Collection Root** (250-item chunked commits, `SIGINT`/`SIGTERM` resumable):
  - `--media photos|videos|all` (default `all`)
  - `--full-rescan` (ignore `(modificationDate, fileSize)` skip cache)
  - `--no-exiftool` / `--exiftool-only` (default: native Rust fast-path + optional `exiftool -stay_open` fallback)
  - `--prune-missing` (default: mark missing files `status = 3` `Obsolete`, matching digiKam's `CollectionScanner`)
  - `--ignore <glob>` / `--include-hidden` (default ignores dotfiles/dirs, `.dtrash/`, `@eaDir/`, `.@__thumb/`, `.DS_Store`, `Thumbs.db`)
  - `--jobs <n>` (worker concurrency)
  - `--progress auto|always|never` (throttled stderr progress reporting)
- `relocate` — Prepare `digikam4.db` for another machine:
  - Checkpoints WAL (`PRAGMA wal_checkpoint(TRUNCATE)`).
  - Rewrites `AlbumRoots.identifier`, `specificPath`, and `caseSensitivity` via pure CLI flags:
    - `--from <path-or-root-id> --to <target-path> --type network|local-uuid|local-path [--uuid <uuid>] [--case-sensitive true|false]`
  - Targets Linux & macOS (`networkshareid:?mountpath=...`, `volumeid:?uuid=...`, `volumeid:?path=...`).
- `backup <dest-path>` — Create a consistent, WAL-safe point-in-time snapshot of `digikam4.db` via SQLite `VACUUM INTO` / Online Backup API (also available via `--backup` on mutating commands for disaster recovery).
- `history [--limit <n>]` / `undo [<tx-id>|--last] [--dry-run]` — Inspect and surgically reverse any committed mutation recorded in the external append-only operation journal (`<db>.oplog.jsonl`, stored alongside `digikam4.db` without altering digiKam's SQLite schema), reversing both Catalog rows and disk `move`/`rename` paths.
- `doctor` — Validate schema version, `PRAGMA integrity_check`, WAL state, orphaned rows, broken `AlbumRoots` paths, and duplicate **Content Fingerprints**.

### Query (Read-Only)
- `query` — Filter **Items** by `--album`, `--tag` (supports hierarchy), `--rating` (`>=4`, `0`, `3..5`), `--pick` (`none|rejected|pending|accepted`), `--color`, `--after` / `--before`, `--camera`, `--has-gps`, `--duplicates` (same `(uniqueHash, fileSize)`), `--untagged`, `--limit`, `--offset`.
- `albums` — List **Collection Roots** and **Albums** with item counts.
- `tags` — List **Tag** hierarchy (excluding `_Digikam_Internal_Tags_` by default, `--all` to include).
- `stats` — Summary counts (items by category, albums, tags, rated/unrated, duplicates).

### Mutate — Catalog Only (All Support Batch Targeting + `--dry-run`)
- `tag add <tag-path> [IDs...]` / `tag remove <tag-path> [IDs...]`
- `tag create <tag-path>` / `tag rename <old> <new>` / `tag move <tag-path> --under <parent>`
- `rate <0..5> [IDs...]`
- `label --pick <none|rejected|pending|accepted> | --color <none|red|orange|yellow|green|blue|magenta|gray|black|white> [IDs...]`
- `caption <text> [IDs...]`

### Mutate — Disk + Catalog (All Support Batch + `--dry-run`, No Hard Delete)
- `move --to <album-path> [IDs...]` — Move one or many **Items** (and paired `.xmp` **Sidecars** if present) to target **Album** on disk and update `Images.album` atomically. Creating/moving to a `Trash` folder serves as soft-delete.
- `rename <id> <new-name>` / `rename --manifest <file|->` — Rename a single **Item** or batch-rename many **Items** from a JSON manifest (`[{"id": 101, "name": "2025-05-01_tokyo_001.jpg"}, ...]`), moving paired `.xmp` **Sidecars** alongside.
- `album move <album-path> --to <dest> [--root <id>] [--create-parents]` / `album rename <album-path> <new-name> [--root <id>]` — Relocate or rename an entire **Album** subtree via `O(1)` directory rename with **Operation Journal** undo support.

### Agent Batching Contract
All item-mutating commands (`tag add/remove`, `rate`, `label`, `caption`, `move`, `rename`) support:
1. **Multiple positional targets** (`101 102 103`),
2. **`--ids-from-stdin`** (newline-separated IDs, JSON array of IDs, or `query --json`/`--ndjson` objects with an `id` field),
3. **JSON manifest on stdin** for `rename --manifest -` (and `move --manifest -` for multi-destination batch moves),
4. **Pre-flight validation before any disk write** (verify all sources exist, no destination collisions including paired `.xmp` **Sidecars**, writable targets) + **compensating disk rollback** on mid-batch OS rename errors + **single SQLite `BEGIN IMMEDIATE` transaction** for Catalog updates,
5. **`--dry-run`** returning the exact planned changes in JSON or table format.

---

## 4. digiKam v17 Compatibility Rules

Derived directly from upstream digiKam source:
- **DDL & Triggers:** Extracted from `core/data/database/dbconfig.xml.cmake.in` (SQLite section, schema v17).
- **Content Fingerprint (`uniqueHash` v3):** MD5 hex digest of first `100 KiB` + up to `5` evenly spaced `25 KiB` blocks across the remainder of the file (`dimg_metadata.cpp:518-647`), paired with `fileSize`.
- **Rescan Avoidance:** `CollectionScanner` skips rescanning when `Images.modificationDate` (UTC ISO-8601) equals `max(file_mtime, sidecar_mtime)` and `Images.fileSize` matches disk (`collectionscanner_scan.cpp:889-970`, `itemscanner.cpp:138-150`).
- **Internal Tags:** Pick labels and color labels are stored in `ImageTags` referencing `_Digikam_Internal_Tags_` child tags, not as columns on `Images`.
- **Verification Gate:** Every milestone must be verified by opening a `digikam-cli`-generated `digikam4.db` in real desktop digiKam and confirming: (1) zero unexpected rescans, (2) intact albums, tags, ratings, pick/color labels, GPS, and EXIF metadata.
