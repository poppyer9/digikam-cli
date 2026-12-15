# Catalog-only metadata writes in v1

In v1, `digikam-cli` writes metadata mutations (tags, ratings, pick/color labels, captions, relations) strictly to `digikam4.db` and does not write `.xmp` sidecars or modify original media files. Existing `.xmp` sidecars are still read during `scan` (storing `max(file_mtime, sidecar_mtime)` in `Images.modificationDate` so desktop digiKam does not trigger spurious rescans), while `.xmp` export is deferred to v2.

## Consequences

- Agent mutations remain atomic and reversible inside `digikam4.db` without touching original media files on ZFS.
- Desktop digiKam trusts `digikam4.db` on normal startup whenever `(modificationDate, fileSize)` matches disk; users can still manually trigger *Reread Metadata From File(s)* or *Write Metadata To File(s)* in desktop digiKam at any time.
