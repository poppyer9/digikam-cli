pub mod ddl;
pub mod guard;
pub mod seed;

pub const SCHEMA_VERSION_V17: i64 = 17;
pub const SCHEMA_VERSION_REQUIRED: i64 = 16;
pub const UNIQUE_HASH_VERSION: i64 = 3;

pub use ddl::init_catalog;
pub use guard::{open_for_read, open_for_write, read_schema_info, SchemaInfo};
