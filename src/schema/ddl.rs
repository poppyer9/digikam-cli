use std::fs;
use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;

use crate::error::CliError;
use crate::schema::seed::seed_defaults;
use crate::schema::{SCHEMA_VERSION_REQUIRED, SCHEMA_VERSION_V17, UNIQUE_HASH_VERSION};

/// Exact digiKam SQLite Core Database v17 tables (`dbconfig.xml.cmake.in` `CreateDB`).
pub const CORE_TABLES: &[&str] = &[
    "CREATE TABLE AlbumRoots
        (id INTEGER PRIMARY KEY,
        label TEXT,
        status INTEGER NOT NULL,
        type INTEGER NOT NULL,
        identifier TEXT,
        specificPath TEXT,
        caseSensitivity INTEGER,
        UNIQUE(identifier, specificPath));",
    "CREATE TABLE Albums
        (id INTEGER PRIMARY KEY,
        albumRoot INTEGER NOT NULL,
        relativePath TEXT NOT NULL,
        date DATE,
        caption TEXT,
        collection TEXT,
        icon INTEGER,
        modificationDate DATETIME,
        UNIQUE(albumRoot, relativePath));",
    "CREATE TABLE Images
        (id INTEGER PRIMARY KEY,
        album INTEGER,
        name TEXT NOT NULL,
        status INTEGER NOT NULL,
        category INTEGER NOT NULL,
        modificationDate DATETIME,
        fileSize INTEGER,
        uniqueHash TEXT,
        manualOrder INTEGER,
        UNIQUE (album, name));",
    "CREATE TABLE ImageInformation
        (imageid INTEGER PRIMARY KEY,
        rating INTEGER,
        creationDate DATETIME,
        digitizationDate DATETIME,
        orientation INTEGER,
        width INTEGER,
        height INTEGER,
        format TEXT,
        colorDepth INTEGER,
        colorModel INTEGER,
        timeZone INTEGER);",
    "CREATE TABLE ImageMetadata
        (imageid INTEGER PRIMARY KEY,
        make TEXT,
        model TEXT,
        lens TEXT,
        aperture REAL,
        focalLength REAL,
        focalLength35 REAL,
        exposureTime REAL,
        exposureProgram INTEGER,
        exposureMode INTEGER,
        sensitivity INTEGER,
        flash INTEGER,
        whiteBalance INTEGER,
        whiteBalanceColorTemperature INTEGER,
        meteringMode INTEGER,
        subjectDistance REAL,
        subjectDistanceCategory INTEGER);",
    "CREATE TABLE VideoMetadata
        (imageid INTEGER PRIMARY KEY,
        aspectRatio TEXT,
        audioBitRate TEXT,
        audioChannelType TEXT,
        audioCompressor TEXT,
        duration TEXT,
        frameRate TEXT,
        exposureProgram INTEGER,
        videoCodec TEXT);",
    "CREATE TABLE ImagePositions
        (imageid INTEGER PRIMARY KEY,
        latitude TEXT,
        latitudeNumber REAL,
        longitude TEXT,
        longitudeNumber REAL,
        altitude REAL,
        orientation REAL,
        tilt REAL,
        roll REAL,
        accuracy REAL,
        description TEXT);",
    "CREATE TABLE ImageComments
        (id INTEGER PRIMARY KEY,
        imageid INTEGER,
        type INTEGER,
        language TEXT,
        author TEXT,
        date DATETIME,
        comment TEXT,
        UNIQUE(imageid, type, language, author));",
    "CREATE TABLE ImageCopyright
        (id INTEGER PRIMARY KEY,
        imageid INTEGER,
        property TEXT,
        value TEXT,
        extraValue TEXT,
        UNIQUE(imageid, property, value, extraValue));",
    "CREATE TABLE IF NOT EXISTS Tags
        (id INTEGER PRIMARY KEY,
        pid INTEGER,
        name TEXT NOT NULL,
        icon INTEGER,
        iconkde TEXT,
        UNIQUE (name, pid));",
    "CREATE TABLE IF NOT EXISTS TagsTree
        (id INTEGER NOT NULL,
        pid INTEGER NOT NULL,
        UNIQUE (id, pid));",
    "CREATE TABLE IF NOT EXISTS ImageTags
        (imageid INTEGER NOT NULL,
        tagid INTEGER NOT NULL,
        UNIQUE (imageid, tagid));",
    "CREATE TABLE IF NOT EXISTS ImageProperties
        (imageid  INTEGER NOT NULL,
        property TEXT NOT NULL,
        value    TEXT NOT NULL,
        UNIQUE (imageid, property));",
    "CREATE TABLE IF NOT EXISTS Searches
        (id INTEGER PRIMARY KEY,
        type INTEGER,
        name TEXT NOT NULL,
        query TEXT NOT NULL);",
    "CREATE TABLE DownloadHistory
        (id  INTEGER PRIMARY KEY,
        identifier TEXT,
        filename TEXT,
        filesize INTEGER,
        filedate DATETIME,
        UNIQUE(identifier, filename, filesize, filedate));",
    "CREATE TABLE IF NOT EXISTS Settings
        (keyword TEXT NOT NULL UNIQUE,
        value TEXT);",
    "CREATE TABLE ImageHistory
        (imageid INTEGER PRIMARY KEY,
        uuid TEXT,
        history TEXT);",
    "CREATE TABLE ImageRelations
        (subject INTEGER,
        object INTEGER,
        type INTEGER,
        UNIQUE(subject, object, type));",
    "CREATE TABLE TagProperties
        (tagid INTEGER,
        property TEXT,
        value TEXT);",
    "CREATE TABLE ImageTagProperties
        (imageid INTEGER,
        tagid INTEGER,
        property TEXT,
        value TEXT);",
];

