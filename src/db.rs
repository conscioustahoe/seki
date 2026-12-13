// The seki database: one redb file that holds every project, plan version and run, so seki serves
// many repos and keeps their history outside any checkout. Keys are text, with composite keys
// joined by a separator that no name may contain. Values are JSON, so a dump reads and a new field
// gets its serde default.

use std::path::{Path, PathBuf};

use redb::{Database, DatabaseError, ReadTransaction, ReadableDatabase, ReadableTable, TableDefinition, WriteTransaction};
use serde::de::DeserializeOwned;
use serde::Serialize;

pub type Table = TableDefinition<'static, &'static str, &'static [u8]>;

/// `schema_version` and when the file was made.
pub const META: Table = TableDefinition::new("meta");
/// Project name → its settings and environments.
pub const PROJECTS: Table = TableDefinition::new("projects");
/// (project, path) → the plan's head version.
pub const PLANS: Table = TableDefinition::new("plans");
/// Version id → one immutable copy of a plan's source.
pub const VERSIONS: Table = TableDefinition::new("versions");
/// Run id → the run.
pub const RUNS: Table = TableDefinition::new("runs");
/// (project, path, env, started, run id) → nothing: runs of a plan in time order.
pub const RUNS_BY_PLAN: Table = TableDefinition::new("runs_by_plan");

const TABLES: [Table; 6] = [META, PROJECTS, PLANS, VERSIONS, RUNS, RUNS_BY_PLAN];

/// The schema this build reads and writes. A file with another one is refused until a migration
/// for it exists.
const SCHEMA_VERSION: u32 = 1;

/// Joins the parts of a composite key.
const SEP: char = '\u{1f}';

pub struct Db {
    db: Database,
    pub path: PathBuf,
}

impl Db {
    /// `$SEKI_DB`, else `$XDG_DATA_HOME/seki/seki.redb`, else `~/.local/share/seki/seki.redb`.
    pub fn default_path() -> PathBuf {
        if let Some(path) = std::env::var_os("SEKI_DB") {
            // Absolute, so a server and a CLI started in other folders agree on which file it is.
            return std::path::absolute(&path).unwrap_or_else(|_| PathBuf::from(path));
        }
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"));
        data.join("seki").join("seki.redb")
    }

    /// Open the database at path, making it and its tables if they are not there yet.
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_unless_held(path)?.ok_or(format!("{}: another seki has it open", path.display()))
    }

    /// Like open, but None when another seki process holds the database: only one process opens
    /// it at a time.
    pub fn open_unless_held(path: &Path) -> Result<Option<Self>, String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let db = match Database::create(path) {
            Ok(db) => db,
            Err(DatabaseError::DatabaseAlreadyOpen) => return Ok(None),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let db = Db { db, path: path.to_path_buf() };
        db.write(|tx| {
            for table in TABLES {
                tx.open_table(table).map_err(err)?;
            }
            match get::<u32>(tx, META, "schema_version")? {
                None => put(tx, META, "schema_version", &SCHEMA_VERSION),
                Some(SCHEMA_VERSION) => Ok(()),
                Some(v) => Err(format!("{} has schema {v}; this seki reads {SCHEMA_VERSION}", path.display())),
            }
        })?;
        Ok(Some(db))
    }

    /// Run f in one read transaction: it sees one moment of the database.
    pub fn read<R>(&self, f: impl FnOnce(&ReadTransaction) -> Result<R, String>) -> Result<R, String> {
        let tx = self.db.begin_read().map_err(err)?;
        f(&tx)
    }

    /// Run f in one write transaction. Everything it wrote is committed when it returns Ok, and
    /// nothing is when it returns Err.
    pub fn write<R>(&self, f: impl FnOnce(&WriteTransaction) -> Result<R, String>) -> Result<R, String> {
        let tx = self.db.begin_write().map_err(err)?;
        match f(&tx) {
            Ok(r) => {
                tx.commit().map_err(err)?;
                Ok(r)
            }
            Err(e) => {
                tx.abort().map_err(err)?;
                Err(e)
            }
        }
    }
}

/// A transaction that can be read from: both kinds.
pub trait Tx {
    fn get_raw(&self, table: Table, key: &str) -> Result<Option<Vec<u8>>, String>;
    /// Every entry whose key starts with prefix, in key order.
    fn scan_raw(&self, table: Table, prefix: &str) -> Result<Vec<(String, Vec<u8>)>, String>;
}

impl Tx for ReadTransaction {
    fn get_raw(&self, table: Table, key: &str) -> Result<Option<Vec<u8>>, String> {
        get_in(&self.open_table(table).map_err(err)?, key)
    }

    fn scan_raw(&self, table: Table, prefix: &str) -> Result<Vec<(String, Vec<u8>)>, String> {
        scan_in(&self.open_table(table).map_err(err)?, prefix)
    }
}

