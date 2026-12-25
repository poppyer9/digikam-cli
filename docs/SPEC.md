# Spec: digikam-cli v1 Core CLI

Status: implemented (v1)

## Problem Statement

Managing a large photo and video library stored on a low-RAM TrueNAS appliance (4 GB RAM, ZFS) with desktop digiKam has three painful bottlenecks:

1. **Slow initial indexing over the network:** Running desktop digiKam over SMB/NFS to crawl, hash, and extract metadata from tens or hundreds of thousands of files is slow and fragile, while running full digiKam (Qt/KDE/VNC/Docker) on a 4 GB NAS starves ZFS ARC and breaks across TrueNAS appliance upgrades.
2. **Painful cross-device reuse:** Moving a **Catalog** (`digikam4.db`) from a NAS to one or more Linux/macOS desktop clients requires cleanly flushing SQLite WAL state and rewriting **Collection Root** identifiers and paths without triggering a full desktop rescan.
3. **No agent-friendly, reversible management interface:** digiKam is strictly a desktop GUI app with no CLI for querying, batch-tagging, rating, labeling, captioning, or organizing **Items** — and autonomous agents need strong zero-data-loss guarantees (dry-run previews, atomic transactions, reversible operation history, and point-in-time snapshots).

## Solution

Build `digikam-cli`, a standalone, single-binary Rust CLI (compilable as a static `x86_64-unknown-linux-musl` binary with bundled SQLite) scoped strictly to digiKam's Core Database (`digikam4.db`, schema v17). It runs headlessly on a 4 GB TrueNAS box with minimal RAM (~15–25 MB) and zero mandatory host dependencies to initialize and incrementally scan a **Catalog**, relocate it cleanly for Linux/macOS desktop clients, verify health, back up snapshots for disaster recovery, record every committed mutation in an append-only operation journal for surgical `undo`, and provide a structured `--json` / `--ndjson` + `--dry-run` batch CLI so both humans and AI agents can organize their library with zero irreversible data loss.

## User Stories

