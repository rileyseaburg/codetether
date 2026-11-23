//! Explicit integration test: uses a disposable Docker PostgreSQL, never DATABASE_URL.
use codetether_api::migrations::{BASE_SCHEMA, discover};
use std::{
    io::Write,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
struct Database(String);
impl Drop for Database {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
    }
}
impl Database {
    fn start() -> Self {
        let output = Command::new("docker")
            .args([
                "run",
                "--detach",
                "--pull=never",
                "--network",
                "none",
                "--tmpfs",
                "/var/lib/postgresql/data",
                "-e",
                "POSTGRES_HOST_AUTH_METHOD=trust",
                "postgres:16-alpine",
            ])
            .output()
            .expect("Docker must be available");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let db = Self(String::from_utf8(output.stdout).unwrap().trim().into());
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            // The entrypoint's temporary initialization server is not readiness.
            let status = Command::new("docker")
                .args([
                    "exec",
                    &db.0,
                    "sh",
                    "-c",
                    "test \"$(cat /proc/1/comm)\" = postgres && pg_isready -U postgres",
                ])
                .output()
                .unwrap();
            if status.status.success() {
                return db;
            }
            assert!(Instant::now() < deadline, "PostgreSQL startup timed out");
            thread::sleep(Duration::from_millis(200));
        }
    }
    fn sql(&self, sql: &str) -> String {
        let mut child = Command::new("docker")
            .args([
                "exec",
                "-i",
                &self.0,
                "psql",
                "-X",
                "-U",
                "postgres",
                "-v",
                "ON_ERROR_STOP=1",
                "-Atq",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(sql.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "PostgreSQL failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().into()
    }
}
#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; creates disposable isolated database"]
fn base_schema_upgrades_preserve_data_and_numbered_migrations_apply() {
    let db = Database::start();
    db.sql(BASE_SCHEMA);
    db.sql("INSERT INTO tenants(id,realm_name) VALUES ('tenant','realm');
        INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('workspace','test','/test','tenant');
        INSERT INTO tasks(id,workspace_id,title,prompt,tenant_id) VALUES ('task','workspace','test','preserved','tenant');
        ALTER TABLE tasks RENAME COLUMN workspace_id TO codebase_id;");
    db.sql(BASE_SCHEMA);
    assert_eq!(
        db.sql("SELECT workspace_id || ':' || prompt FROM tasks WHERE id='task';"),
        "workspace:preserved"
    );
    db.sql(BASE_SCHEMA);
    let directory =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let migrations = discover(&directory).unwrap();
    for migration in &migrations {
        eprintln!("Applying {}", migration.name);
        let name = migration.name.replace('\'', "''");
        db.sql(&format!(
            "BEGIN;\n{}\n;\nINSERT INTO schema_migrations(migration_name) VALUES ('{}') ON CONFLICT (migration_name) DO NOTHING;\nCOMMIT;",
            migration.sql, name
        ));
    }
    // A later process runs base initialization against an already-upgraded database.
    db.sql(BASE_SCHEMA);
    assert_eq!(
        db.sql("SELECT count(*) FROM schema_migrations;"),
        migrations.len().to_string()
    );
    assert_eq!(
        db.sql("SELECT workspace_id || ':' || prompt FROM tasks WHERE id='task';"),
        "workspace:preserved"
    );
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; creates disposable isolated database"]
fn message_upsert_checks_ownership_and_never_overwrites_another_session() {
    use codetether_api::conversations::message_write::UPSERT_SQL;
    let db = Database::start();
    db.sql(BASE_SCHEMA);
    let directory =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for migration in discover(&directory).unwrap() {
        db.sql(&format!("BEGIN;\n{}\n; COMMIT;", migration.sql));
    }
    db.sql("INSERT INTO tenants(id,realm_name) VALUES ('t1','r1'),('t2','r2');
        INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('w1','one','/one','t1'),('w2','two','/two','t2');
        INSERT INTO sessions(id,workspace_id,tenant_id) VALUES ('s1','w1','t1'),('s2','w2','t2'),('legacy','w1',NULL);");
    {
        use codetether_api::{
            conversations::session_details::SQL,
            json::{self, Value},
        };
        let details = |workspace: &str, tenant: &str, session: &str| {
            let raw = db.sql(&format!("PREPARE session_detail(text,text,text) AS {SQL}; EXECUTE session_detail('{workspace}','{tenant}','{session}');"));
            let Value::Object(row) = json::parse(&raw).unwrap() else {
                panic!()
            };
            row
        };
        for id in ["s1", "legacy"] {
            let result = details("w1", "t1", id);
            assert_eq!(result["authorized"], Value::Bool(true));
            let Value::Array(rows) = &result["sessions"] else {
                panic!()
            };
            assert_eq!(rows.len(), 1);
            assert!(
                matches!(&rows[0], Value::Object(row) if row["id"] == Value::String(id.into()))
            );
        }
        for id in ["s2", "missing"] {
            assert_eq!(details("w1", "t1", id)["sessions"], Value::Array(vec![]));
        }
        let denied = details("w1", "t2", "s1");
        assert_eq!(denied["authorized"], Value::Bool(false));
        assert_eq!(denied["sessions"], Value::Array(vec![]));
    }
    {
        use codetether_api::conversations::active_session::SQL;
        let activate = |session: &str, workspace: &str, tenant: &str| {
            db.sql(&format!("PREPARE active_session(text,text,text) AS {SQL}; EXECUTE active_session('{session}','{workspace}','{tenant}');"))
        };
        assert_eq!(activate("s1", "w1", "t1"), "w1");
        assert_eq!(
            db.sql("SELECT session_id FROM workspaces WHERE id='w1';"),
            "s1"
        );
        for (session, workspace, tenant) in [
            ("s2", "w1", "t1"),
            ("s1", "w1", "t2"),
            ("missing", "w1", "t1"),
        ] {
            assert_eq!(activate(session, workspace, tenant), "");
            assert_eq!(
                db.sql("SELECT session_id FROM workspaces WHERE id='w1';"),
                "s1"
            );
        }
        assert_eq!(activate("legacy", "w1", "t1"), "w1");
        assert_eq!(
            db.sql("SELECT session_id FROM workspaces WHERE id='w1';"),
            "legacy"
        );
    }
    let budget = |tenant: &str| {
        use codetether_api::{
            billing::budget::Decision,
            json::{self, Value},
        };
        let raw = db.sql(&format!(
            "SELECT row_to_json(b) FROM check_token_budget('{tenant}',10000) b;"
        ));
        let Value::Object(row) = json::parse(&raw).unwrap() else {
            panic!()
        };
        Decision::from_row(&row).unwrap()
    };
    assert!(!budget("missing").allowed);
    assert!(budget("t1").allowed);
    db.sql("UPDATE tenants SET billing_model='prepaid',token_balance_micro_cents=0 WHERE id='t1';");
    assert!(!budget("t1").allowed);
    db.sql("UPDATE tenants SET token_balance_micro_cents=9007199254740993 WHERE id='t1';");
    let funded = budget("t1");
    assert!(funded.allowed);
    assert_eq!(funded.balance_micro_cents, 9007199254740993);
    {
        use codetether_api::{
            conversations::session_read::SQL,
            json::{self, Value},
        };
        let list = |workspace: &str, tenant: &str, limit: usize| {
            let raw=db.sql(&format!("PREPARE list_sessions(text,text,bigint) AS {SQL}; EXECUTE list_sessions('{workspace}','{tenant}',{limit});"));
            let Value::Object(result) = json::parse(&raw).unwrap() else {
                panic!()
            };
            result
        };
        let existing = list("w1", "t1", 10);
        assert_eq!(existing["authorized"], Value::Bool(true));
        let Value::Array(rows) = &existing["sessions"] else {
            panic!()
        };
        assert_eq!(rows.len(), 2);
        let limited = list("w1", "t1", 1);
        let Value::Array(rows) = &limited["sessions"] else {
            panic!()
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(list("w1", "t1", 0)["sessions"], Value::Array(vec![]));
        let denied = list("w1", "t2", 10);
        assert_eq!(denied["authorized"], Value::Bool(false));
        assert_eq!(denied["sessions"], Value::Array(vec![]));
    }
    {
        use codetether_api::conversations::session_write::SQL;
        db.sql("INSERT INTO sessions(id,workspace_id,tenant_id) VALUES ('legacy-meta','w1',NULL);");
        let save = |id: &str, workspace: &str, tenant: &str, title: &str| {
            db.sql(&format!("PREPARE save_session(text,text,text,text,text,text,text,timestamptz,timestamptz,text) AS {SQL}; EXECUTE save_session('{id}','{workspace}',NULL,'/test','{title}','1','{{}}','2026-11-22T12:00:00Z','2026-11-22T12:00:00Z','{tenant}');"))
        };
        assert_eq!(save("created", "w1", "t1", "first"), "created");
        assert_eq!(save("created", "w1", "t1", "updated"), "created");
        assert_eq!(save("created", "w2", "t2", "hijack"), "");
        assert_eq!(save("bad", "w1", "t2", "foreign"), "");
        assert_eq!(save("legacy-meta", "w1", "t1", "adopted"), "legacy-meta");
        assert_eq!(
            db.sql("SELECT title FROM sessions WHERE id='created';"),
            "updated"
        );
        assert_eq!(
            db.sql("SELECT tenant_id FROM sessions WHERE id='legacy-meta';"),
            "t1"
        );
    }
    let write = |id: &str, session: &str, workspace: &str, tenant: &str, content: &str| {
        // Only fixed synthetic values are interpolated by this test harness.
        db.sql(&format!("PREPARE write_message(text,text,text,text,text,double precision,text,text,timestamptz,text,text) AS {UPSERT_SQL};
            EXECUTE write_message('{id}','{session}','user','{content}','original-model',1.5,'{{}}','[]','2026-11-22T12:00:00Z','{workspace}','{tenant}');"))
    };
    assert_eq!(write("m1", "s1", "w1", "t1", "first"), "m1");
    assert_eq!(write("m1", "s1", "w1", "t1", "updated"), "m1");
    assert_eq!(write("m1", "s2", "w2", "t2", "cross-session"), "");
    assert_eq!(write("m2", "s2", "w1", "t1", "wrong-owner"), "");
    assert_eq!(write("m2", "s1", "w1", "t2", "wrong-tenant"), "");
    assert_eq!(write("m3", "legacy", "w1", "t1", "legacy"), "m3");
    assert_eq!(
        db.sql("SELECT content FROM session_messages WHERE id='m1';"),
        "updated"
    );
    assert_eq!(db.sql("SELECT count(*) FROM session_messages;"), "2");
    let read = |session: &str, workspace: &str, tenant: &str, limit: usize| {
        use codetether_api::{conversations::message_read::READ_SQL, json};
        let result=db.sql(&format!("PREPARE read_messages(text,text,text,bigint) AS {READ_SQL}; EXECUTE read_messages('{session}','{workspace}','{tenant}',{limit});"));
        json::parse(&result).unwrap()
    };
    use codetether_api::json::{Object, Value};
    let Value::Object(result) = read("s1", "w1", "t1", 10) else {
        panic!()
    };
    assert_eq!(result["authorized"], Value::Bool(true));
    let Value::Array(messages) = &result["messages"] else {
        panic!()
    };
    assert_eq!(messages.len(), 1);
    let Value::Object(message) = &messages[0] else {
        panic!()
    };
    assert_eq!(message["content"], Value::String("updated".into()));
    let denied = Value::Object(Object::from([
        ("authorized".into(), Value::Bool(false)),
        ("messages".into(), Value::Array(vec![])),
    ]));
    assert_eq!(read("s1", "w2", "t2", 10), denied);
    assert_eq!(read("missing", "w1", "t1", 10), denied);
    let empty = Value::Object(Object::from([
        ("authorized".into(), Value::Bool(true)),
        ("messages".into(), Value::Array(vec![])),
    ]));
    assert_eq!(read("s2", "w2", "t2", 10), empty);
    assert_eq!(read("s1", "w1", "t1", 0), empty);
    {
        use codetether_api::{
            billing::usage::{Error, FIND_SQL, LOCK_SQL, decode_existing},
            json,
        };
        let lock = |tenant: &str, session: &str, message: &str| {
            db.sql(&format!("BEGIN; PREPARE lock_usage(text,text,text) AS {LOCK_SQL}; EXECUTE lock_usage('{tenant}','{session}','{message}'); ROLLBACK;"))
        };
        assert_eq!(lock("t1", "s1", "m1"), "t1");
        assert_eq!(lock("t2", "s1", "m1"), "");
        assert_eq!(lock("t1", "s2", "m1"), "");
        let lookup = || {
            let raw = db.sql(&format!(
                "SELECT COALESCE(json_agg(q), '[]'::json) FROM ({}) q;",
                FIND_SQL
                    .replace("$1", "'t1'")
                    .replace("$2", "'s1'")
                    .replace("$3", "'m1'")
            ));
            let Value::Array(rows) = json::parse(&raw).unwrap() else {
                panic!()
            };
            rows.into_iter()
                .map(|r| {
                    let Value::Object(row) = r else { panic!() };
                    row
                })
                .collect::<Vec<_>>()
        };
        assert!(decode_existing(&lookup()).unwrap().is_none());
        let charge = "SELECT usage_id FROM record_token_usage('t1',NULL,'test','model',10,2,0,0,0,'s1',NULL,'m1');";
        db.sql(charge);
        let existing = decode_existing(&lookup()).unwrap().unwrap();
        assert_eq!(existing.request.tenant, "t1");
        assert_eq!(existing.request.counts.input_tokens, 10);
        assert_eq!(existing.request.counts.output_tokens, 2);
        db.sql(charge); // Simulate legacy duplication, not the new transaction protocol.
        assert!(matches!(decode_existing(&lookup()), Err(Error::Conflict)));
    }
    db.sql("INSERT INTO workers(worker_id,name,tenant_id) VALUES ('worker1','one','t1'),('worker2','two','t2'); UPDATE workspaces SET worker_id='worker1' WHERE id='w1';");
    {
        use codetether_api::conversations::resume_task::SQL;
        let create = |id: &str, session: &str, workspace: &str, tenant: &str| {
            db.sql(&format!("PREPARE resume_task(text,text,text,text,text,text,text,integer,jsonb,timestamptz) AS {SQL}; EXECUTE resume_task('{id}','{session}','{workspace}','{tenant}','resume','continue','build',0,'{{\"resume_session_id\":\"{session}\"}}','2026-11-22T12:00:00Z');"))
        };
        assert_eq!(create("resume-one", "s1", "w1", "t1"), "resume-one");
        assert_eq!(db.sql("SELECT status || ':' || (metadata->>'resume_session_id') FROM tasks WHERE id='resume-one';"), "pending:s1");
        assert_eq!(create("resume-one", "legacy", "w1", "t1"), "");
        assert_eq!(
            db.sql("SELECT metadata->>'resume_session_id' FROM tasks WHERE id='resume-one';"),
            "s1"
        );
        assert_eq!(
            create("resume-legacy", "legacy", "w1", "t1"),
            "resume-legacy"
        );
        for (id, session, workspace, tenant) in [
            ("resume-foreign", "s2", "w1", "t1"),
            ("resume-denied", "s1", "w1", "t2"),
            ("resume-unassigned", "s2", "w2", "t2"),
        ] {
            assert_eq!(create(id, session, workspace, tenant), "");
        }
    }
    {
        use codetether_api::{
            conversations::resume_target::SQL,
            json::{self, Value},
        };
        let target = |session: &str, workspace: &str, tenant: &str| {
            // FOR SHARE belongs to the inner query; row_to_json exposes its fields.
            db.sql(&format!("PREPARE resume_target(text,text,text) AS SELECT row_to_json(t) FROM ({SQL}) t; EXECUTE resume_target('{session}','{workspace}','{tenant}');"))
        };
        let Value::Object(row) = json::parse(&target("s1", "w1", "t1")).unwrap() else {
            panic!()
        };
        assert_eq!(row["worker_id"], Value::String("worker1".into()));
        assert_eq!(row["worker_tenant_id"], Value::String("t1".into()));
        assert_eq!(target("s2", "w1", "t1"), "");
        assert_eq!(target("s1", "w1", "t2"), "");
        assert!(!target("legacy", "w1", "t1").is_empty());
    }
    let worker_session = |worker: &str| {
        use codetether_api::conversations::session_write::WORKER_SQL;
        db.sql(&format!("PREPARE worker_session(text,text,text,text,text,text,text,timestamptz,timestamptz,text,text) AS {WORKER_SQL}; EXECUTE worker_session('worker-session','w1',NULL,NULL,'worker title','1','{{}}','2026-11-22T12:00:00Z','2026-11-22T12:00:00Z','t1','{worker}');"))
    };
    assert_eq!(worker_session("worker1"), "worker-session");
    assert_eq!(worker_session("worker2"), "");
    let worker_write = |worker: &str| {
        use codetether_api::conversations::message_write::WORKER_UPSERT_SQL;
        db.sql(&format!("PREPARE worker_write(text,text,text,text,text,double precision,text,text,timestamptz,text,text,text) AS {WORKER_UPSERT_SQL}; EXECUTE worker_write('worker-message','s1','user','worker-content',NULL,NULL,'{{}}','[]','2026-11-22T12:00:00Z','w1','t1','{worker}');"))
    };
    assert_eq!(worker_write("worker1"), "worker-message");
    assert_eq!(worker_write("worker2"), "");
    db.sql("UPDATE workspaces SET worker_id='worker2' WHERE id='w1';");
    assert_eq!(worker_session("worker1"), "");
    assert_eq!(worker_session("worker2"), "");
    assert_eq!(worker_write("worker1"), "");
    assert_eq!(worker_write("worker2"), ""); // worker belongs to another tenant
    db.sql("UPDATE workspaces SET worker_id=NULL WHERE id='w1';");
    assert_eq!(worker_write("worker1"), "");
    db.sql("UPDATE workspaces SET tenant_id='t2' WHERE id='w1';");
    assert_eq!(write("m1", "s1", "w1", "t1", "stale-binding"), "");
    assert_eq!(read("s1", "w1", "t1", 10), denied);
    assert_eq!(
        db.sql("SELECT content FROM session_messages WHERE id='m1';"),
        "updated"
    );
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; creates disposable isolated database"]
fn execution_cancellation_is_tenant_scoped_atomic_and_preserves_worker_claims() {
    use codetether_api::{execution::repository::CANCEL_SQL, json::{self, Value}};
    let db = Database::start();
    execution_schema(&db);
    db.sql("INSERT INTO tenants(id,realm_name) VALUES ('t1','r1'),('t2','r2');
        INSERT INTO workers(worker_id,name,tenant_id) VALUES ('worker','Worker','t1');
        INSERT INTO tasks(id,title,prompt,status,tenant_id,worker_id,metadata) SELECT s,s,'retained prompt',s,'t1','worker','{\"retained\":true}'::jsonb FROM unnest(ARRAY['pending','assigned','queued','running','completed','failed','cancelled']) s;
        INSERT INTO tasks(id,title,prompt,status,tenant_id) VALUES ('foreign','Foreign','private','pending','t2'), ('rollback','Rollback','test','pending','t1'), ('race','Race','test','pending','t1');");
    let cancel = |id: &str, tenant: &str| {
        let response = db.sql(&format!("PREPARE cancel_execution(text,text,timestamptz) AS {CANCEL_SQL}; EXECUTE cancel_execution('{id}','{tenant}','2026-11-22T12:00:00Z');"));
        let Value::Object(row) = json::parse(&response).unwrap() else { panic!() };
        row
    };
    for state in ["pending", "assigned", "queued", "running", "completed", "failed", "cancelled"] {
        let before = db.sql(&format!("SELECT to_jsonb(t) FROM tasks t WHERE id='{state}';"));
        let response = cancel(state, "t1");
        if matches!(state, "pending" | "assigned") {
            assert_eq!(response["outcome"], Value::String("cancelled".into()));
            let Value::Object(task) = &response["task"] else { panic!() };
            assert_eq!(task["status"], Value::String("cancelled".into()));
            assert_eq!(task["worker_id"], Value::String("worker".into()));
            assert_eq!(task["prompt"], Value::String("retained prompt".into()));
            assert_eq!(task["metadata"], json::parse(r#"{"retained":true}"#).unwrap());
            let after = db.sql(&format!("SELECT to_jsonb(t) FROM tasks t WHERE id='{state}';"));
            assert_eq!(cancel(state, "t1")["outcome"], Value::String("not_cancelable".into()));
            assert_eq!(db.sql(&format!("SELECT to_jsonb(t) FROM tasks t WHERE id='{state}';")), after);
        } else {
            assert_eq!(response["outcome"], Value::String("not_cancelable".into()));
            assert_eq!(response["task"], Value::Null);
            assert_eq!(db.sql(&format!("SELECT to_jsonb(t) FROM tasks t WHERE id='{state}';")), before);
        }
    }
    for (id, tenant) in [("foreign", "t1"), ("missing", "t1"), ("rollback", "")] {
        let response = cancel(id, tenant);
        assert_eq!(response["outcome"], Value::String("missing".into()));
        assert_eq!(response["task"], Value::Null);
    }
    assert_eq!(db.sql("SELECT status FROM tasks WHERE id='foreign';"), "pending");
    db.sql(&format!("BEGIN; PREPARE cancel_execution(text,text,timestamptz) AS {CANCEL_SQL}; EXECUTE cancel_execution('rollback','t1','2026-11-22T12:00:00Z'); ROLLBACK;"));
    assert_eq!(db.sql("SELECT status FROM tasks WHERE id='rollback';"), "pending", "RETURNING is not commit confirmation");

    thread::scope(|scope| {
        let claim = scope.spawn(|| db.sql("SET application_name='codetether-claim-race'; BEGIN; UPDATE tasks SET status='running',worker_id='worker' WHERE id='race'; SELECT pg_sleep(2); COMMIT;"));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if db.sql("SELECT count(*) FROM pg_stat_activity WHERE application_name='codetether-claim-race' AND wait_event='PgSleep';") == "1" { break; }
            assert!(Instant::now() < deadline, "worker claim did not acquire row lock");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(cancel("race", "t1")["outcome"], Value::String("not_cancelable".into()));
        claim.join().unwrap();
    });
    assert_eq!(db.sql("SELECT status || ':' || worker_id FROM tasks WHERE id='race';"), "running:worker");
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; creates disposable isolated database"]
fn execution_cancel_adapter_publishes_only_after_visible_commit() {
    use codetether_api::{
        execution::cancel::{self, Outcome, Write},
        json::{self, Value}, timestamp::Timestamp,
    };
    // Test-only psql transport: no application DATABASE_URL is consulted.
    struct Adapter<'a>(&'a Database);
    impl cancel::Database for Adapter<'_> {
        fn commit_cancellation(&mut self, sql: &str, parameters: &[Value]) -> Result<Value, cancel::Error> {
            let args: Vec<_> = parameters.iter().map(|value| {
                let Value::String(value) = value else { panic!("expected string parameter") };
                format!("'{}'", value.replace('\'', "''"))
            }).collect();
            let result = self.0.sql(&format!("BEGIN; PREPARE cancellation(text,text,timestamptz) AS {sql}; EXECUTE cancellation({}); COMMIT;", args.join(",")));
            json::parse(&result).map_err(|_| cancel::Error::InvalidResult)
        }
    }
    let db = Database::start();
    execution_schema(&db);
    db.sql("INSERT INTO tenants(id,realm_name) VALUES ('tenant','realm'); INSERT INTO tasks(id,title,prompt,status,tenant_id) VALUES ('task','Task','Prompt','pending','tenant');");
    let now = Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap();
    let result = Write::prepare("task", "tenant", &now).unwrap().commit(&mut Adapter(&db), |task| {
        assert_eq!(task.id(), "task");
        // This is a new database connection: the update must already be committed.
        assert_eq!(db.sql("SELECT status FROM tasks WHERE id='task';"), "cancelled");
        Err("synthetic broker outage")
    }).unwrap();
    assert!(matches!(result, Outcome::Cancelled { publication: Err("synthetic broker outage"), .. }));
    let repeated = Write::prepare("task", "tenant", &now).unwrap().commit(&mut Adapter(&db), |_| -> Result<(), ()> { panic!("repeat cancellation published") }).unwrap();
    assert!(matches!(repeated, Outcome::NotCancelable));
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; creates disposable isolated database"]
fn execution_reads_filter_tenants_and_preserve_priority_order() {
    use codetether_api::{execution::{read::{self, Reader}, repository::Error}, json::{self, Object, Value}};
    struct Adapter<'a>(&'a Database);
    impl read::Database for Adapter<'_> {
        fn query_rows(&self, sql: &str, parameters: &[Value]) -> Result<Vec<Object>, Error> {
            let types = vec!["text"; parameters.len()].join(",");
            let args: Vec<_> = parameters.iter().map(|value| { let Value::String(v) = value else { panic!() }; format!("'{}'", v.replace('\'', "''")) }).collect();
            let response = self.0.sql(&format!("PREPARE execution_read({types}) AS {sql}; EXECUTE execution_read({});", args.join(",")));
            response.lines().filter(|line| !line.is_empty()).map(|line| match json::parse(line) {
                Ok(Value::Object(row)) => Ok(row), _ => Err(Error::InvalidRecord),
            }).collect()
        }
    }
    let db = Database::start(); execution_schema(&db);
    db.sql("INSERT INTO tenants(id,realm_name) VALUES ('t1','r1'),('t2','r2');
        INSERT INTO tasks(id,title,prompt,priority,created_at,tenant_id) VALUES
        ('low','Low','Prompt',1,'2026-11-22T10:00:00Z','t1'),
        ('later','Later','Prompt',2,'2026-11-22T12:00:00Z','t1'),
        ('earlier','Earlier','Prompt',2,'2026-11-22T11:00:00Z','t1'),
        ('foreign','Foreign','Secret',99,'2026-11-22T10:00:00Z','t2'),
        ('global','Global','Global',99,'2026-11-22T10:00:00Z',NULL);");
    let adapter = Adapter(&db); let reader = Reader::new(&adapter, "t1").unwrap();
    assert_eq!(reader.list().unwrap().iter().map(|task| task.id()).collect::<Vec<_>>(), ["earlier", "later", "low"]);
    assert_eq!(reader.get("low").unwrap().unwrap().id(), "low");
    assert!(reader.get("foreign").unwrap().is_none()); assert!(reader.get("global").unwrap().is_none());
    assert!(reader.get("missing").unwrap().is_none());
    assert!(reader.get("'; DROP TABLE tasks;--").unwrap().is_none());
    assert_eq!(Reader::new(&adapter, "t2").unwrap().list().unwrap().len(), 1);
    assert_eq!(db.sql("SELECT count(*) FROM tasks;"), "5");
    use codetether_api::{execution::{cancel, repository::Repository, store::{Store, PublicationStatus}, AgentTask}, timestamp::Timestamp};
    impl cancel::Database for Adapter<'_> {
        fn commit_cancellation(&mut self, sql: &str, parameters: &[Value]) -> Result<Value, cancel::Error> {
            let args: Vec<_> = parameters.iter().map(|value| { let Value::String(v) = value else { panic!() }; format!("'{}'", v.replace('\'', "''")) }).collect();
            let response = self.0.sql(&format!("BEGIN; PREPARE cancellation(text,text,timestamptz) AS {sql}; EXECUTE cancellation({}); COMMIT;", args.join(",")));
            json::parse(&response).map_err(|_| cancel::Error::InvalidResult)
        }
    }
    let store = Store::new(Adapter(&db), "t1", |task: &AgentTask| {
        assert_eq!(task.id(), "low");
        assert_eq!(db.sql("SELECT status FROM tasks WHERE id='low';"), "cancelled");
        Err("broker unavailable")
    }).unwrap();
    let now = Timestamp::from_value(&Value::String("2026-11-22T13:00:00".into())).unwrap();
    use codetether_api::{policy::access::{ResourceResolver, ResourceScope}, protocol::rpc::tasks::AccessError};
    let resource = store.resolve("low").unwrap();
    assert!(matches!(resource.scope, ResourceScope::Tenant(ref tenant) if tenant == "t1"));
    assert_eq!(resource.owner_id, None);
    for id in ["foreign", "global", "missing"] {
        assert!(matches!(store.resolve(id), Err(AccessError::Forbidden)));
    }
    assert_eq!(store.list().unwrap().len(), 3);
    assert!(store.get("foreign").unwrap().is_none());
    assert!(store.cancel_pending("foreign", &now).unwrap().is_none());
    assert_eq!(store.publication_status(), PublicationStatus::default());
    assert_eq!(store.cancel_pending("low", &now).unwrap().unwrap().id(), "low");
    assert_eq!(store.publication_status(), PublicationStatus { attempted: 1, failed: 1 });
    assert!(matches!(store.cancel_pending("low", &now), Err(Error::NotCancelable)));
    assert_eq!(store.publication_status(), PublicationStatus { attempted: 1, failed: 1 });
}

fn execution_schema(db: &Database) {
    db.sql(BASE_SCHEMA);
    let sql = codetether_api::migrations::bundled().into_iter().map(|migration| migration.sql).collect::<Vec<_>>().join("\n");
    db.sql(&sql);
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; creates disposable isolated database"]
fn queue_runs_require_both_user_and_tenant_and_hide_execution_secrets() {
    use codetether_api::{json::{self, Value}, postgres::queue_runs::{GET_SQL, LIST_SQL}};
    let db = Database::start();
    execution_schema(&db);
    db.sql("INSERT INTO tenants(id,realm_name) VALUES ('qa','qa'),('qb','qb');
        INSERT INTO users(id,email,password_hash,tenant_id) VALUES ('alice','alice@example.test','unused','qa'),('bob','bob@example.test','unused','qa');
        INSERT INTO tasks(id,title,prompt,tenant_id) VALUES ('ta','a','a','qa'),('tb','b','b','qb');
        INSERT INTO task_runs(id,task_id,user_id,tenant_id,status,lease_owner,created_at) VALUES
        ('own','ta','alice','qa','running','secret-worker',now()),
        ('other-user','ta','bob','qa','running','secret-worker',now()),
        ('other-tenant','tb','alice','qb','running','secret-worker',now()),
        ('mismatched-task','tb','alice','qa','running','secret-worker',now()),
        ('old','ta','alice','qa','completed','secret-worker',now()-interval '1 day');");
    let list = |tenant: &str, user: &str, status: &str, limit: u32| db.sql(&format!(
        "PREPARE queue_list(text,text,text,integer) AS {LIST_SQL}; EXECUTE queue_list('{tenant}','{user}',{status},{limit});"
    ));
    let filtered = list("qa", "alice", "'running'", 100);
    let Value::Object(run) = json::parse(&filtered).unwrap() else { panic!() };
    assert_eq!(run.get("id"), Some(&Value::String("own".into())));
    assert!(run.get("lease_owner").is_none());
    assert!(run.get("result_full").is_none());
    let all = list("qa", "alice", "NULL", 100);
    assert_eq!(all.lines().count(), 2);
    assert_eq!(list("qa", "alice", "NULL", 1).lines().count(), 1);
    assert!(list("missing", "alice", "NULL", 100).is_empty());
    for id in ["other-user", "other-tenant", "mismatched-task", "missing"] {
        assert!(db.sql(&format!("PREPARE queue_get(text,text,text) AS {GET_SQL}; EXECUTE queue_get('qa','alice','{id}');")).is_empty());
    }
    let detail = db.sql(&format!("PREPARE queue_get(text,text,text) AS {GET_SQL}; EXECUTE queue_get('qa','alice','own');"));
    let Value::Object(detail) = json::parse(&detail).unwrap() else { panic!() };
    assert_eq!(detail.get("user_id"), Some(&Value::String("alice".into())));
    assert!(detail.get("lease_owner").is_none());
    assert!(detail.get("result_full").is_some());
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; creates disposable isolated database"]
fn user_queue_summary_scopes_limits_counts_and_bounded_history() {
    use codetether_api::{json::{self, Object, Value}, postgres::queue_summary::SQL};
    let db = Database::start();
    execution_schema(&db);
    db.sql("INSERT INTO tenants(id,realm_name) VALUES ('qa','qa'),('qb','qb');
        INSERT INTO users(id,email,password_hash,tenant_id,concurrency_limit,tasks_limit,tasks_used_this_month,max_runtime_seconds,tier_id)
        VALUES ('alice','alice@example.test','unused','qa',3,300,42,1800,'pro'),('bob','bob@example.test','unused','qa',1,10,0,600,'free');
        INSERT INTO tasks(id,title,prompt,tenant_id) VALUES ('ta','visible title','a','qa'),('tb','hidden title','b','qb');
        INSERT INTO task_runs(id,task_id,user_id,tenant_id,status,priority,created_at)
        SELECT 'queued-'||n,'ta','alice','qa','queued',n,now() FROM generate_series(1,25) n;
        INSERT INTO task_runs(id,task_id,user_id,tenant_id,status,created_at,completed_at,result_summary)
        SELECT 'done-'||n,'ta','alice','qa','completed',now(),now()-n*interval '1 minute','done' FROM generate_series(1,12) n;
        INSERT INTO task_runs(id,task_id,user_id,tenant_id,status,created_at) VALUES
        ('running','ta','alice','qa','running',now()),
        ('needs-input','ta','alice','qa','needs_input',now()),
        ('ancient','ta','alice','qa','failed',now()-interval '31 days'),
        ('foreign-user','ta','bob','qa','running',now()),
        ('foreign-tenant','tb','alice','qb','running',now()),
        ('mismatched-task','tb','alice','qa','running',now());");
    let summary = |tenant: &str, user: &str| {
        let raw = db.sql(&format!("PREPARE summary(text,text) AS {SQL}; EXECUTE summary('{tenant}','{user}');"));
        let Value::Object(value) = json::parse(&raw).unwrap() else { panic!() };
        value
    };
    fn object<'a>(value: &'a Object, name: &str) -> &'a Object {
        let Some(Value::Object(o)) = value.get(name) else { panic!("{name}") }; o
    }
    fn array<'a>(value: &'a Object, name: &str) -> &'a Vec<Value> {
        let Some(Value::Array(a)) = value.get(name) else { panic!("{name}") }; a
    }
    let value = summary("qa", "alice");
    let counts = object(&value, "queue");
    for (name, count) in [("queued",25),("running",1),("needs_input",1),("completed_24h",12),("failed_24h",0),("total_this_month",39)] {
        assert_eq!(counts.get(name), Some(&Value::from(count as u64)), "{name}");
    }
    assert_eq!(object(&value,"limits").get("tasks_used"), Some(&Value::from(42u64)));
    assert_eq!(object(&value,"limits").get("tier"), Some(&Value::String("pro".into())));
    let active = array(&value,"active_runs");
    assert_eq!(active.len(),20);
    for (index, id) in ["running", "needs-input", "queued-25"].iter().enumerate() {
        let Value::Object(row) = &active[index] else { panic!() };
        assert_eq!(row.get("id"), Some(&Value::String((*id).into())));
        assert_eq!(row.get("title"), Some(&Value::String("visible title".into())));
    }
    assert_eq!(array(&value,"recent_runs").len(),10);
    assert!(!json::encode(&Value::Object(value)).contains("hidden title"));
    let missing = summary("qa", "missing");
    assert!(array(&missing,"active_runs").is_empty());
    assert!(array(&missing,"recent_runs").is_empty());
    assert_eq!(object(&missing,"limits").get("tier"),Some(&Value::String("free".into())));
    // The ID exists, but its billing limits belong to a different tenant.
    let foreign = summary("qb", "alice");
    assert_eq!(object(&foreign,"limits").get("tasks_used"),Some(&Value::from(0u64)));
    assert_eq!(object(&foreign,"limits").get("tier"),Some(&Value::String("free".into())));
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; creates disposable isolated database"]
fn admin_queue_summary_reports_global_counts_notifications_and_capacity() {
    use codetether_api::{json::{self, Object, Value}, postgres::queue_admin::SQL};
    let db = Database::start();
    execution_schema(&db);
    let read = || {
        let Value::Object(value) = json::parse(&db.sql(SQL)).unwrap() else { panic!() }; value
    };
    fn section<'a>(value: &'a Object, name: &str) -> &'a Object {
        let Some(Value::Object(value)) = value.get(name) else { panic!("{name}") }; value
    }
    let empty = read();
    for name in ["queued", "running", "completed_24h"] {
        assert_eq!(section(&empty,"queue").get(name),Some(&Value::from(0u64)));
    }
    assert_eq!(section(&empty,"workers").get("last_heartbeat"),Some(&Value::Null));
    db.sql("INSERT INTO tenants(id,realm_name) VALUES ('qa','qa'),('qb','qb');
        INSERT INTO task_runs(id,task_id,tenant_id,status,created_at,updated_at,notification_status,notification_next_retry_at,webhook_status,webhook_next_retry_at) VALUES
        ('qa','ta','qa','queued',now()-interval '10 minutes',now()-interval '10 minutes','failed',now()-interval '1 minute','pending',NULL),
        ('qb','tb','qb','queued',now()-interval '5 minutes',now()-interval '6 minutes','pending',NULL,'failed',now()-interval '1 minute'),
        ('running','tc','qa','running',now(),now(),'failed',now()+interval '1 hour','failed',now()+interval '1 hour'),
        ('done','td','qa','completed',now(),now(),'sent',NULL,'sent',NULL),
        ('failed','te','qb','failed',now(),now(),'pending',NULL,'pending',NULL),
        ('old','tf','qb','completed',now()-interval '2 days',now()-interval '2 days','sent',NULL,'sent',NULL);
        INSERT INTO hosted_workers(id,status,max_concurrent_tasks,current_tasks,last_heartbeat) VALUES
        ('a','active',4,2,'2026-01-01'),('b','active',6,3,'2026-01-02'),('stopped','stopped',100,100,'2025-01-01');");
    db.sql("INSERT INTO users(id,email,password_hash,tenant_id) VALUES ('running-user','running@example.test','unused','qa'); UPDATE task_runs SET runtime_seconds=12 WHERE id='done'; UPDATE task_runs SET user_id='running-user' WHERE id='running'; UPDATE task_runs SET runtime_seconds=100 WHERE id='old';");
    let value = read();
    assert_eq!(section(&value,"queue").get("users_with_running_tasks"),Some(&Value::from(1u64)));
    let Some(Value::Number(average)) = section(&value,"queue").get("avg_runtime_seconds") else { panic!("average runtime") };
    assert_eq!(average.as_str().parse::<f64>().unwrap(),12.0);
    for (group, key, expected) in [
        ("queue","queued",2),("queue","running",1),("queue","completed_24h",1),("queue","failed_24h",1),
        ("notifications","email_failed_ready",1),("notifications","email_pending_stuck",1),
        ("notifications","webhook_failed_ready",1),("notifications","webhook_pending_stuck",1),
        ("notifications","emails_sent_24h",1),("notifications","webhooks_sent_24h",1),
        ("workers","active_pools",2),("workers","total_capacity",10),("workers","current_load",5),
    ] { assert_eq!(section(&value,group).get(key),Some(&Value::from(expected as u64)),"{group}/{key}"); }
    let max = section(&value,"queue").get("max_wait_seconds").unwrap();
    let Value::Number(max) = max else { panic!() };
    assert!(max.as_str().parse::<u64>().unwrap() >= 600);
    assert!(matches!(section(&value,"workers").get("last_heartbeat"),Some(Value::String(s)) if s.starts_with("2026-01-02")));
}
