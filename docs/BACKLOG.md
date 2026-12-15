# digikam-cli — Post-v1 Backlog

Agreed designs deferred out of v1 to keep the initial release focused and shippable.

## 1. `split` — Derive a Subset Catalog by Folder

Create a smaller `digikam4.db` for a client that tracks only a subset of folders:
- Checkpoint WAL and copy `digikam4.db`.
- Support both whole **Collection Roots** and arbitrary **Album** subpaths (`--include` / `--exclude`).
- Delete excluded `AlbumRoots` / `Albums` — SQLite's built-in `delete_albumroot` → `delete_album` → `delete_image` triggers cascade across all 11 child tables and null stale `Albums.icon` / `Tags.icon` automatically.
- Optional `--prune-unused-tags`, `VACUUM`, and `relocate` in one pass.
- Emit a clear re-scan warning whenever excluding an **Album** inside a shared **Collection Root** (since desktop digiKam will re-discover it unless the client only mounts included subfolders or adds it to `Ignored Directories`).

## 2. `merge` — Combine Client Catalogs Back

Merge a source `digikam4.db` into a target `digikam4.db` using natural-key ID remapping:
1. `AlbumRoots` by canonical root key → `src_root_id → dst_root_id`
2. `Albums` by `(dst_root_id, relativePath)` → `src_album_id → dst_album_id`
3. `Tags` parent-before-child by full tag path (triggers maintain `TagsTree`) → `src_tag_id → dst_tag_id`
4. `Images` by `(dst_album_id, name)` (optional fallback `(uniqueHash, fileSize)`) → `src_image_id → dst_image_id`
5. All 11 child tables + `ImageRelations` (remapping both `subject` and `object`) + `Albums.icon` / `Tags.icon`.

**Conflict policy:** Disjoint folders merge with zero conflicts. For overlapping **Items**, default to **union `Tags` + fail loudly on scalar conflicts** (`rating`, `caption`, `pick/color label`) with a structured JSON conflict report, overridable via `--on-conflict source|target`.

## 3. `sidecar export` — Opt-in `.xmp` Write-Back

Explicit `digikam-cli sidecar export` command to flush Catalog tags, ratings, labels, and captions to `.xmp` **Sidecars** (never modifying original media files), updating `Images.modificationDate` to match the written sidecar mtime.

## 4. `mcp` — Optional `stdio` MCP Server

Thin `digikam-cli mcp` subcommand (or companion crate) wrapping the core library for non-shell AI clients (e.g., Claude Desktop), usable locally or over `ssh truenas digikam-cli mcp` without port-forwarding.

## 5. Device Profiles Config (`profiles.toml`)

Optional named mappings for `relocate` if managing many roots/clients makes pure CLI flags repetitive.