/// Exact digiKam SQLite Core Database v17 indexes (`dbconfig.xml.cmake.in` `CreateIndices`).
pub const CORE_INDEXES: &[&str] = &[
    "CREATE INDEX dir_index  ON Images (album);",
    "CREATE INDEX hash_index ON Images (uniqueHash);",
    "CREATE INDEX image_name_index ON Images (name);",
    "CREATE INDEX image_status_index ON Images (status);",
    "CREATE INDEX tag_index  ON ImageTags (tagid);",
    "CREATE INDEX tag_id_index  ON ImageTags (imageid);",
    "CREATE INDEX creationdate_index ON ImageInformation (creationDate);",
    "CREATE INDEX comments_imageid_index ON ImageComments (imageid);",
    "CREATE INDEX copyright_imageid_index ON ImageCopyright (imageid);",
    "CREATE INDEX uuid_index ON ImageHistory (uuid);",
    "CREATE INDEX subject_relations_index ON ImageRelations (subject);",
    "CREATE INDEX object_relations_index ON ImageRelations (object);",
    "CREATE INDEX tagproperties_index ON TagProperties (tagid);",
    "CREATE INDEX imgtagprop_img_tag_idx ON ImageTagProperties (imageid, tagid);",
    "CREATE INDEX imgtagprop_prop_tag_img_idx ON ImageTagProperties (property, tagid, imageid);",
];

