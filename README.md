# digikam-cli

Agent-native, safety-first Rust CLI for [digiKam](https://www.digikam.org/)'s Core Database (`digikam4.db`, schema v17) — designed for reversible AI-agent library curation, full desktop digiKam compatibility, and low-RAM headless NAS indexing.

## 1. Agent-Native & Safety-First

`digikam-cli` is built so coding agents and automation scripts can inspect and organize tens of thousands of **Items** in a few deterministic calls without risking silent **Catalog** corruption or data loss:

- **Structured output & token-efficient queries:** Every command supports `--json`, `--ndjson` (streaming), and `DIGIKAM_OUTPUT=json|ndjson`. `query` adds `--count`, `--ids-only`, and `--fields id,full_path,rating,tags` so agents pull only what they need.
- **Batch pipelines without shell loops:** All item mutations (`tag add/remove`, `rate`, `label`, `caption`, `move`, `rename`) accept multiple positional IDs or `--ids-from-stdin` (newline IDs, JSON arrays, or piped `query --ndjson` objects). `move` and `rename` also accept a JSON `--manifest <FILE|->`. `album move` and `album rename` relocate entire **Album** subtrees in one `O(1)` directory rename with full undo support.
- **Dry-run & pre-flight validation:** Every mutating command supports `--dry-run`. `move`, `rename`, and `album {move,rename}` acquire the SQLite write lock before touching disk, validate every source, destination, collision, effective Unix writability (`W_OK|X_OK`), same-device (`st_dev`), and paired `.xmp` **Sidecar**, and perform compensating disk rollback on OS errors or `SIGINT`/`SIGTERM`.
- **Atomic transactions & external `undo`:** All **Catalog** writes run inside SQLite `BEGIN IMMEDIATE` transactions. Committed mutations append exact `before`/`after` records to an external **Operation Journal** (`<db>.oplog.jsonl`, leaving `digikam4.db` schema untouched) for `history` and surgical `undo <TX_ID>|--last` across both **Catalog** and disk.
- **Strict safety guards:** Refuses writes on non-v17 schemas unless `--force` is passed, supports WAL-safe `backup <DEST>` and per-command `--backup`, and exposes **no hard-delete command** (move unwanted **Items** to a `/Trash` **Album** instead).

```bash
export DIGIKAM_DB=/path/to/digikam4.db

# 1. Inspect counts or stream minimal fields as NDJSON
digikam-cli query --album /2026/inbox --untagged --count --json
digikam-cli query --album /2026/inbox --untagged --fields id,name,rating --ndjson

# 2. Preview a piped batch mutation with --dry-run, then commit with --backup
digikam-cli query --album /2026/inbox --untagged --ids-only \
  | digikam-cli tag add Inbox/NeedsReview --ids-from-stdin --dry-run

digikam-cli move --to /2026/tokyo --create-album --backup 101 102

# 3. Audit and reverse any committed change (Catalog + disk)
digikam-cli history --limit 5
digikam-cli undo --last --dry-run
```

## 2. digiKam Compatibility

- **Exact schema v17 fidelity:** `init` creates digiKam's exact SQLite tables, indexes, cascade/closure triggers (`insert_tagstree`, `move_tagstree`, `delete_tagstree`, `delete_image`, `delete_album`, `delete_tag`, `delete_albumroot`), `Settings`, and `_Digikam_Internal_Tags_` (pick/color labels).
- **`uniqueHash` v3 & rescan avoidance:** `scan` computes digiKam's exact **Content Fingerprint** (first `100 KiB` + up to 5 × `25 KiB` sampled MD5 paired with `fileSize`), reads `.xmp` **Sidecars**, stores `max(file_mtime, sidecar_mtime)` in UTC ISO-8601 so desktop digiKam opens the **Catalog** without redundant rescans, commits in 250-item chunks so `SIGINT`/`SIGTERM` resumes cleanly, and reports throttled progress on stderr (`--progress auto|always|never`).
- **Cross-device `relocate`:** Checkpoints and truncates the SQLite WAL (`PRAGMA wal_checkpoint(TRUNCATE)`) and rewrites `AlbumRoots` (`network`, `local-uuid`, `local-path`, plus `caseSensitivity`) cleanly between machines.
- **Health checks (`doctor`):** Verifies `PRAGMA integrity_check`, schema version, WAL state, orphaned rows, broken **Collection Root** paths, and duplicate **Content Fingerprints**.

## 3. Headless NAS Deployment

- **Single static binary, ~15–30 MB RAM:** Compiles to a zero-dependency `x86_64-unknown-linux-musl` binary with bundled SQLite (`rusqlite`) — suitable for 4 GB RAM TrueNAS / ZFS appliances without Qt, KDE, Docker, or Perl dependencies.
- **Native Rust parsers + optional `exiftool`:** Parses JPEG, TIFF, PNG, HEIF/AVIF, MP4/MOV, and `.xmp` natively across worker threads (`--jobs`), with optional persistent `exiftool -stay_open` fallback for proprietary RAW or obscure formats (`--no-exiftool` / `--exiftool-only`).

### Install (Prebuilt Linux Binaries)

Download the latest static Linux binary (`x86_64-unknown-linux-musl` or `aarch64-unknown-linux-musl`) from [GitHub Releases](https://github.com/poppyer9/digikam-cli/releases) — zero runtime dependencies (ideal for TrueNAS / headless Linux):

```bash
VERSION=v0.1.0
TARGET=x86_64-unknown-linux-musl # or aarch64-unknown-linux-musl
ARCHIVE="digikam-cli-${VERSION}-${TARGET}.tar.gz"
BASE_URL="https://github.com/poppyer9/digikam-cli/releases/download/${VERSION}"

curl -fsSLO "${BASE_URL}/${ARCHIVE}"
curl -fsSLO "${BASE_URL}/SHA256SUMS.txt"
grep " ${ARCHIVE}$" SHA256SUMS.txt | sha256sum -c -

tar -xzf "${ARCHIVE}"
install -m 0755 "digikam-cli-${VERSION}-${TARGET}/digikam-cli" /usr/local/bin/digikam-cli
digikam-cli --version
```

### Build from Source

Requires Rust (Edition 2021; MSRV 1.88+ for bundled SQLite). Use this for macOS or custom targets:

```bash
# Native release build or local install
cargo build --release
cargo install --path .

# Static zero-dependency Linux binary (e.g. for TrueNAS)
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl
```

### NAS Scan → Desktop Relocate Example

```bash
digikam-cli init /mnt/pool/digikam/digikam4.db
digikam-cli --db /mnt/pool/digikam/digikam4.db scan /mnt/pool/photos
digikam-cli --db /mnt/pool/digikam/digikam4.db doctor

# Prepare the Catalog for a desktop SMB/NFS mount before copying
digikam-cli --db /mnt/pool/digikam/digikam4.db relocate \
  --from /mnt/pool/photos \
  --to /Volumes/photos \
  --type network
```

## Command & Exit Code Reference

Global options: `--db <PATH>` (`DIGIKAM_DB`), `--oplog <PATH>`, `--json`, `--ndjson`, `-q`/`--quiet`, `--force`.
Environment variables: `DIGIKAM_DB` (default `digikam4.db` path), `DIGIKAM_OUTPUT` (`table`, `json`, or `ndjson`).

| Group | Commands | Notes |
| :--- | :--- | :--- |
| **Inspect** | `albums`, `tags`, `stats`, `duplicates`, `query` | `query` supports `--album`, `--tag`, `--rating`, `--unrated`, `--pick`, `--color`, `--after`/`--before`, `--camera`, `--has-gps`, `--duplicates`, `--untagged`, `--count`, `--ids-only`, `--fields` |
| **Catalog Mutate** | `tag {create,rename,move,add,remove}`, `rate`, `label`, `caption` | Batch targeting via positional IDs or `--ids-from-stdin`; supports `--dry-run` and `--backup` |
| **Disk + Catalog** | `move`, `rename`, `album {move,rename}` | Supports `--to` / `<ID> <NEW_NAME>` or JSON `--manifest <FILE\|->` (moves paired `.xmp` **Sidecars** alongside); `album move`/`rename` handle entire subtrees via `O(1)` directory rename with `--root <ROOT_ID>` disambiguation |
| **Journal** | `history`, `undo` | Inspect committed transactions and reverse individual or `--last` mutations across **Catalog** and disk |
| **Lifecycle** | `init`, `scan`, `relocate`, `backup`, `doctor` | Strict schema v17 guard on writes unless `--force`; `scan` supports chunked resumable commits and `--progress auto\|always\|never`; `relocate` supports `--type network \| local-uuid \| local-path` |

| Exit Code | Meaning |
| :--- | :--- |
| `0` | Success |
| `1` | General, integrity, I/O, or SQLite error |
| `2` | CLI usage or validation error |
| `3` | Schema version mismatch (override with `--force`) |
| `4` | Target already exists or not found |

## Documentation & Development

- [GLOSSARY.md](./GLOSSARY.md) — canonical domain language
- [docs/SPEC.md](./docs/SPEC.md) — v1 product & testing specification
- [docs/DESIGN.md](./docs/DESIGN.md) — v1 architecture, CLI contract, and schema mapping
- [docs/TESTING.md](./docs/TESTING.md) — test tiers, placement rules, and hardening commands (`cargo-nextest`, `proptest`, `cargo-fuzz`, `cargo-mutants`, `cargo-audit`)
- [docs/BACKLOG.md](./docs/BACKLOG.md) — post-v1 roadmap (`split`, `merge`, `sidecar export`, `mcp`)
- [docs/adr/](./docs/adr/) — architectural decision records
- [CONTRIBUTING.md](./CONTRIBUTING.md) — contributor setup and PR expectations

## License

[MIT](LICENSE)
