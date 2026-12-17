# digikam-cli

Headless Rust CLI for [digiKam](https://www.digikam.org/)'s Core Database (`digikam4.db`, schema v17) — built for fast, low-RAM NAS indexing, clean cross-device relocation, and reversible agent-friendly library management.

## Why

- **Headless NAS indexing:** Runs directly on a 4 GB TrueNAS / Linux appliance as a single static `x86_64-unknown-linux-musl` binary with bundled SQLite (`rusqlite`) and zero mandatory host dependencies.
- **Desktop digiKam parity:** Initializes exact schema v17 DDL, indexes, SQLite triggers, and `_Digikam_Internal_Tags_`, and computes digiKam's `uniqueHash` v3 **Content Fingerprint** (`100 KiB` + up to 5 × `25 KiB` sampled MD5) so desktop digiKam opens the **Catalog** without redundant rescans.
- **Reversible by design:** Every mutating command supports `--dry-run` and `--backup`, executes **Catalog** writes inside explicit `BEGIN IMMEDIATE` transactions, pre-flight validates disk moves/renames with compensating rollback, and records committed mutations in an external append-only **Operation Journal** (`<db>.oplog.jsonl`) for `history` and `undo`.
- **No permanent delete:** `digikam-cli` has no hard-delete command (move unwanted **Items** to a `/Trash` **Album** instead).

## Build & Install

Requires a Rust toolchain (Edition 2021; MSRV 1.88+ for bundled SQLite). Optional: `exiftool` on `PATH` for proprietary RAW / obscure container fallback during `scan`.

```bash
# Build native release binary
cargo build --release

# Install into ~/.cargo/bin
cargo install --path .

# Build static zero-dependency Linux binary (e.g. for TrueNAS)
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl
```

## Quick Start

### 1. Index on a NAS & Relocate for Desktop

```bash
# Create an empty schema v17 Catalog and scan a Collection Root
digikam-cli init /mnt/pool/digikam/digikam4.db
digikam-cli --db /mnt/pool/digikam/digikam4.db scan /mnt/pool/photos

# Verify SQLite integrity, schema version, WAL state, and paths
digikam-cli --db /mnt/pool/digikam/digikam4.db doctor

# Checkpoint WAL and rewrite the Collection Root for a desktop mount before copying
digikam-cli --db /mnt/pool/digikam/digikam4.db relocate \
  --from /mnt/pool/photos \
  --to /Volumes/photos \
  --type network
```

### 2. Query, Batch-Organize & Undo

```bash
export DIGIKAM_DB=/path/to/digikam4.db

# Inspect albums, tags, duplicates, and summary stats
digikam-cli stats
digikam-cli albums
digikam-cli duplicates --json

# Pipe query results into batch tagging or move with --dry-run first
digikam-cli query --album /2026/inbox --untagged --ids-only \
  | digikam-cli tag add Inbox/NeedsReview --ids-from-stdin --dry-run

# Move Items (and paired .xmp Sidecars) to another Album, then inspect or undo
digikam-cli move --to /2026/tokyo --create-album 101 102
digikam-cli history --limit 5
digikam-cli undo --last --dry-run
```

## Command Overview

Global options: `--db <PATH>` (`DIGIKAM_DB`), `--oplog <PATH>`, `--json`, `--ndjson`, `-q`/`--quiet`, `--force`.
Environment variables: `DIGIKAM_DB` (default `digikam4.db` path), `DIGIKAM_OUTPUT` (`table`, `json`, or `ndjson`).

| Group | Commands | Notes |
| :--- | :--- | :--- |
| **Lifecycle** | `init`, `scan`, `relocate`, `backup`, `doctor` | Strict schema v17 guard on writes unless `--force`; `relocate` supports `--type network \| local-uuid \| local-path` |
| **Inspect** | `albums`, `tags`, `stats`, `duplicates`, `query` | `query` supports `--album`, `--tag`, `--rating`, `--unrated`, `--pick`, `--color`, `--after`/`--before`, `--camera`, `--has-gps`, `--duplicates`, `--untagged`, `--count`, `--ids-only`, `--fields` |
| **Catalog Mutate** | `tag {create,rename,move,add,remove}`, `rate`, `label`, `caption` | Batch targeting via positional IDs or `--ids-from-stdin`; supports `--dry-run` and `--backup` |
| **Disk + Catalog** | `move`, `rename` | Supports `--to` / `<ID> <NEW_NAME>` or JSON `--manifest <FILE\|->`; moves paired `.xmp` **Sidecars** alongside |
| **Journal** | `history`, `undo` | Inspect committed transactions and reverse individual or `--last` mutations across **Catalog** and disk |

### Exit Codes

| Code | Meaning |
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