/// Exact digiKam SQLite Core Database v17 triggers (`dbconfig.xml.cmake.in` `CreateTriggers`).
pub const CORE_TRIGGERS: &[&str] = &[
    "CREATE TRIGGER delete_albumroot DELETE ON AlbumRoots
        BEGIN
            DELETE FROM Albums
            WHERE Albums.albumRoot = OLD.id;
        END;",
    "CREATE TRIGGER delete_album DELETE ON Albums
        BEGIN
            DELETE FROM Images
            WHERE Images.album = OLD.id;
        END;",
    "CREATE TRIGGER delete_image DELETE ON Images
        BEGIN
            DELETE FROM ImageTags          WHERE imageid=OLD.id;
            DELETE From ImageInformation   WHERE imageid=OLD.id;
            DELETE From ImageMetadata      WHERE imageid=OLD.id;
            DELETE From VideoMetadata      WHERE imageid=OLD.id;
            DELETE From ImagePositions     WHERE imageid=OLD.id;
            DELETE From ImageComments      WHERE imageid=OLD.id;
            DELETE From ImageCopyright     WHERE imageid=OLD.id;
            DELETE From ImageProperties    WHERE imageid=OLD.id;
            DELETE From ImageHistory       WHERE imageid=OLD.id;
            DELETE From ImageRelations     WHERE subject=OLD.id OR object=OLD.id;
            DELETE From ImageTagProperties WHERE imageid=OLD.id;
            UPDATE Albums SET icon=null    WHERE icon=OLD.id;
            UPDATE Tags SET icon=null      WHERE icon=OLD.id;
        END;",
    "CREATE TRIGGER delete_tag DELETE ON Tags
        BEGIN
            DELETE FROM ImageTags WHERE tagid=OLD.id;
            DELETE FROM TagProperties WHERE tagid=OLD.id;
            DELETE FROM ImageTagProperties WHERE tagid=OLD.id;
        END;",
    "CREATE TRIGGER insert_tagstree AFTER INSERT ON Tags
        BEGIN
        INSERT INTO TagsTree
            SELECT NEW.id, NEW.pid
            UNION
            SELECT NEW.id, pid FROM TagsTree WHERE id=NEW.pid;
        END;",
    "CREATE TRIGGER delete_tagstree DELETE ON Tags
        BEGIN
            DELETE FROM Tags
            WHERE id  IN (SELECT id FROM TagsTree WHERE pid=OLD.id);
            DELETE FROM TagsTree
            WHERE id IN (SELECT id FROM TagsTree WHERE pid=OLD.id);
            DELETE FROM TagsTree
            WHERE id=OLD.id;
        END;",
    "CREATE TRIGGER move_tagstree UPDATE OF pid ON Tags
        BEGIN
            DELETE FROM TagsTree
                WHERE
                ((id = OLD.id)
                OR
                id IN (SELECT id FROM TagsTree WHERE pid=OLD.id))
                AND
                pid IN (SELECT pid FROM TagsTree WHERE id=OLD.id);
            INSERT INTO TagsTree
                SELECT NEW.id, NEW.pid
                UNION
                SELECT NEW.id, pid FROM TagsTree WHERE id=NEW.pid
                UNION
                SELECT id, NEW.pid FROM TagsTree WHERE pid=NEW.id
                UNION
                SELECT A.id, B.pid FROM TagsTree A, TagsTree B
                WHERE
                A.pid = NEW.id AND B.id = NEW.pid;
        END;",
];

#[derive(Debug, Clone, Serialize)]
pub struct InitReport {
    pub db_path: String,
    pub schema_version: i64,
    pub schema_required_version: i64,
    pub unique_hash_version: i64,
    pub journal_mode: String,
    pub tables_created: usize,
    pub indexes_created: usize,
    pub triggers_created: usize,
    pub internal_tags_seeded: usize,
    pub overwritten: bool,
}

fn remove_sqlite_files(db_path: &Path) -> Result<(), CliError> {
    let base = db_path.to_string_lossy();
    for suffix in ["", "-wal", "-shm"] {
        let candidate = Path::new(&format!("{base}{suffix}")).to_path_buf();
        if candidate.exists() {
            fs::remove_file(&candidate)?;
        }
    }
    Ok(())
}

pub fn init_catalog(db_path: &Path, force: bool) -> Result<InitReport, CliError> {
    let existed = db_path.exists();
    if existed && !force {
        return Err(CliError::AlreadyExists(format!(
            "Catalog '{}' already exists (pass --force to overwrite)",
            db_path.display()
        )));
    }

    if let Some(parent) = db_path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }

    if existed {
        remove_sqlite_files(db_path)?;
    }

    let mut conn = Connection::open(db_path)?;
    let journal_mode: String = conn.query_row("PRAGMA journal_mode = WAL;", [], |r| r.get(0))?;
    conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;

    let tx = conn.transaction()?;
    for stmt in CORE_TABLES {
        tx.execute_batch(stmt)?;
    }
    for stmt in CORE_INDEXES {
        tx.execute_batch(stmt)?;
    }
    for stmt in CORE_TRIGGERS {
        tx.execute_batch(stmt)?;
    }
    let internal_tags_seeded = seed_defaults(&tx)?;
    tx.commit()?;

    Ok(InitReport {
        db_path: db_path.display().to_string(),
        schema_version: SCHEMA_VERSION_V17,
        schema_required_version: SCHEMA_VERSION_REQUIRED,
        unique_hash_version: UNIQUE_HASH_VERSION,
        journal_mode: journal_mode.to_lowercase(),
        tables_created: CORE_TABLES.len(),
        indexes_created: CORE_INDEXES.len(),
        triggers_created: CORE_TRIGGERS.len(),
        internal_tags_seeded,
        overwritten: existed,
    })
}
