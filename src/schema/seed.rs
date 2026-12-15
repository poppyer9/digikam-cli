use rusqlite::{params, Transaction};

use crate::error::CliError;
use crate::schema::{SCHEMA_VERSION_REQUIRED, SCHEMA_VERSION_V17, UNIQUE_HASH_VERSION};

pub const INTERNAL_TAGS_ROOT: &str = "_Digikam_Internal_Tags_";
pub const INTERNAL_TAG_PROPERTY: &str = "internalTag";

pub const COLOR_LABEL_TAGS: &[&str] = &[
    "Color Label None",
    "Color Label Red",
    "Color Label Orange",
    "Color Label Yellow",
    "Color Label Green",
    "Color Label Blue",
    "Color Label Magenta",
    "Color Label Gray",
    "Color Label Black",
    "Color Label White",
];

pub const PICK_LABEL_TAGS: &[&str] = &[
    "Pick Label None",
    "Pick Label Rejected",
    "Pick Label Pending",
    "Pick Label Accepted",
];

pub fn seed_defaults(tx: &Transaction<'_>) -> Result<usize, CliError> {
    let settings = [
        ("DBVersion", SCHEMA_VERSION_V17.to_string()),
        ("DBVersionRequired", SCHEMA_VERSION_REQUIRED.to_string()),
        ("uniqueHashVersion", UNIQUE_HASH_VERSION.to_string()),
        ("preAlpha010Update1", "true".to_string()),
        ("preAlpha010Update2", "true".to_string()),
        ("preAlpha010Update3", "true".to_string()),
        ("beta010Update1", "true".to_string()),
        ("beta010Update2", "true".to_string()),
    ];

    {
        let mut stmt =
            tx.prepare("INSERT INTO Settings (keyword, value) VALUES (?1, ?2)")?;
        for (keyword, value) in &settings {
            stmt.execute(params![keyword, value])?;
        }
    }

    tx.execute(
        "INSERT INTO Tags (pid, name) VALUES (0, ?1)",
        [INTERNAL_TAGS_ROOT],
    )?;
    let root_id = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO TagProperties (tagid, property, value) VALUES (?1, ?2, '')",
        params![root_id, INTERNAL_TAG_PROPERTY],
    )?;

    let mut seeded = 0usize;
    {
        let mut insert_tag = tx.prepare("INSERT INTO Tags (pid, name) VALUES (?1, ?2)")?;
        let mut insert_prop = tx.prepare(
            "INSERT INTO TagProperties (tagid, property, value) VALUES (?1, ?2, '')",
        )?;

        for name in COLOR_LABEL_TAGS.iter().chain(PICK_LABEL_TAGS.iter()) {
            insert_tag.execute(params![root_id, name])?;
            let tag_id = tx.last_insert_rowid();
            insert_prop.execute(params![tag_id, INTERNAL_TAG_PROPERTY])?;
            seeded += 1;
        }
    }

    Ok(seeded)
}
