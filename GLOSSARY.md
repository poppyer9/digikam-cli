# digikam-cli

Headless catalog management for digiKam libraries across a NAS and multiple client devices.

## Language

**Catalog**:
The complete set of metadata, folder structure, tags, ratings, labels, and relations describing a photo and video library, stored independently of the media files themselves.
_Avoid_: Library DB, index, main DB

**Collection Root**:
A top-level media directory registered in a **Catalog**, bound to a storage location on a specific device or network share.
_Avoid_: Mount, root folder, repository

**Album**:
A directory beneath a **Collection Root**, identified by its relative path from that root.
_Avoid_: Folder, bucket, directory

**Item**:
A single photo or video file belonging to an **Album**, identified logically by its path within its **Collection Root** and fingerprinted by its **Content Fingerprint**.
_Avoid_: Asset, photo, file, record

**Content Fingerprint**:
The deterministic partial-file hash and byte size pair used to recognize an **Item** across moves, renames, and device transfers without reading the entire file.
_Avoid_: Checksum, full hash, uniqueHash

**Tag**:
A user-defined hierarchical label attached to zero or more **Items** (for example, `People/Alice` or `Places/Tokyo`).
_Avoid_: Keyword, category, label

**Internal Tag**:
A system-reserved **Tag** used by digiKam to represent pick labels, color labels, and internal workflow states rather than user taxonomy.
_Avoid_: System tag, color column, pick flag

**Sidecar**:
An adjacent XMP metadata file paired with an **Item** on disk that carries portable tags, ratings, captions, and region data outside the **Catalog**.
_Avoid_: Metadata file, `.xmp` dump

**Relocation**:
Adapting a **Catalog** for use on another machine by flushing pending writes and remapping its **Collection Roots** to the target machine's storage paths or network mounts.
_Avoid_: Migration, export, transfer

**Operation Journal**:
An append-only external record of committed mutations to a **Catalog** and its **Items**, capturing before and after states so any change can be inspected and reversed without altering digiKam's own database structure.
_Avoid_: Audit table, WAL log, undo stack

**Split**:
Deriving a subset **Catalog** from a parent **Catalog** by keeping or excluding selected **Collection Roots** or **Albums** while preserving relational integrity.
_Avoid_: Slice, filter, fork

**Merge**:
Combining changes from a source **Catalog** into a target **Catalog** by matching **Collection Roots**, **Albums**, **Tags**, and **Items** on their logical identities rather than internal numeric IDs.
_Avoid_: Sync, join, combine
