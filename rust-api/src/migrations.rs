//! Startup migration orchestration. The native local PostgreSQL adapter lives
//! in `postgres::migrations`; readiness must wait for a successful run.
use std::{collections::BTreeSet, fs, io::Read, path::Path};

/// Embedded schema removes any need to import Python during initialization.
pub const BASE_SCHEMA: &str = include_str!("../sql/base_schema.sql");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Migration {
    pub name: String,
    pub sql: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    FilesUnavailable,
    InvalidFile,
    SessionUnavailable,
    MigrationFailed,
    CommitUnknown,
}
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub applied: Vec<String>,
    pub skipped: Vec<String>,
}
/// Numbered scripts only; administrative enable_rls/disable_rls are excluded.
/// Missing directories are errors rather than a successful empty schema setup.
pub fn discover(directory: &Path) -> Result<Vec<Migration>, Error> {
    let mut paths = vec![];
    for entry in fs::read_dir(directory).map_err(|_| Error::FilesUnavailable)? {
        let entry = entry.map_err(|_| Error::FilesUnavailable)?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let bytes = name.as_bytes();
        if bytes.len() < 8
            || !bytes[..3].iter().all(u8::is_ascii_digit)
            || bytes[3] != b'_'
            || !name.ends_with(".sql")
        {
            continue;
        }
        if !entry
            .file_type()
            .map_err(|_| Error::FilesUnavailable)?
            .is_file()
        {
            return Err(Error::InvalidFile);
        }
        paths.push(entry.path());
    }
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let mut sql = String::new();
            fs::File::open(&path)
                .map_err(|_| Error::FilesUnavailable)?
                .take(16 * 1024 * 1024 + 1)
                .read_to_string(&mut sql)
                .map_err(|_| Error::FilesUnavailable)?;
            if sql.len() > 16 * 1024 * 1024 || sql.contains('\0') {
                return Err(Error::InvalidFile);
            }
            let sql = normalize(&sql);
            Ok(Migration {
                name: path.file_stem().unwrap().to_str().unwrap().into(),
                sql,
            })
        })
        .collect()
}

include!(concat!(env!("OUT_DIR"), "/bundled_migrations.rs"));

/// Numbered migrations packaged at build time, requiring no runtime source tree.
pub fn bundled() -> Vec<Migration> {
    BUNDLED
        .iter()
        .map(|(name, sql)| Migration {
            name: (*name).into(),
            sql: normalize(sql),
        })
        .collect()
}

fn normalize(sql: &str) -> String {
    // The adapter owns the transaction, including the migration tracking row.
    sql.lines()
        .filter(|line| {
            !matches!(
                line.trim().to_ascii_uppercase().as_str(),
                "BEGIN;" | "COMMIT;"
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Implementations own a dedicated database connection for their entire life.
/// Drop MUST close it, releasing the session advisory lock even on failure.
/// No method may reconnect or automatically retry an uncertain write.
pub trait Session {
    /// Acquire pg_advisory_lock(1129268293, 1) before any schema access.
    fn lock(&mut self) -> Result<(), Error>;
    /// Initialize the legacy base schema and schema_migrations table under lock.
    fn initialize(&mut self, base_schema: &str) -> Result<(), Error>;
    fn applied_names(&mut self) -> Result<BTreeSet<String>, Error>;
    /// Execute SQL and INSERT its name into schema_migrations in ONE transaction.
    /// Use ON CONFLICT (migration_name) DO NOTHING: some legacy SQL files
    /// already insert their own tracking row inside that same transaction.
    /// Roll back on known failure; return CommitUnknown if commit is uncertain.
    /// Legacy checksums are process-random hashes, not integrity evidence.
    fn apply_atomically(&mut self, migration: &Migration) -> Result<(), Error>;
}

/// Consumes the dedicated connection so every exit releases the lock. Never
/// starts subsequent migrations after a failure or an uncertain commit.
pub fn run(mut session: impl Session, migrations: &[Migration]) -> Result<Report, Error> {
    // Reject ambiguous plans before touching the database.
    if migrations
        .windows(2)
        .any(|pair| pair[0].name >= pair[1].name)
    {
        return Err(Error::InvalidFile);
    }
    session.lock()?;
    session.initialize(BASE_SCHEMA)?;
    let applied = session.applied_names()?;
    let mut report = Report::default();
    for migration in migrations {
        if applied.contains(&migration.name) {
            report.skipped.push(migration.name.clone());
        } else {
            session.apply_atomically(migration)?;
            report.applied.push(migration.name.clone());
        }
    }
    Ok(report)
}