impl Tx for WriteTransaction {
    fn get_raw(&self, table: Table, key: &str) -> Result<Option<Vec<u8>>, String> {
        get_in(&self.open_table(table).map_err(err)?, key)
    }

    fn scan_raw(&self, table: Table, prefix: &str) -> Result<Vec<(String, Vec<u8>)>, String> {
        scan_in(&self.open_table(table).map_err(err)?, prefix)
    }
}

fn get_in(table: &impl ReadableTable<&'static str, &'static [u8]>, key: &str) -> Result<Option<Vec<u8>>, String> {
    Ok(table.get(key).map_err(err)?.map(|v| v.value().to_vec()))
}

fn scan_in(table: &impl ReadableTable<&'static str, &'static [u8]>, prefix: &str) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut found = Vec::new();
    for entry in table.range(prefix..).map_err(err)? {
        let (k, v) = entry.map_err(err)?;
        if !k.value().starts_with(prefix) {
            break;
        }
        found.push((k.value().to_string(), v.value().to_vec()));
    }
    Ok(found)
}

pub fn get<T: DeserializeOwned>(tx: &(impl Tx + ?Sized), table: Table, key: &str) -> Result<Option<T>, String> {
    tx.get_raw(table, key)?.map(|bytes| decode(&bytes, key)).transpose()
}

/// Every value whose key starts with prefix, in key order.
pub fn scan<T: DeserializeOwned>(tx: &(impl Tx + ?Sized), table: Table, prefix: &str) -> Result<Vec<(String, T)>, String> {
    tx.scan_raw(table, prefix)?.into_iter().map(|(k, bytes)| Ok((k.clone(), decode(&bytes, &k)?))).collect()
}

pub fn put<T: Serialize + ?Sized>(tx: &WriteTransaction, table: Table, key: &str, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(err)?;
    tx.open_table(table).map_err(err)?.insert(key, bytes.as_slice()).map_err(err)?;
    Ok(())
}

fn decode<T: DeserializeOwned>(bytes: &[u8], key: &str) -> Result<T, String> {
    serde_json::from_slice(bytes).map_err(|e| format!("{}: {e}", key.replace(SEP, "/")))
}

/// A composite key. Parts may not contain the separator, which no name typed by a person does.
pub fn key(parts: &[&str]) -> String {
    debug_assert!(parts.iter().all(|p| !p.contains(SEP)), "key part holds the separator: {parts:?}");
    parts.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(&SEP.to_string())
}

/// The prefix of every composite key that starts with these parts.
pub fn prefix(parts: &[&str]) -> String {
    format!("{}{SEP}", key(parts))
}

/// The last part of a composite key.
pub fn last_part(key: &str) -> &str {
    key.rsplit(SEP).next().unwrap_or(key)
}

/// Whether a name can be part of a key: not empty and no control characters.
pub fn check_name(what: &str, name: &str) -> Result<(), String> {
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(format!("`{name}` is not a valid {what}"));
    }
    Ok(())
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A database in a fresh temp file.
    pub fn db() -> Db {
        Db::open(&std::env::temp_dir().join(format!("seki-test-{}.redb", uuid::Uuid::new_v4()))).unwrap()
    }

    #[test]
    fn keeps_values_and_scans_by_prefix() {
        let db = db();
        db.write(|tx| {
            put(tx, PLANS, &key(&["a", "x"]), &1)?;
            put(tx, PLANS, &key(&["a", "y"]), &2)?;
            put(tx, PLANS, &key(&["ab", "z"]), &3)
        })
        .unwrap();
        let found: Vec<(String, i32)> = db.read(|tx| scan(tx, PLANS, &prefix(&["a"]))).unwrap();
        assert_eq!(found.iter().map(|(k, v)| (last_part(k), *v)).collect::<Vec<_>>(), [("x", 1), ("y", 2)]);
        assert_eq!(db.read(|tx| get::<i32>(tx, PLANS, &key(&["ab", "z"]))).unwrap(), Some(3));
        assert_eq!(db.read(|tx| get::<i32>(tx, PLANS, "nope")).unwrap(), None);
    }

    #[test]
    fn a_failed_write_leaves_nothing() {
        let db = db();
        let failed: Result<(), String> = db.write(|tx| {
            put(tx, PLANS, "k", &1)?;
            Err("no".into())
        });
        assert!(failed.is_err());
        assert_eq!(db.read(|tx| get::<i32>(tx, PLANS, "k")).unwrap(), None);
    }

    #[test]
    fn one_process_at_a_time() {
        let db = db();
        assert!(Db::open_unless_held(&db.path).unwrap().is_none(), "held by the first");
        let path = db.path.clone();
        drop(db);
        assert!(Db::open_unless_held(&path).unwrap().is_some());
    }

    #[test]
    fn refuses_another_schema() {
        let db = db();
        db.write(|tx| put(tx, META, "schema_version", &99)).unwrap();
        let path = db.path.clone();
        drop(db);
        assert!(Db::open(&path).err().unwrap().contains("schema 99"));
    }
}
