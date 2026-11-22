use codetether_api::migrations::{self, Error, Migration, Session};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};
struct Database {
    events: Arc<Mutex<Vec<String>>>,
    failure: Option<Error>,
}
impl Drop for Database {
    fn drop(&mut self) {
        self.events.lock().unwrap().push("close".into());
    }
}
impl Session for Database {
    fn lock(&mut self) -> Result<(), Error> {
        self.events.lock().unwrap().push("lock".into());
        Ok(())
    }
    fn initialize(&mut self, base_schema: &str) -> Result<(), Error> {
        assert_eq!(base_schema, migrations::BASE_SCHEMA);
        self.events.lock().unwrap().push("initialize".into());
        Ok(())
    }
    fn applied_names(&mut self) -> Result<BTreeSet<String>, Error> {
        self.events.lock().unwrap().push("read".into());
        Ok(BTreeSet::from(["001_old".into()]))
    }
    fn apply_atomically(&mut self, migration: &Migration) -> Result<(), Error> {
        self.events.lock().unwrap().push(migration.name.clone());
        self.failure.map_or(Ok(()), Err)
    }
}
fn plan() -> Vec<Migration> {
    ["001_old", "002_new", "003_next"]
        .into_iter()
        .map(|name| Migration {
            name: name.into(),
            sql: "SELECT 1".into(),
        })
        .collect()
}
#[test]
fn lock_covers_initialization_and_each_pending_migration() {
    let events = Arc::new(Mutex::new(vec![]));
    let report = migrations::run(
        Database {
            events: events.clone(),
            failure: None,
        },
        &plan(),
    )
    .unwrap();
    assert_eq!(report.skipped, ["001_old"]);
    assert_eq!(report.applied, ["002_new", "003_next"]);
    assert_eq!(
        *events.lock().unwrap(),
        ["lock", "initialize", "read", "002_new", "003_next", "close"]
    );
}
#[test]
fn failure_or_uncertain_commit_stops_without_retry_and_closes() {
    for error in [Error::MigrationFailed, Error::CommitUnknown] {
        let events = Arc::new(Mutex::new(vec![]));
        assert_eq!(
            migrations::run(
                Database {
                    events: events.clone(),
                    failure: Some(error)
                },
                &plan()
            ),
            Err(error)
        );
        assert_eq!(
            *events.lock().unwrap(),
            ["lock", "initialize", "read", "002_new", "close"]
        );
    }
}
#[test]
fn duplicate_or_unsorted_plans_never_touch_schema() {
    for names in [["002_x", "001_y"], ["001_x", "001_x"]] {
        let events = Arc::new(Mutex::new(vec![]));
        let plan: Vec<_> = names
            .into_iter()
            .map(|name| Migration {
                name: name.into(),
                sql: String::new(),
            })
            .collect();
        assert_eq!(
            migrations::run(
                Database {
                    events: events.clone(),
                    failure: None
                },
                &plan
            ),
            Err(Error::InvalidFile)
        );
        assert_eq!(*events.lock().unwrap(), ["close"]);
    }
}
#[test]
fn repository_discovery_excludes_administrative_scripts() {
    let directory =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../a2a_server/migrations");
    let migrations = migrations::discover(&directory).unwrap();
    assert!(!migrations.is_empty());
    assert!(
        migrations
            .windows(2)
            .all(|pair| pair[0].name < pair[1].name)
    );
    assert!(
        migrations
            .iter()
            .all(|m| !m.name.starts_with("enable_") && !m.name.starts_with("disable_"))
    );
    assert!(
        migrations
            .iter()
            .any(|m| m.name == "038_task_output_replay")
    );
    for migration in migrations {
        assert!(!migration.sql.lines().any(|line| matches!(
            line.trim().to_ascii_uppercase().as_str(),
            "BEGIN;" | "COMMIT;"
        )));
    }
    assert_eq!(
        migrations::discover(&directory.join("missing-directory")),
        Err(Error::FilesUnavailable)
    );
}

#[test]
fn embedded_schema_retains_all_captured_python_statements_in_order() {
    use codetether_api::json::{self, Value};
    let Value::Array(queries) = json::parse(include_str!("fixtures/base_schema.json")).unwrap()
    else {
        panic!()
    };
    assert_eq!(queries.len(), 69);
    let mut remainder = migrations::BASE_SCHEMA;
    for query in queries {
        let Value::String(query) = query else {
            panic!()
        };
        let start = remainder
            .find(&query)
            .expect("missing or reordered Python SQL");
        remainder = &remainder[start + query.len()..];
    }
    // Renames must tolerate missing legacy columns, without suppressing real
    // conflicts, permission failures, or unavailable database connections.
    assert_eq!(migrations::BASE_SCHEMA.matches("RENAME COLUMN").count(), 8);
    assert_eq!(
        migrations::BASE_SCHEMA
            .matches("IF EXISTS (SELECT 1 FROM pg_attribute")
            .count(),
        8
    );
    assert!(!migrations::BASE_SCHEMA.contains("WHEN OTHERS"));
}

#[test]
fn bundled_plan_matches_repository_migrations() {
    let directory =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../a2a_server/migrations");
    assert_eq!(
        migrations::bundled(),
        migrations::discover(&directory).unwrap()
    );
}