### Catalog Initialization, Safety & Reversibility
1. As a NAS administrator, I want to initialize a fresh digiKam v17 **Catalog** on disk with exact tables, indexes, SQLite triggers, internal tags, and schema version settings, so that desktop digiKam opens it immediately without migration errors.
2. As a user, I want `digikam-cli` to refuse write operations against any **Catalog** whose schema version is not v17 (unless I explicitly pass `--force`), so that a future digiKam upgrade never causes silent database corruption.
3. As a user, I want read-only commands to work with a warning on newer/unknown schema versions, so that I can still inspect a **Catalog** after upgrading desktop digiKam.
4. As a user, I want to create a consistent point-in-time backup snapshot of a **Catalog** (`backup <dest>`, and optional pre-mutation `--backup`), so that I can recover the entire **Catalog** in a disaster.
5. As an AI agent or user, I want every committed write command (`tag`, `rate`, `label`, `caption`, `move`, `rename`, `relocate`) to append an entry with exact `before` and `after` state to an external append-only operation journal alongside `digikam4.db` (never altering digiKam's SQLite schema), so that I can inspect what was committed via `history` and reverse any change via `undo` (including moving files back out of `Trash/`).
6. As a user, I want a `doctor` command that checks SQLite integrity, schema version, WAL state, orphaned rows, broken **Collection Root** paths, and duplicate **Content Fingerprints**, so that I can verify **Catalog** health before opening it in desktop digiKam.

### Headless NAS Scanning & Indexing
7. As a TrueNAS user, I want to run `digikam-cli scan` directly on the NAS against a local media folder using a single static binary with low RAM usage, so that initial **Catalog** creation runs at local ZFS speed without starving ZFS ARC or installing host packages.
8. As a user, I want `scan` to compute digiKam's exact **Content Fingerprint** (`uniqueHash` v3: first 100 KiB + up to 5 evenly spaced 25 KiB blocks MD5, paired with byte size), so that desktop digiKam recognizes every **Item** and reuses thumbnails without re-hashing.
9. As a user, I want `scan` to parse common photo, video, and **Sidecar** formats (JPEG, TIFF, PNG, HEIF/AVIF, MP4/MOV, `.xmp`) natively in parallel across worker threads, so that indexing runs fast with zero external dependencies.
10. As a user, I want `scan` to optionally fall back to a persistent `exiftool` worker for proprietary RAW or unsupported formats when `exiftool` is available (with `--no-exiftool` and `--exiftool-only` overrides), so that I get full metadata coverage when installed without making it a hard dependency.
11. As a user, I want `scan` to read existing `.xmp` **Sidecars** (overlaying them on embedded metadata) and record `max(file_mtime, sidecar_mtime)` as the **Item**'s modification timestamp, so that desktop digiKam does not trigger spurious rescans on first open.
12. As a user, I want `scan` to support a `--media photos|videos|all` flag (defaulting to `all`), so that I can index photos first and add videos later if desired.
13. As a user, I want re-running `scan` to be incremental and resumable (skipping **Items** whose modification timestamp and byte size match, rescanning modified files, and inserting new files), so that interrupted scans or newly added folders update quickly.
14. As a user, I want a `--full-rescan` flag to force re-reading metadata even when timestamps and sizes match, so that I can refresh metadata after installing `exiftool` or updating parsers.
15. As a user, I want `scan` to ignore hidden dotfiles/directories and common NAS junk folders (`.dtrash/`, `@eaDir/`, `.@__thumb/`, `.DS_Store`, `Thumbs.db`) by default, with `--ignore` and `--include-hidden` overrides, so that system artifacts never pollute the **Catalog**.
16. As a user, I want `scan` to mark previously indexed **Items** that are missing from disk as obsolete (`status = 3`) by default and only hard-remove them with `--prune-missing`, so that temporarily moved files retain their metadata and can be re-matched by **Content Fingerprint**.

### Cross-Device Relocation
17. As a desktop user, I want to relocate a NAS-built **Catalog** for my Linux or macOS desktop using pure CLI flags (no config file required), so that I can remap **Collection Roots** to network share mounts (`networkshareid:?mountpath=...`) or local drives (`volumeid:?uuid=...` / `volumeid:?path=...`) with accurate case-sensitivity settings.
18. As a desktop user, I want `relocate` to checkpoint and truncate the SQLite WAL cleanly before I copy the **Catalog**, so that transferring the single `digikam4.db` file never loses uncommitted WAL frames.
19. As a desktop user, I want desktop digiKam to open a relocated **Catalog** without rescanning unchanged **Items**, so that all indexing work done on the NAS is immediately reusable.

### Querying & Inspection (Human & Agent)
20. As a human user, I want commands to print compact, readable tables by default, so that interactive terminal use is pleasant without piping through external formatters.
21. As an AI agent, I want `--json` and `--ndjson` output modes with deterministic exit codes across all commands, so that I can parse **Catalog** state reliably and stream large query results.
22. As an AI agent, I want to query **Items** by **Album**, hierarchical **Tag**, rating range, pick label, color label, date range, camera model, GPS presence, exact duplicate **Content Fingerprint**, and untagged/unrated status (with `--limit` and `--offset`), so that I can locate exact subsets of photos to organize.
23. As an AI agent, I want `albums`, `tags`, and `stats` commands, so that I can discover the existing folder tree, **Tag** taxonomy (excluding **Internal Tags** unless `--all` is passed), and library summary before proposing changes.

### Batch Catalog Mutations
24. As an AI agent, I want to create, rename, and reparent hierarchical **Tags** and add/remove **Tags** across many **Items** in a single command, relying on digiKam's SQLite triggers to keep tag hierarchy closure tables consistent.
25. As an AI agent, I want to batch-set ratings (`0..5`), pick labels (`none|rejected|pending|accepted`), color labels (`none|red|orange|yellow|green|blue|magenta|gray|black|white`), and captions across many **Items** in one atomic transaction.
26. As an AI agent, I want all **Item**-mutating commands to accept multiple positional IDs or `--ids-from-stdin` (accepting newline IDs, JSON arrays, or piped `query --json`/`--ndjson` records), so that I can process hundreds of photos in one call instead of hundreds of shell invocations.
27. As an AI agent, I want every mutating command (including `undo`) to support `--dry-run`, so that I can preview exact planned changes in JSON or table format before modifying the **Catalog** or disk.
28. As a user, I want all **Catalog**-only mutations to execute inside a single SQLite `BEGIN IMMEDIATE` transaction, so that any mid-batch validation or I/O error rolls back completely with zero partial state.
29. As a user, I want v1 metadata mutations to write only to the **Catalog** and never modify original media files or auto-write `.xmp` **Sidecars**, so that agent edits stay fast, atomic, and reversible.

### Safe Batch Disk + Catalog Mutations
30. As an AI agent, I want to batch-move **Items** (and their paired `.xmp` **Sidecars**, if present) into another **Album** (including a `Trash` folder for soft-deletion) while updating the **Catalog** atomically, so that folder organization stays in sync with digiKam.
31. As an AI agent, I want to rename a single **Item** or batch-rename many **Items** via a JSON manifest (`--manifest <file|->` with `id` and target `name`, moving paired `.xmp` **Sidecars** alongside), so that I can apply bespoke EXIF/content-based filenames to hundreds of photos in one call.
32. As an AI agent, I want `move` to also accept a JSON `--manifest` for multi-destination batch moves, so that I can sort a mixed folder into many destination **Albums** in one call.
33. As a user, I want `move` and `rename` to pre-flight validate every source path, destination path, collision, and directory writability before touching disk, and to perform compensating rollback of already-moved files on disk if an unexpected mid-batch rename fails, so that disk and **Catalog** never end up out of sync.
34. As a user, I want `digikam-cli` to never expose a hard permanent `delete` command, so that an autonomous agent can never irreversibly destroy original photos.

## Implementation Decisions

- **Language & packaging:** Standalone Rust workspace/crate with bundled SQLite (`rusqlite`) targeting `x86_64-unknown-linux-musl` for TrueNAS and native targets for Linux/macOS desktops, keeping dependencies minimal so memory usage stays around 15–25 MB (per ADR 0001).
- **Library + thin CLI architecture:** Separate core domain logic (schema, fingerprinting, metadata extraction, scanning, relocation, catalog queries/mutations, operation journal, backup, and filesystem operations) into a library crate consumed by a thin CLI binary, so a future MCP wrapper can reuse the exact core without redesign (per ADR 0003).
- **Schema fidelity:** Embed digiKam's exact SQLite v17 DDL, indexes, and cascade/closure triggers (`insert_tagstree`, `move_tagstree`, `delete_tagstree`, `delete_image`, `delete_album`, `delete_tag`, `delete_albumroot`) directly from digiKam's SQLite schema definition, seeding `_Digikam_Internal_Tags_` and `Settings` (`DBVersion=17`, `DBVersionRequired=16`). Enforce strict v17 write guard unless `--force`.
- **Content Fingerprint (`uniqueHash` v3):** Implement digiKam's exact v3 algorithm (MD5 of the first 100 KiB + up to 5 evenly spaced 25 KiB blocks across the remaining bytes, paired with file size), reading at most 225 KiB per file regardless of media size.
- **Metadata extraction pipeline:** Use native Rust parsers across worker threads for JPEG, TIFF, PNG, HEIF/AVIF, MP4/MOV, and `.xmp` **Sidecars**, with an optional persistent `exiftool` fallback boundary for RAW/unsupported formats (per ADR 0005). When a `.xmp` **Sidecar** exists, overlay it on embedded metadata and store `max(file_mtime, sidecar_mtime)` in UTC ISO-8601.
- **Catalog-only writes in v1:** Mutations update `digikam4.db` exclusively; pick and color labels are written as **Internal Tags** in `ImageTags` rather than table columns (per ADR 0004).
- **Zero-data-loss, transaction & rollback safety:**
  - Wrap all **Catalog** writes in explicit `BEGIN IMMEDIATE ... COMMIT` SQLite transactions for crash and validation atomicity.
  - Maintain an external append-only JSONL operation journal alongside `digikam4.db` (default `<db>.oplog.jsonl`, never adding custom tables to `digikam4.db`) recording `tx_id`, timestamp, command, and exact `before`/`after` state for every committed mutation, enabling `history` inspection and surgical `undo <tx_id|--last>` across both **Catalog** and disk (`move`/`rename`).
  - Provide a `backup <dest>` command (and optional `--backup` flag on mutating commands) using SQLite's `VACUUM INTO` / Online Backup API for consistent, WAL-safe disaster-recovery snapshots.
  - For disk + **Catalog** mutations (`move`, `rename`), run full pre-flight validation (existence, collision checks including paired `.xmp` **Sidecars**, destination album creation/writability) before touching disk; track completed disk renames so any mid-batch OS failure triggers compensating rollback on disk before rolling back the SQLite transaction.
- **Relocation without config files:** `relocate` checkpoints WAL (`PRAGMA wal_checkpoint(TRUNCATE)`) and rewrites `AlbumRoots.identifier`, `specificPath`, and `caseSensitivity` via pure CLI flags supporting Linux and macOS (`networkshareid:?mountpath=...`, `volumeid:?uuid=...`, `volumeid:?path=...`).
- **Album-level moves & renames:** `album move` and `album rename` relocate entire **Album** subtrees via `O(1)` directory rename with full **Operation Journal** undo support.
- **Chunked, resumable scanning:** `scan` commits in 250-item chunks with throttled stderr progress (`--progress auto|always|never`) so `SIGINT`/`SIGTERM` resumes cleanly.
- **CLI contract:** Compact human table default, `--json` and `--ndjson` structured outputs, `--dry-run` on all mutating commands, multi-ID positional args + `--ids-from-stdin` + JSON `--manifest` for batch `rename`/`move`.

## Testing Decisions

- **What makes a good test:** Test observable external behavior only — CLI exit codes, stdout (`--json`/`--ndjson` and table), stderr diagnostics, resulting SQLite rows/triggers/integrity, operation journal entries, and resulting files on disk — never internal helper functions or private data structures.
- **Primary testing seam (1 seam for almost everything):** Invoke the CLI entrypoint (`digikam-cli` binary / top-level `run` function) against real temporary directories containing minimal valid media fixtures (JPEG, PNG, TIFF, HEIF/MP4, `.xmp` **Sidecars**) and a real SQLite `digikam4.db` on disk. No mocked SQLite and no mocked filesystem.
- **Narrow external-process seam:** Abstract only the optional `exiftool` fallback boundary so fallback routing, timeout/error handling, and `--no-exiftool`/`--exiftool-only` behavior are deterministically testable without requiring `exiftool` on `PATH`, complemented by an opt-in live `exiftool` integration test when `exiftool` is installed.
- **Modules covered through the seams:** Schema initialization & trigger cascades, `uniqueHash` v3 parity (including files < 100 KiB, 100–225 KiB, and > 225 KiB), incremental/resumable `scan` (`--media`, `--full-rescan`, `--prune-missing`, sidecar mtime precedence), `relocate` (WAL checkpoint + `AlbumRoots` rewrite), `backup` + `doctor`, all `query`/`albums`/`tags`/`stats` filters, batch `tag`/`rate`/`label`/`caption`, `.oplog.jsonl` `history` + `undo` round-trips, and pre-flight + compensating rollback behavior of batch `move`/`rename`.
- **Desktop digiKam compatibility gate:** Manual/CI smoke test opening a `digikam-cli`-generated `digikam4.db` in real desktop digiKam to verify zero unexpected rescans and intact albums, tags, ratings, pick/color labels, GPS, and EXIF metadata.
- **Prior art:** Reference behavior and parity vectors are verified against digiKam's upstream source tree (`core/data/database/dbconfig.xml.cmake.in`, `dimg_metadata.cpp`, `collectionscanner_scan.cpp`, `itemscanner.cpp`).

## Out of Scope

- Building, modifying, or merging `thumbnails-digikam.db`, `recognition.db` (faces), or `similarity.db` (Haar matrices) (per ADR 0002).
- `split` and `merge` commands for subset/multi-client **Catalog** branching (designed and tracked in post-v1 backlog).
- Exporting **Catalog** metadata back to `.xmp` **Sidecars** or embedding metadata into original media files (post-v1 backlog).
- MCP server subcommand (post-v1 backlog, per ADR 0003).
- Windows UNC / drive-letter `AlbumRoots` relocation and `profiles.toml` config files (post-v1 backlog).
- Hard permanent file deletion (`delete`).

## Further Notes

- Multi-client usage in v1 assumes a single-writer check-out/check-in workflow (run `relocate` / WAL checkpoint before copying `digikam4.db` between machines).
