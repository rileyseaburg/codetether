#![cfg(unix)]
use codetether_api::postgres::{Error, Session, Transaction};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
fn directory(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "ct-pg-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&path).unwrap();
    path
}
#[test]
fn local_transport_refuses_password_authentication_without_sending_credentials() {
    let dir = directory("auth");
    let path = dir.join("socket");
    let server = UnixListener::bind(&path).unwrap();
    let thread = std::thread::spawn(move || {
        let (mut socket, _) = server.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut size = [0; 4];
        socket.read_exact(&mut size).unwrap();
        let mut startup = vec![0; u32::from_be_bytes(size) as usize - 4];
        socket.read_exact(&mut startup).unwrap();
        assert_eq!(&startup[..4], &196610_u32.to_be_bytes());
        socket.write_all(&[b'R', 0, 0, 0, 8, 0, 0, 0, 3]).unwrap();
        let mut one = [0];
        assert_eq!(socket.read(&mut one).unwrap(), 0);
    });
    assert!(matches!(
        Session::connect(&path, "user", "db", Duration::from_secs(2)),
        Err(Error::UnsupportedAuth)
    ));
    thread.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn malformed_startup_frames_are_bounded_and_invalid_configuration_never_connects() {
    assert!(matches!(
        Session::connect(
            std::path::Path::new("relative"),
            "u",
            "d",
            Duration::from_secs(1)
        ),
        Err(Error::InvalidInput)
    ));
    let dir = directory("bounds");
    let path = dir.join("socket");
    let server = UnixListener::bind(&path).unwrap();
    let thread = std::thread::spawn(move || {
        let (mut socket, _) = server.accept().unwrap();
        let mut len = [0; 4];
        socket.read_exact(&mut len).unwrap();
        let mut startup = vec![0; u32::from_be_bytes(len) as usize - 4];
        socket.read_exact(&mut startup).unwrap();
        socket.write_all(&[b'R', 0x7f, 0xff, 0xff, 0xff]).unwrap();
    });
    assert!(matches!(
        Session::connect(&path, "u", "d", Duration::from_secs(2)),
        Err(Error::Limit)
    ));
    thread.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
}
struct Database {
    id: String,
    dir: PathBuf,
    tcp: Option<std::net::SocketAddr>,
    scram: bool,
}
impl Drop for Database {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.id])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = fs::remove_dir_all(&self.dir);
    }
}
impl Database {
    fn start() -> Self { Self::start_transport(false) }
    fn start_transport(tcp: bool) -> Self {
        let dir = directory("real");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        let mut docker = Command::new("docker");
        docker.args(["run", "--detach", "--pull=never"]);
        if tcp { docker.args(["--publish", "127.0.0.1::5432"]); }
        else { docker.args(["--network", "none"]); }
        let output = docker.args([
                "--tmpfs",
                "/var/lib/postgresql/data",
                "-e",
                "POSTGRES_HOST_AUTH_METHOD=trust",
                "-v",
            ])
            .arg(format!("{}:/socket", dir.display()))
            .args([
                "postgres:16-alpine",
                "-c",
                "unix_socket_directories=/socket,/var/run/postgresql",
                "-c",
                if tcp { "listen_addresses=*" } else { "listen_addresses=" },
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut db = Self {
            id: String::from_utf8(output.stdout).unwrap().trim().into(),
            dir,
            tcp: None,
            scram: false,
        };
        if tcp {
            let port=Command::new("docker").args(["port",&db.id,"5432/tcp"]).output().unwrap();
            assert!(port.status.success());
            db.tcp=Some(String::from_utf8(port.stdout).unwrap().trim().parse().unwrap());
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let state = Command::new("docker")
                .args(["inspect", "--format", "{{.State.Running}}", &db.id])
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&state.stdout).trim(),
                "true",
                "test database exited during startup"
            );
            if Command::new("docker")
                .args([
                    "exec",
                    &db.id,
                    "sh",
                    "-c",
                    "test \"$(cat /proc/1/comm)\" = postgres && pg_isready -h /socket -U postgres",
                ])
                .output()
                .unwrap()
                .status
                .success()
            {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(100));
        }
        db
    }
    fn endpoint(&self) -> codetether_api::postgres::usage::Endpoint {
        use codetether_api::postgres::usage::Endpoint;
        self.tcp.map(Endpoint::Tcp).unwrap_or_else(||Endpoint::Unix(self.dir.join(".s.PGSQL.5432")))
    }
    fn password(&self) -> Option<codetether_api::postgres::usage::Password> {
        self.scram.then(|| codetether_api::postgres::usage::Password::new("synthetic-runtime-password".into()).unwrap())
    }
    fn enable_scram(&mut self) {
        let mut admin = self.connect();
        admin.query("SET password_encryption='scram-sha-256'", &[]).unwrap();
        admin.query("ALTER ROLE postgres PASSWORD 'synthetic-runtime-password'", &[]).unwrap();
        let changed = Command::new("docker").args([
            "exec", &self.id, "sh", "-c",
            "printf '%s\\n' 'local all all trust' 'host all all all scram-sha-256' > /var/lib/postgresql/data/pg_hba.conf",
        ]).output().unwrap();
        assert!(changed.status.success());
        admin.query("SELECT pg_reload_conf()", &[]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if Session::connect_tcp_password(self.tcp.unwrap(), "postgres", "postgres", "synthetic-runtime-password", Duration::from_secs(2)).is_ok() {break;}
            assert!(Instant::now()<deadline, "SCRAM reload failed");
            std::thread::sleep(Duration::from_millis(20));
        }
        self.scram = true;
        assert!(matches!(Session::connect_tcp(self.tcp.unwrap(), "postgres", "postgres", Duration::from_secs(2)), Err(Error::UnsupportedAuth)));
    }
    fn connect(&self) -> Session {
        Session::connect(
            &self.dir.join(".s.PGSQL.5432"),
            "postgres",
            "postgres",
            Duration::from_secs(5),
        )
        .unwrap()
    }
}
#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; isolated Unix socket database"]
fn native_wire_executes_bound_queries_transactions_and_closes_on_errors() {
    let db = Database::start();
    let mut session = db.connect();
    assert_eq!(
        session.protocol_minor(),
        0,
        "PostgreSQL 16 negotiates protocol 3.0"
    );
    let value = "'; DROP TABLE retained; -- 世界";
    let result = session
        .query(
            "SELECT $1::text AS value, $2::text AS missing, $3::text AS empty",
            &[Some(value), None, Some("")],
        )
        .unwrap();
    assert_eq!(result.columns, ["value", "missing", "empty"]);
    assert_eq!(
        result.rows,
        vec![vec![Some(value.into()), None, Some("".into())]]
    );
    assert_eq!(result.command, "SELECT 1");
    assert_eq!(result.transaction, Transaction::Idle);
    session
        .query("CREATE TABLE retained (value text)", &[])
        .unwrap();
    assert_eq!(
        session.query("BEGIN", &[]).unwrap().transaction,
        Transaction::InTransaction
    );
    session
        .query("INSERT INTO retained VALUES ($1)", &[Some(value)])
        .unwrap();
    assert_eq!(
        session.query("COMMIT", &[]).unwrap().transaction,
        Transaction::Idle
    );
    let mut other = db.connect();
    assert_eq!(
        other.query("SELECT value FROM retained", &[]).unwrap().rows[0][0],
        Some(value.into())
    );
    session.query("BEGIN", &[]).unwrap();
    session
        .query("INSERT INTO retained VALUES ('uncommitted')", &[])
        .unwrap();
    assert!(
        matches!(session.query("SELECT 1 / 0", &[]), Err(Error::Server(code)) if code == *b"22012")
    );
    assert!(matches!(session.query("SELECT 1", &[]), Err(Error::Closed)));
    // A failed session is closed, rolling back its outstanding transaction.
    assert_eq!(
        other
            .query("SELECT count(*)::text FROM retained", &[])
            .unwrap()
            .rows[0][0],
        Some("1".into())
    );
}

#[test]
fn current_protocol_accepts_variable_length_backend_keys() {
    let dir = directory("v32");
    let path = dir.join("socket");
    let listener = UnixListener::bind(&path).unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut size = [0; 4];
        socket.read_exact(&mut size).unwrap();
        let mut startup = vec![0; u32::from_be_bytes(size) as usize - 4];
        socket.read_exact(&mut startup).unwrap();
        let mut send = |tag: u8, body: &[u8]| {
            socket.write_all(&[tag]).unwrap();
            socket
                .write_all(&((body.len() + 4) as u32).to_be_bytes())
                .unwrap();
            socket.write_all(body).unwrap();
        };
        send(b'R', &[0, 0, 0, 0]);
        send(b'S', b"client_encoding\0UTF8\0");
        send(b'K', &[0; 36]);
        send(b'Z', b"I");
    });
    let session = Session::connect(&path, "user", "db", Duration::from_secs(2)).unwrap();
    assert_eq!(session.protocol_minor(), 2);
    drop(session);
    server.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; isolated Unix socket database"]
fn native_execution_repository_reads_cancels_and_tracks_commit_failures() {
    use codetether_api::{
        execution::{
            AgentTask,
            repository::{Error as StoreError, Repository},
            store::{PublicationStatus, Store},
        },
        json::Value,
        policy::access::{ResourceResolver, ResourceScope},
        postgres::execution,
        timestamp::Timestamp,
    };
    use std::cell::{Cell, RefCell};
    let db = Database::start();
    let mut setup = db.connect();
    setup.batch(codetether_api::migrations::BASE_SCHEMA).unwrap();
    for migration in codetether_api::migrations::bundled() {
        setup.batch(&migration.sql).unwrap();
    }
    setup.batch("INSERT INTO tenants(id,realm_name) VALUES ('t1','r1'),('t2','r2');").unwrap();
    for (id, tenant, status) in [
        ("own", "t1", "pending"),
        ("assigned", "t1", "assigned"),
        ("inconsistent", "t1", "pending"),
        ("foreign", "t2", "pending"),
        ("deferred", "t1", "pending"),
    ] {
        setup.query("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ($1,$2,'Title','Prompt',$3)", &[Some(id), Some(tenant), Some(status)]).unwrap();
    }
    setup.query("CREATE FUNCTION reject_deferred() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id = 'deferred' THEN RAISE EXCEPTION 'synthetic deferred failure'; END IF; RETURN NEW; END $$", &[]).unwrap();
    setup.query("CREATE CONSTRAINT TRIGGER reject_deferred AFTER UPDATE ON tasks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_deferred()", &[]).unwrap();
    setup.batch("INSERT INTO task_runs(id,task_id,tenant_id,status) VALUES ('own-queued','own','t1','queued'),('own-legacy','own',NULL,'queued'),('own-history','own','t1','completed'),('assigned-foreign','assigned','t2','queued'),('inconsistent-running','inconsistent','t1','running'),('deferred-queued','deferred','t1','queued');").unwrap();
    let observer = RefCell::new(db.connect());
    let published = Cell::new(0);
    let transport = execution::Database::connect(
        &db.dir.join(".s.PGSQL.5432"),
        "postgres",
        "postgres",
        Duration::from_secs(5),
    )
    .unwrap();
    let store = Store::new(transport, "t1", |task: &AgentTask| {
        published.set(published.get() + 1);
        assert_eq!(
            observer
                .borrow_mut()
                .query("SELECT status FROM tasks WHERE id=$1", &[Some(task.id())])
                .unwrap()
                .rows[0][0],
            Some("cancelled".into())
        );
        Err("synthetic broker outage")
    })
    .unwrap();
    assert_eq!(store.list().unwrap().len(), 4);
    assert!(store.get("foreign").unwrap().is_none());
    let resource = store.resolve("own").unwrap();
    assert!(matches!(resource.scope, ResourceScope::Tenant(ref id) if id == "t1"));
    let now = Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap();
    assert_eq!(
        store.cancel_pending("own", &now).unwrap().unwrap().id(),
        "own"
    );
    assert_eq!(
        store.publication_status(),
        PublicationStatus {
            attempted: 1,
            failed: 1
        }
    );
    assert_eq!(observer.borrow_mut().query("SELECT id,status,tenant_id FROM task_runs WHERE task_id='own' ORDER BY id", &[]).unwrap().rows,
        vec![vec![Some("own-history".into()),Some("completed".into()),Some("t1".into())],vec![Some("own-legacy".into()),Some("cancelled".into()),Some("t1".into())],vec![Some("own-queued".into()),Some("cancelled".into()),Some("t1".into())]]);
    for id in ["assigned", "inconsistent"] {
        assert!(matches!(store.cancel_pending(id, &now), Err(StoreError::NotCancelable)));
    }
    assert!(matches!(
        store.cancel_pending("own", &now),
        Err(StoreError::NotCancelable)
    ));
    assert!(store.cancel_pending("foreign", &now).unwrap().is_none());
    // Deferred database errors occur at COMMIT, after UPDATE returned its row.
    assert!(matches!(
        store.cancel_pending("deferred", &now),
        Err(StoreError::OutcomeUnknown)
    ));
    assert_eq!(published.get(), 1);
    assert_eq!(observer.borrow_mut().query("SELECT status FROM task_runs WHERE id='deferred-queued'", &[]).unwrap().rows, vec![vec![Some("queued".into())]]);
    assert_eq!(
        observer
            .borrow_mut()
            .query("SELECT status FROM tasks WHERE id='deferred'", &[])
            .unwrap()
            .rows[0][0],
        Some("pending".into())
    );
    assert!(
        matches!(store.get("assigned"), Err(StoreError::Unavailable)),
        "failed connection must not reconnect implicitly"
    );
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; isolated Unix socket database"]
fn native_migrations_initialize_skip_and_rollback_failed_batches() {
    use codetether_api::{
        migrations::{self, Migration},
        postgres::migrations::Database as Migrator,
    };
    let db = Database::start();
    let connect = || {
        Migrator::connect(
            &db.dir.join(".s.PGSQL.5432"),
            "postgres",
            "postgres",
            Duration::from_secs(30),
        )
        .unwrap()
    };
    let plans = migrations::discover(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations"),
    )
    .unwrap();
    assert!(!plans.is_empty());
    let first = migrations::run(connect(), &plans).unwrap();
    assert_eq!(first.applied.len(), plans.len());
    let second = migrations::run(connect(), &plans).unwrap();
    assert!(second.applied.is_empty());
    assert_eq!(second.skipped.len(), plans.len());

    let failure = Migration {
        name: "999_native_failure".into(),
        sql: "CREATE TABLE native_rollback(id integer); INSERT INTO native_rollback VALUES (1); SELECT 1/0;".into(),
    };
    assert_eq!(
        migrations::run(connect(), &[failure]),
        Err(migrations::Error::MigrationFailed)
    );
    let mut probe = db.connect();
    assert_eq!(
        probe
            .query("SELECT to_regclass('native_rollback')::text", &[])
            .unwrap()
            .rows,
        vec![vec![None]]
    );
    assert_eq!(probe.query("SELECT count(*)::text FROM schema_migrations WHERE migration_name = '999_native_failure'", &[]).unwrap().rows, vec![vec![Some("0".into())]]);
    // A new connection can acquire the lock after both success and failure.
    assert_eq!(
        probe
            .query("SELECT pg_try_advisory_lock(1129268293, 1)::text", &[])
            .unwrap()
            .rows,
        vec![vec![Some("true".into())]]
    );
    probe
        .query("SELECT pg_advisory_unlock(1129268293, 1)", &[])
        .unwrap();

    let quoted = Migration {
        name: "998_native_quoted';--".into(),
        sql: "CREATE TABLE native_quoted(id integer); DO $body$ BEGIN INSERT INTO native_quoted VALUES (1); INSERT INTO native_quoted VALUES (2); END $body$; SELECT id FROM native_quoted ORDER BY id;".into(),
    };
    migrations::run(connect(), std::slice::from_ref(&quoted)).unwrap();
    assert_eq!(
        probe
            .query("SELECT count(*)::text FROM native_quoted", &[])
            .unwrap()
            .rows,
        vec![vec![Some("2".into())]]
    );
    assert_eq!(
        probe
            .query(
                "SELECT migration_name FROM schema_migrations WHERE migration_name=$1",
                &[Some(&quoted.name)]
            )
            .unwrap()
            .rows,
        vec![vec![Some(quoted.name)]]
    );
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; isolated Unix socket database"]
fn executable_migrates_before_listening_and_aborts_on_migration_failure() {
    use std::{
        io::{BufRead, BufReader},
        net::TcpStream,
        process::Child,
    };
    struct Process(Child);
    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let db = Database::start();
    let scripts = db.dir.join("migrations");
    fs::create_dir(&scripts).unwrap();
    fs::write(
        scripts.join("001_native.sql"),
        "CREATE TABLE binary_migration(id integer); INSERT INTO binary_migration VALUES (1);",
    )
    .unwrap();
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codetether-api"));
        configure_application(&mut command, &db.dir);
        command
            .arg("--postgres-socket")
            .arg(db.dir.join(".s.PGSQL.5432"))
            .args([
                "--postgres-user",
                "postgres",
                "--postgres-database",
                "postgres",
                "--migrations",
            ])
            .arg(&scripts)
            .args(["--listen", "127.0.0.1:0"]);
        command
    };
    let mut child = Process(command().stderr(Stdio::piped()).spawn().unwrap());
    let mut log = BufReader::new(child.0.stderr.take().unwrap());
    let mut line = String::new();
    log.read_line(&mut line).unwrap();
    assert_eq!(
        line.trim(),
        "Database migrations complete: 1 applied, 0 skipped"
    );
    line.clear();
    log.read_line(&mut line).unwrap();
    let address = line
        .strip_prefix("Rust API listening on http://")
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    client
        .write_all(b"GET /health/ready HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 503 "));
    assert_eq!(
        db.connect()
            .query("SELECT count(*)::text FROM binary_migration", &[])
            .unwrap()
            .rows,
        vec![vec![Some("1".into())]]
    );
    drop(child);
    let repeated = command().arg("--migrate-only").output().unwrap();
    assert!(repeated.status.success());
    let repeated_log = String::from_utf8(repeated.stderr).unwrap();
    assert!(repeated_log.contains("0 applied, 1 skipped"));
    assert!(!repeated_log.contains("listening"));
    fs::write(
        scripts.join("002_failing.sql"),
        "INSERT INTO binary_migration VALUES (2); SELECT 1/0;",
    )
    .unwrap();
    let failed = command().output().unwrap();
    assert!(!failed.status.success());
    let failed_log = String::from_utf8(failed.stderr).unwrap();
    assert!(failed_log.contains("database migration failed: MigrationFailed"));
    assert!(!failed_log.contains("listening"));
    assert_eq!(
        db.connect()
            .query("SELECT count(*)::text FROM binary_migration", &[])
            .unwrap()
            .rows,
        vec![vec![Some("1".into())]]
    );
}

#[test]
#[ignore = "requires Docker, local postgres:16-alpine image and OPA; isolated database and policy server"]
fn native_conversation_reads_and_writes_recheck_tenant_ownership() {
    exercise_runtime_transport(false);
}
#[test]
#[ignore = "requires Docker, local postgres:16-alpine image and OPA; loopback TCP runtime"]
fn native_runtime_over_tcp_rechecks_tenant_ownership() {
    exercise_runtime_transport(true);
}
fn exercise_runtime_transport(tcp: bool) {
    exercise_runtime_authentication(tcp, false);
}
#[test]
#[ignore = "requires Docker, local postgres:16-alpine image and OPA; SCRAM-authenticated runtime"]
fn native_runtime_over_scram_rechecks_tenant_ownership() {
    exercise_runtime_authentication(true, true);
}
fn exercise_runtime_authentication(tcp: bool, scram: bool) {
    use codetether_api::{
        conversations::access::{self, SessionResolver, WorkspaceResolver},
        json::{self, Object, Value},
        policy::{Opa, Rule, access::IdentityVerifier, input::RoleConfig},
        postgres::conversations::Database as Conversations,
        protocol::rpc::tasks::AccessError,
    };
    use std::{net::TcpListener, process::Child};
    struct Process(Child);
    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    // Synthetic verified identity only for this transport/policy integration test.
    struct Identity(Object);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(self.0.clone())
        }
    }
    let Value::Object(user) = json::parse(r#"{"user_id":"test","roles":["admin"],"tenant_id":"t1","auth_source":"keycloak","scopes":[]}"#).unwrap() else { panic!() };
    let identity = Identity(user);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let mut policy = Process(
        Command::new("opa")
            .args([
                "run",
                "--server",
                "--addr",
                &address.to_string(),
                "--log-level",
                "error",
            ])
            .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let opa = Opa::new(address).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while opa.evaluate(Rule::Access, &Object::new()).is_err() {
        assert!(policy.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut db = Database::start_transport(tcp);
    if scram { db.enable_scram(); }
    let mut setup = db.connect();
    let migration_plan = codetether_api::migrations::discover(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations"),
    )
    .unwrap();
    let migrator = codetether_api::postgres::migrations::Database::connect(
        &db.dir.join(".s.PGSQL.5432"),
        "postgres",
        "postgres",
        Duration::from_secs(30),
    )
    .unwrap();
    codetether_api::migrations::run(migrator, &migration_plan).unwrap();
    setup.batch("INSERT INTO tenants(id,realm_name) VALUES ('t1','r1'),('t2','r2');
        INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('w1','one','/one','t1'),('w2','two','/two','t2');
        INSERT INTO sessions(id,workspace_id,tenant_id) VALUES ('s1','w1','t1'),('foreign','w2','t2'),('conflicting','w1','t2'),('legacy','w1',NULL);
        INSERT INTO session_messages(id,session_id,role,content,created_at) VALUES ('m2','s1','assistant','second','2026-01-02'),('m1','s1','user','first','2026-01-01'),('secret','foreign','user','private','2026-01-01');").unwrap();
    let mut store = Conversations::connect(
        &db.dir.join(".s.PGSQL.5432"),
        "postgres",
        "postgres",
        Duration::from_secs(5),
    )
    .unwrap();
    {
        let read = |method: &str, path: &str| {
            let wire = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n\r\n");
            let request =
                codetether_api::http::read_request(&mut std::io::Cursor::new(wire)).unwrap();
            codetether_api::postgres::conversation_http::read(
                &request,
                &identity,
                &opa,
                &RoleConfig::default(),
                &store,
            )
        };
        for (method, path, status) in [
            ("GET", "/v1/agent/workspaces/w1/sessions", 200),
            ("GET", "/v1/agent/codebases/w1/sessions/s1", 200),
            (
                "GET",
                "/v1/agent/workspaces/w1/sessions/s1/messages?limit=1",
                200,
            ),
            ("GET", "/v1/agent/workspaces/w2/sessions", 403),
            ("GET", "/v1/agent/workspaces/w1/sessions/foreign", 404),
            (
                "GET",
                "/v1/agent/workspaces/w1/sessions/missing/messages",
                404,
            ),
            ("POST", "/v1/agent/workspaces/w1/sessions/s1/messages", 405),
            (
                "GET",
                "/v1/agent/workspaces/w1/sessions/s1/messages?limit=5000",
                422,
            ),
        ] {
            let response = read(method, path).unwrap();
            assert_eq!(response.status, status, "{path}");
            assert!(
                response
                    .headers
                    .iter()
                    .any(|(name, value)| name == "Cache-Control" && value == "no-store")
            );
            let body = String::from_utf8(response.body).unwrap();
            assert!(!body.contains("private"));
            if path.ends_with("messages?limit=1") {
                assert!(body.contains("first"));
                assert!(!body.contains("second"));
            }
        }
        assert!(read("GET", "/health/live").is_none());
        struct Rejected;
        impl IdentityVerifier for Rejected {
            fn verify(&self) -> Result<Object, AccessError> {
                Err(AccessError::Unauthenticated)
            }
        }
        let request = codetether_api::http::read_request(&mut std::io::Cursor::new(
            "GET /v1/agent/workspaces/w1/sessions HTTP/1.1\r\nHost: localhost\r\n\r\n",
        ))
        .unwrap();
        assert_eq!(
            codetether_api::postgres::conversation_http::read(
                &request,
                &Rejected,
                &opa,
                &RoleConfig::default(),
                &store
            )
            .unwrap()
            .status,
            401
        );
    }
    assert!(store.resolve("missing").unwrap().is_none());
    assert_eq!(
        store.resolve("w1").unwrap().unwrap().tenant_id.as_deref(),
        Some("t1")
    );
    for id in ["foreign", "conflicting", "missing", "s1' OR true --"] {
        assert!(store.resolve_session("t1", "w1", id).unwrap().is_none());
    }
    let workspace =
        access::authorize_history_workspace("w1", &identity, &store, &opa, &RoleConfig::default())
            .unwrap();
    assert!(matches!(
        access::authorize_history_workspace("w2", &identity, &store, &opa, &RoleConfig::default()),
        Err(access::Error::Forbidden)
    ));
    let session = workspace.bind_session("s1", &store).unwrap();
    let legacy = workspace.bind_session("legacy", &store).unwrap();
    assert!(store.history(&legacy, 100).unwrap().is_empty());
    let history = store.history(&session, 1).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["content"], Value::String("first".into()));
    assert_eq!(store.history(&session, 100).unwrap().len(), 2);
    let listing = store.sessions(&workspace, 100).unwrap();
    let Value::Object(listing) = listing else {
        panic!()
    };
    let Value::Array(sessions) = &listing["sessions"] else {
        panic!()
    };
    assert_eq!(sessions.len(), 2);
    assert!(sessions.iter().all(|value| matches!(value, Value::Object(row) if row["id"] == Value::String("s1".into()) || row["id"] == Value::String("legacy".into()))));
    assert!(
        matches!(store.details(&session).unwrap(), Value::Object(row) if matches!(&row["sessions"], Value::Array(rows) if rows.len() == 1))
    );
    use codetether_api::{
        conversations::{message_write, session_write},
        timestamp::Timestamp,
    };
    let writable =
        access::authorize_workspace("w1", &identity, &store, &opa, &RoleConfig::default()).unwrap();
    let now = Timestamp::from_value(&Value::String("2026-01-03T00:00:00Z".into())).unwrap();
    setup
        .query(
            "UPDATE workspaces SET path=$1 WHERE id='w1'",
            &[Some(db.dir.to_str().unwrap())],
        )
        .unwrap();
    let launch_workspace =
        access::authorize_workspace("w1", &identity, &store, &opa, &RoleConfig::default()).unwrap();
    let read_workspace =
        access::authorize_history_workspace("w1", &identity, &store, &opa, &RoleConfig::default())
            .unwrap();
    {
        use codetether_api::postgres::agent_start::{Database as Starter, Error as StartError};
        let connect = || {
            Starter::connect(
                &db.dir.join(".s.PGSQL.5432"),
                "postgres",
                "postgres",
                Duration::from_secs(5),
            )
            .unwrap()
        };
        setup.query("INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('start-other','other',$1,'t1')", &[Some(db.dir.to_str().unwrap())]).unwrap();
        let other = access::authorize_workspace(
            "start-other",
            &identity,
            &store,
            &opa,
            &RoleConfig::default(),
        )
        .unwrap();
        assert!(matches!(
            connect().reserve(&read_workspace, 19456),
            Err(StartError::Forbidden)
        ));
        let reservation = connect().reserve(&launch_workspace, 19456).unwrap();
        assert_eq!(reservation.port(), 19456);
        assert!(matches!(
            connect().reserve(&launch_workspace, 19457),
            Err(StartError::Busy)
        ));
        assert!(matches!(
            connect().reserve(&other, 19456),
            Err(StartError::Busy)
        ));
        drop(reservation);
        assert_eq!(
            setup
                .query("SELECT agent_port::text FROM workspaces WHERE id='w1'", &[])
                .unwrap()
                .rows,
            vec![vec![None]]
        );
        // Closing the abandoned connection releases its locks when PostgreSQL
        // processes EOF, which need not precede the next connection's query.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let released = loop {
            match connect().reserve(&launch_workspace, 19456) {
                Ok(reservation) => break reservation,
                Err(StartError::Busy) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("abandoned reservation did not release: {error:?}"),
            }
        };
        released.publish().unwrap();
        assert_eq!(
            setup
                .query(
                    "SELECT agent_port::text, status FROM workspaces WHERE id='w1'",
                    &[]
                )
                .unwrap()
                .rows,
            vec![vec![Some("19456".into()), Some("running".into())]]
        );
        assert!(matches!(
            connect().reserve(&launch_workspace, 19457),
            Err(StartError::AlreadyRunning)
        ));
        assert!(matches!(
            connect().reserve(&other, 19456),
            Err(StartError::Busy)
        ));
        setup
            .query(
                "UPDATE workspaces SET agent_port=NULL, status='active' WHERE id='w1'",
                &[],
            )
            .unwrap();
        setup
            .query("DELETE FROM workspaces WHERE id='start-other'", &[])
            .unwrap();
    }
    exercise_agent_process(&launch_workspace, &read_workspace, &db.dir);
    {
        use codetether_api::{
            http::Request,
            postgres::{agent_runtime, conversation_http::ResumeEndpoint},
            routing::Config,
            workers::ConnectedRegistry,
        };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let credential=db.dir.join("local-agent-token");std::fs::write(&credential,"synthetic-process-token\n").unwrap();
        let config_file=db.dir.join("local-agent-config.json");
        let mut settings=Object::from([
            ("executable".into(),Value::String(db.dir.join("agent-fixture").to_str().unwrap().into())),
            ("bearer_file".into(),Value::String(credential.to_str().unwrap().into())),
            ("environment".into(),Value::Object(Object::from([("EXPECTED_DIRECTORY".into(),Value::String(db.dir.to_str().unwrap().into())),("FIXTURE_MODE".into(),Value::String("serve".into()))]))),
            ("first_port".into(),Value::from(port as u64)),("last_port".into(),Value::from(port as u64)),("startup_timeout_seconds".into(),Value::from(3_u64))
        ]);
        std::fs::write(&config_file,codetether_api::json::encode(&Value::Object(settings.clone()))).unwrap();
        let configured=codetether_api::postgres::agent_runtime_config::Settings::load(&config_file).unwrap();
        settings.insert("first_port".into(),Value::from(u64::MAX));
        std::fs::write(&config_file,codetether_api::json::encode(&Value::Object(settings))).unwrap();
        assert!(codetether_api::postgres::agent_runtime_config::Settings::load(&config_file).is_err());
        let database=codetether_api::postgres::usage::Config {password:db.password(),endpoint:db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(60)};
        let runtime=agent_runtime::Runtime::new(configured.into_config(database.clone())).unwrap();
        let reads = Conversations::connect(
            &db.dir.join(".s.PGSQL.5432"),
            "postgres",
            "postgres",
            Duration::from_secs(5),
        )
        .unwrap();
        let workers = ConnectedRegistry::new(1, 1).unwrap();
        let roles = RoleConfig::default();
        let routing = Config::default();
        let mut endpoint = ResumeEndpoint {
            identity: &identity,
            opa: &opa,
            roles: &roles,
            reads: &reads,
            writes: &mut store,
            workers: &workers,
            routing: &routing,
            local_bearer: None,
            local_runtime: Some(&runtime),
        };
        let request = Request {
            method: "POST".into(),
            target: "/v1/agent/workspaces/w1/sessions/s1/resume".into(),
            headers: vec![],
            trailers: vec![],
            body: br#"{"prompt":"Autostart and continue"}"#.to_vec(),
        };
        setup.batch("INSERT INTO knative_cleanup_operations(tenant_id,workspace_id,session_id,operation_key,namespace,service_uid,trigger_uid) VALUES('t1','w1','s1','interactive-block','workers','service-uid','trigger-uid')").unwrap();
        assert_eq!(endpoint.handle(&request,&now).unwrap().status,409);
        assert_eq!(setup.query("SELECT count(*)::text FROM interactive_session_operations WHERE workspace_id='w1'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
        setup.batch("DELETE FROM knative_cleanup_operations WHERE operation_key='interactive-block'").unwrap();
        assert_eq!(endpoint.handle(&request, &now).unwrap().status, 200);
        let before = setup.query("SELECT agent_port::text, agent_generation::text, session_id FROM workspaces WHERE id='w1'", &[]).unwrap().rows;
        assert_eq!(before[0][0], Some(port.to_string()));
        assert!(before[0][1].is_some());
        assert_eq!(before[0][2].as_deref(), Some("s1"));
        assert_eq!(endpoint.handle(&request, &now).unwrap().status, 200);
        assert_eq!(setup.query("SELECT agent_port::text, agent_generation::text, session_id FROM workspaces WHERE id='w1'", &[]).unwrap().rows, before, "existing agent must not be relaunched");
        let mut followup=Request{method:"POST".into(),target:"/v1/agent/workspaces/w1/message".into(),headers:vec![codetether_api::http::Header{name:"content-type".into(),value:b"application/json".to_vec()}],body:br#"{"message":"Native followup"}"#.to_vec(),trailers:vec![]};
        let sent=codetether_api::postgres::workspace_message::handle(&followup,&mut endpoint,&database,&now);assert_eq!(sent.status,200,"{}",String::from_utf8_lossy(&sent.body));
        assert_eq!(setup.query("SELECT count(*)::text FROM session_messages WHERE session_id='s1' AND content='Native followup'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
        followup.body=br#"{"message":" "}"#.to_vec();assert_eq!(codetether_api::postgres::workspace_message::handle(&followup,&mut endpoint,&database,&now).status,422);
        followup.body=br#"{"message":"Must not send"}"#.to_vec();
        setup.batch("UPDATE workspaces SET session_id='foreign' WHERE id='w1'").unwrap();assert_eq!(codetether_api::postgres::workspace_message::handle(&followup,&mut endpoint,&database,&now).status,409);
        setup.batch("UPDATE workspaces SET session_id='s1' WHERE id='w1'").unwrap();
        let stop=|request:&Request|codetether_api::postgres::agent_stop::handle(request,&identity,codetether_api::postgres::loop_http::Services{database:&database,opa:&opa,roles:&roles},Some(&runtime));
        let mut stop_request=Request{method:"GET".into(),target:"/v1/agent/workspaces/w1/stop".into(),headers:vec![],body:vec![],trailers:vec![]};
        assert_eq!(stop(&stop_request).status,405);
        stop_request.method="POST".into();stop_request.target="/v1/agent/workspaces/w2/stop".into();
        assert_eq!(stop(&stop_request).status,403);
        assert_eq!(setup.query("SELECT agent_port::text FROM workspaces WHERE id='w1'",&[]).unwrap().rows,vec![vec![Some(port.to_string())]]);
        stop_request.target="/v1/agent/workspaces/w1/stop".into();let stopped=stop(&stop_request);assert_eq!(stopped.status,200);assert!(String::from_utf8(stopped.body).unwrap().contains("\"success\":true"));
        let repeated=stop(&stop_request);assert_eq!(repeated.status,200);assert!(String::from_utf8(repeated.body).unwrap().contains("\"process_stopped\":false"));
        assert_eq!(endpoint.handle(&request,&now).unwrap().status,200);
        stop_request.target="/v1/agent/workspaces/w2/interrupt".into();assert_eq!(stop(&stop_request).status,403);
        let blocked=db.dir.join("prompt-blocked");
        let pending=std::thread::spawn(move || {
            codetether_api::http::client::LocalClient::new(([127,0,0,1],port).into(),Duration::from_secs(10)).unwrap().with_bearer("synthetic-process-token").unwrap().post_json("/api/session/s1/prompt",br#"{"message":"Block until interrupted"}"#)
        });
        let deadline=std::time::Instant::now()+Duration::from_secs(5);
        while !blocked.exists(){assert!(std::time::Instant::now()<deadline,"prompt did not start");std::thread::sleep(Duration::from_millis(10));}
        stop_request.target="/v1/agent/workspaces/w1/interrupt".into();let interrupted=stop(&stop_request);assert_eq!(interrupted.status,200);assert!(String::from_utf8(interrupted.body).unwrap().contains("owned_process_termination"));
        assert!(pending.join().unwrap().is_err(),"interrupt must release the in-flight prompt connection");
        assert_eq!(stop(&stop_request).status,501);
        assert_eq!(setup.query("SELECT count(*)::text FROM session_messages WHERE session_id='s1' AND content='Native followup'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);


        assert_eq!(
            setup
                .query("SELECT agent_port::text FROM workspaces WHERE id='w1'", &[])
                .unwrap()
                .rows,
            vec![vec![None]]
        );
    }
    setup
        .query("UPDATE workspaces SET path='/one' WHERE id='w1'", &[])
        .unwrap();
    let created = Object::from([
        ("id".into(), Value::String("native-session".into())),
        ("title".into(), Value::String("Native session".into())),
    ]);
    session_write::prepare(&writable, &created, &now)
        .unwrap()
        .commit(&mut store)
        .unwrap();
    let created_binding = writable.bind_session("native-session", &store).unwrap();
    let message = Object::from([
        ("id".into(), Value::String("native-message".into())),
        ("session_id".into(), Value::String("native-session".into())),
        ("role".into(), Value::String("user".into())),
        (
            "content".into(),
            Value::String("Quoted '; SELECT secret; -- 世界".into()),
        ),
        ("cost".into(), Value::from(2_i64)),
    ]);
    let confirmed = message_write::prepare(&created_binding, &message, &now)
        .unwrap()
        .commit(&mut store, || {
            assert_eq!(
                setup
                    .query(
                        "SELECT content FROM session_messages WHERE id='native-message'",
                        &[]
                    )
                    .unwrap()
                    .rows,
                vec![vec![Some("Quoted '; SELECT secret; -- 世界".into())]]
            );
            Err("synthetic cache failure")
        })
        .unwrap();
    assert_eq!(confirmed.publication, Err("synthetic cache failure"));
    assert_eq!(store.history(&created_binding, 10).unwrap().len(), 1);
    // Global message IDs cannot be used to overwrite another session's content.
    let mut collision = message.clone();
    collision.insert("id".into(), Value::String("secret".into()));
    assert!(matches!(
        message_write::prepare(&created_binding, &collision, &now)
            .unwrap()
            .commit(&mut store, || -> Result<(), ()> {
                panic!("denied write published")
            }),
        Err(message_write::CommitError::Denied)
    ));
    // A deferred database failure during COMMIT never publishes or retries.
    setup.batch("CREATE FUNCTION reject_native_message() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id = 'deferred-message' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_native_message AFTER INSERT ON session_messages DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_native_message();").unwrap();
    let mut failed_store = Conversations::connect(
        &db.dir.join(".s.PGSQL.5432"),
        "postgres",
        "postgres",
        Duration::from_secs(5),
    )
    .unwrap();
    let mut deferred = message.clone();
    deferred.insert("id".into(), Value::String("deferred-message".into()));
    assert!(matches!(
        message_write::prepare(&created_binding, &deferred, &now)
            .unwrap()
            .commit(&mut failed_store, || -> Result<(), ()> {
                panic!("failed commit published")
            }),
        Err(message_write::CommitError::OutcomeUnknown)
    ));
    assert!(matches!(
        failed_store.history(&created_binding, 1),
        Err(access::Error::Unavailable)
    ));
    assert_eq!(
        setup
            .query(
                "SELECT count(*)::text FROM session_messages WHERE id='deferred-message'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    // Exercise worker-specific SQL with the same native transaction adapter.
    setup.batch("INSERT INTO workers(worker_id,name,tenant_id) VALUES ('worker-one','one','t1'),('worker-two','two','t1'); UPDATE workspaces SET worker_id='worker-one' WHERE id='w1';").unwrap();
    let mut worker_session = session_write::prepare(&writable, &created, &now)
        .unwrap()
        .parameters()
        .to_vec();
    worker_session.push(Value::String("worker-one".into()));
    assert_eq!(
        session_write::Database::commit_session(
            &mut store,
            session_write::WORKER_SQL,
            &worker_session
        )
        .unwrap(),
        vec!["native-session"]
    );
    let mut worker_message = message_write::prepare(&created_binding, &message, &now)
        .unwrap()
        .parameters()
        .to_vec();
    worker_message.push(Value::String("worker-one".into()));
    assert_eq!(
        message_write::Database::commit_message(
            &mut store,
            message_write::WORKER_UPSERT_SQL,
            &worker_message
        )
        .unwrap(),
        vec!["native-message"]
    );
    setup
        .query(
            "UPDATE workspaces SET worker_id='worker-two' WHERE id='w1'",
            &[],
        )
        .unwrap();
    assert!(
        session_write::Database::commit_session(
            &mut store,
            session_write::WORKER_SQL,
            &worker_session
        )
        .unwrap()
        .is_empty()
    );
    assert!(
        message_write::Database::commit_message(
            &mut store,
            message_write::WORKER_UPSERT_SQL,
            &worker_message
        )
        .unwrap()
        .is_empty()
    );
    exercise_native_resume(&created_binding, &mut store, &mut setup, &now, &db);
    {
        use codetether_api::{
            conversations::worker_sync,
            http::Request,
            postgres::{conversation_http::SyncEndpoint, usage},
        };
        struct Worker;
        impl worker_sync::IdentityVerifier for Worker {
            fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
                Ok(worker_sync::WorkerIdentity {
                    id: "worker-two".into(),
                    tenant: "t1".into(),
                })
            }
        }
        let reads = Conversations::connect(
            &db.dir.join(".s.PGSQL.5432"),
            "postgres",
            "postgres",
            Duration::from_secs(5),
        )
        .unwrap();
        let usage = usage::Config {
            password: db.password(), endpoint: db.endpoint(),
            user: "postgres".into(),
            database: "postgres".into(),
            timeout: Duration::from_secs(5),
        };
        let roles = RoleConfig::default();
        let mut endpoint = SyncEndpoint {
            identity: &identity,
            worker_identity: &Worker,
            opa: &opa,
            roles: &roles,
            reads: &reads,
            writes: &mut store,
            usage: &usage,
        };
        let mut request = Request { method: "POST".into(), target: "/v1/agent/workspaces/w1/sessions/sync".into(), headers: vec![], trailers: vec![], body: br#"{"worker_id":"worker-two","sessions":[{"id":"native-http-sync","title":"Worker snapshot","directory":"/one"}]}"#.to_vec() };
        let response = endpoint.handle(&request, &now).unwrap();
        assert_eq!(
            response.status,
            200,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        assert!(
            response
                .headers
                .contains(&("Cache-Control".into(), "no-store".into()))
        );
        request.body = br#"{"worker_id":"worker-two","sessions":[{"id":"native-http-sync","title":"Updated snapshot","directory":"/changed","summary":{"completed":true}}]}"#.to_vec();
        for _ in 0..2 {
            assert_eq!(endpoint.handle(&request,&now).unwrap().status,200);
        }
        assert_eq!(setup.query("SELECT title,directory,summary->>'completed' FROM sessions WHERE id='native-http-sync'",&[]).unwrap().rows,vec![vec![Some("Updated snapshot".into()),Some("/one".into()),Some("true".into())]]);
        request.body = br#"{"worker_id":"worker-one","sessions":[{"id":"forged-session-sync","title":"denied"}]}"#.to_vec();
        assert_eq!(endpoint.handle(&request,&now).unwrap().status,403);
        assert_eq!(setup.query("SELECT count(*)::text FROM sessions WHERE id='forged-session-sync'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
        setup.batch("INSERT INTO sessions(id,workspace_id,tenant_id,title) VALUES ('foreign-session-sync','w2','t2','Original')").unwrap();
        request.body = br#"{"worker_id":"worker-two","sessions":[{"id":"foreign-session-sync","title":"Overwrite"}]}"#.to_vec();
        assert_eq!(endpoint.handle(&request,&now).unwrap().status,403);
        assert_eq!(setup.query("SELECT title,tenant_id FROM sessions WHERE id='foreign-session-sync'",&[]).unwrap().rows,vec![vec![Some("Original".into()),Some("t2".into())]]);
        setup.batch("DELETE FROM sessions WHERE id='foreign-session-sync'").unwrap();
        request.target = "/v1/agent/workspaces/w1/sessions/native-http-sync/messages/sync".into();
        request.body = br#"{"worker_id":"worker-two","messages":[{"id":"native-http-message","role":"user","content":"Synced over HTTP"}]}"#.to_vec();
        assert_eq!(endpoint.handle(&request, &now).unwrap().status, 200);
        setup.batch("INSERT INTO model_pricing(provider,model,input_cost_per_m,output_cost_per_m) VALUES ('sync-fixture','model',10,20); UPDATE tenants SET billing_model='prepaid',token_balance_micro_cents=1000000 WHERE id='t1'").unwrap();
        request.body = br#"{"worker_id":"worker-two","messages":[{"id":"native-http-billed","role":"assistant","content":"Billed once","model":"sync-fixture/model","tokens":{"input":100,"output":50}}]}"#.to_vec();
        for _ in 0..2 {
            let response = endpoint.handle(&request,&now).unwrap();
            assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
            assert!(!response.headers.iter().any(|(k,_)|k=="X-CodeTether-Usage-Errors"));
        }
        assert_eq!(setup.query("SELECT count(*)::text,SUM(cost_micro_cents)::text FROM token_usage WHERE message_id='native-http-billed'",&[]).unwrap().rows,vec![vec![Some("1".into()),Some("2000".into())]]);
        assert_eq!(setup.query("SELECT token_balance_micro_cents::text FROM tenants WHERE id='t1'",&[]).unwrap().rows,vec![vec![Some("998000".into())]]);
        setup.batch("DELETE FROM token_usage WHERE message_id='native-http-billed'; DELETE FROM model_pricing WHERE provider='sync-fixture'; UPDATE tenants SET billing_model='subscription',token_balance_micro_cents=0 WHERE id='t1'").unwrap();
        let unavailable_usage = usage::Config {
            password: db.password(), endpoint: codetether_api::postgres::usage::Endpoint::Unix(db.dir.join("missing-socket")),
            user: "postgres".into(),
            database: "postgres".into(),
            timeout: Duration::from_secs(1),
        };
        endpoint.usage = &unavailable_usage;
        request.body = br#"{"worker_id":"worker-two","messages":[{"id":"native-http-usage-failed","role":"assistant","content":"Saved despite billing outage","model":"test/model","tokens":{"input":10}}]}"#.to_vec();
        let response = endpoint.handle(&request, &now).unwrap();
        assert_eq!(response.status, 200);
        assert!(
            response
                .headers
                .contains(&("X-CodeTether-Usage-Errors".into(), "1".into()))
        );
        assert_eq!(setup.query("SELECT count(*)::text FROM session_messages WHERE id='native-http-usage-failed'", &[]).unwrap().rows, vec![vec![Some("1".into())]]);
        request.body = br#"{"worker_id":"worker-one","messages":[{"id":"forged-http-message","role":"user","content":"denied"}]}"#.to_vec();
        assert_eq!(endpoint.handle(&request, &now).unwrap().status, 403);
        setup
            .query(
                "UPDATE workspaces SET worker_id='worker-one' WHERE id='w1'",
                &[],
            )
            .unwrap();
        assert_eq!(endpoint.handle(&request, &now).unwrap().status, 403);
        setup
            .query(
                "UPDATE workspaces SET worker_id='worker-two' WHERE id='w1'",
                &[],
            )
            .unwrap();
        assert_eq!(setup.query("SELECT id FROM session_messages WHERE id IN ('native-http-message','forged-http-message')", &[]).unwrap().rows, vec![vec![Some("native-http-message".into())]]);
    }
    exercise_conversation_runtime(&db, identity.0.clone(), address, &now);
    exercise_native_execution_http(&db, identity.0.clone(), address, &now);
    exercise_native_tenant_lookup(&db, &identity.0);
    exercise_worker_registration(&db, &now);
    exercise_worker_unregistration(&db, &now);
    exercise_native_claim(&db, &now);
    exercise_timeout_worker(&db);
    setup.batch("INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('create-workspace','Create','/create','t1');").unwrap();
    let create_reads = Conversations::connect(&db.dir.join(".s.PGSQL.5432"), "postgres", "postgres", Duration::from_secs(5)).unwrap();
    let create_binding = access::authorize_workspace("create-workspace", &identity, &create_reads, &opa, &RoleConfig::default()).unwrap();
    let read_binding = access::authorize_history_workspace("create-workspace", &identity, &create_reads, &opa, &RoleConfig::default()).unwrap();
    exercise_task_creation(&db, &create_binding, &read_binding, &now);
    exercise_loop_dispatch(&db, &create_binding, &read_binding, &now);
    exercise_rule_dispatch(&db, &create_binding, &read_binding, &now);
    exercise_rule_scan(&db, &create_binding, &read_binding, &now);
    exercise_loop_worker(&db, create_binding, &now);
    {
        use codetether_api::{
            http::Request,
            postgres::conversation_http::ResumeEndpoint,
            routing::Config,
            workers::{ConnectedRegistry, Registration},
        };
        let reads = Conversations::connect(
            &db.dir.join(".s.PGSQL.5432"),
            "postgres",
            "postgres",
            Duration::from_secs(5),
        )
        .unwrap();
        let registry = ConnectedRegistry::new(3, 8).unwrap();
        let mut streams = Vec::new();
        for (tenant, worker) in [("t1", "worker-two"), ("t1", "worker-one"), ("t2", "other")] {
            let (_, stream) = registry
                .connect(
                    Registration {
                        tenant: tenant.into(),
                        id: worker.into(),
                        agent_name: "native-owned".into(),
                        codebases: vec![],
                        capabilities: vec!["persistent".into()],
                    },
                    &now,
                    None,
                )
                .unwrap();
            streams.push((tenant, worker, stream));
        }
        let mut request = Request {
            method: "POST".into(),
            target: "/v1/agent/workspaces/w1/sessions/native-session/resume".into(),
            headers: vec![],
            trailers: vec![],
            body: br#"{"worker_personality":"native-owned","prompt":"HTTP resume prompt"}"#
                .to_vec(),
        };
        let roles = RoleConfig::default();
        let routing = Config::default();
        let mut endpoint = ResumeEndpoint {
            identity: &identity,
            opa: &opa,
            roles: &roles,
            reads: &reads,
            writes: &mut store,
            workers: &registry,
            routing: &routing,
            local_bearer: Some("synthetic-agent-credential"),
            local_runtime: None,
        };
        request.method = "GET".into();
        assert_eq!(endpoint.handle(&request, &now).unwrap().status, 405);
        request.method = "POST".into();
        let response = endpoint.handle(&request, &now).unwrap();
        assert_eq!(response.status, 200);
        assert!(
            !response
                .headers
                .iter()
                .any(|(name, _)| name == "X-CodeTether-Notification-Errors")
        );
        let Value::Object(body) =
            json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
        else {
            panic!()
        };
        let Value::String(task_id) = &body["task_id"] else {
            panic!()
        };
        assert_eq!(
            setup
                .query("SELECT status FROM tasks WHERE id=$1", &[Some(task_id)])
                .unwrap()
                .rows,
            vec![vec![Some("pending".into())]]
        );
        setup
            .query("UPDATE workspaces SET worker_id=NULL WHERE id='w1'", &[])
            .unwrap();
        assert_eq!(endpoint.handle(&request, &now).unwrap().status, 503);
        let (port, local_agent) = native_local_resume_agent(db.connect());
        setup
            .query(
                "UPDATE workspaces SET agent_port=$1, session_id=NULL WHERE id='w1'",
                &[Some(&port.to_string())],
            )
            .unwrap();
        request.body = br#"{"prompt":"Native local resume prompt","agent":"build"}"#.to_vec();
        endpoint.local_bearer = None;
        assert_eq!(endpoint.handle(&request, &now).unwrap().status, 503);
        endpoint.local_bearer = Some("synthetic-agent-credential");
        let local_response = endpoint.handle(&request, &now).unwrap();
        local_agent.join().unwrap();
        assert_eq!(local_response.status, 200);
        assert_eq!(
            setup
                .query("SELECT session_id FROM workspaces WHERE id='w1'", &[])
                .unwrap()
                .rows,
            vec![vec![Some("native-session".into())]]
        );
        assert!(
            String::from_utf8(local_response.body)
                .unwrap()
                .contains("Local agent completed")
        );
        setup
            .query(
                "UPDATE workspaces SET worker_id='worker-two' WHERE id='w1'",
                &[],
            )
            .unwrap();
        request.target = "/v1/agent/workspaces/w2/sessions/foreign/resume".into();
        assert_eq!(endpoint.handle(&request, &now).unwrap().status, 403);
        for (tenant, worker, stream) in streams {
            registry.remove(tenant, worker).unwrap();
            let output = receive_native_resume_stream(stream);
            if worker == "worker-two" {
                assert!(output.contains("event: task_available"));
                assert!(output.contains(task_id));
                assert!(output.contains("persona_scoping"));
            } else {
                assert!(!output.contains("event: task_available"));
            }
        }
    }
    setup
        .query("UPDATE workspaces SET tenant_id='t2' WHERE id='w1'", &[])
        .unwrap();
    assert_eq!(
        codetether_api::conversations::active_session::activate(&created_binding, &mut store),
        Err(message_write::CommitError::Denied)
    );
    assert_eq!(store.history(&session, 100), Err(access::Error::Forbidden));
    let revoked_request = codetether_api::http::read_request(&mut std::io::Cursor::new(
        "GET /v1/agent/workspaces/w1/sessions/s1/messages HTTP/1.1\r\nHost: localhost\r\n\r\n",
    ))
    .unwrap();
    assert_eq!(
        codetether_api::postgres::conversation_http::read(
            &revoked_request,
            &identity,
            &opa,
            &RoleConfig::default(),
            &store
        )
        .unwrap()
        .status,
        403
    );
    assert_eq!(
        store.sessions(&workspace, 100),
        Err(access::Error::Forbidden)
    );
    assert_eq!(store.details(&session), Err(access::Error::Forbidden));
    assert!(
        store
            .resolve_session("t1", "w1", "legacy")
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        message_write::prepare(&created_binding, &message, &now)
            .unwrap()
            .commit(&mut store, || -> Result<(), ()> {
                panic!("revoked write published")
            }),
        Err(message_write::CommitError::Denied)
    ));
    assert_eq!(
        session_write::prepare(&writable, &created, &now)
            .unwrap()
            .commit(&mut store),
        Err(message_write::CommitError::Denied)
    );
}

fn exercise_native_resume(
    binding: &codetether_api::conversations::access::SessionBinding<'_>,
    database: &mut codetether_api::postgres::conversations::Database,
    probe: &mut Session,
    now: &codetether_api::timestamp::Timestamp,
    fixture: &Database,
) {
    use codetether_api::{
        json::{self, Value},
        workers,
    };
    probe.batch("INSERT INTO worker_profiles(slug,name,tenant_id,is_builtin,allowed_tools,allowed_paths,allowed_namespaces) VALUES
        ('native-owned','owned','t1',false,'[]','[\"/workspace\"]',NULL),
        ('native-foreign','foreign','t2',false,NULL,NULL,NULL),
        ('native-shared','shared',NULL,true,NULL,NULL,NULL),
        ('native-unshared','unshared',NULL,false,NULL,NULL,NULL),
        ('native-foreign-builtin','foreign builtin','t2',true,NULL,NULL,NULL),
        ('native-invalid','invalid','t1',false,'{}',NULL,NULL);").unwrap();
    for slug in [
        "native-foreign",
        "native-unshared",
        "native-foreign-builtin",
        "missing",
        "native-owned' OR true --",
    ] {
        assert!(database.worker_profile("t1", slug).unwrap().is_none());
    }
    assert!(
        database
            .worker_profile("t1", "native-shared")
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        database.worker_profile("t1", "native-invalid"),
        Err(workers::ScopeError::InvalidProfile)
    ));
    let task = json::parse(r#"{"metadata":{"worker_personality":"native-owned"}}"#).unwrap();
    let scoped = workers::scope_task(&task, "t1", |tenant, slug| {
        database.worker_profile(tenant, slug)
    })
    .unwrap();
    let Value::Object(task) = scoped.value() else {
        panic!()
    };
    let Value::Object(metadata) = &task["metadata"] else {
        panic!()
    };
    let Value::Object(scoping) = &metadata["persona_scoping"] else {
        panic!()
    };
    assert_eq!(scoping["allowed_tools"], Value::Array(vec![]));
    assert_eq!(
        scoping["allowed_paths"],
        Value::Array(vec![Value::String("/workspace".into())])
    );
    assert!(!scoping.contains_key("allowed_namespaces"));
    assert!(database.worker_owns("t1", "worker-two", "w1").unwrap());
    assert!(!database.worker_owns("t1", "worker-one", "w1").unwrap());
    assert!(!database.worker_owns("t2", "worker-two", "w1").unwrap());
    use codetether_api::conversations::{
        resume_target::{self, Target},
        worker_sync::AssignmentResolver,
    };
    assert_eq!(
        resume_target::resolve(binding, database),
        Ok(Target::Remote {
            worker_id: "worker-two".into()
        })
    );
    assert_eq!(
        AssignmentResolver::resolve(database, "t1", "w1")
            .unwrap()
            .unwrap()
            .worker,
        "worker-two"
    );
    assert!(
        AssignmentResolver::resolve(database, "t2", "w1")
            .unwrap()
            .is_none()
    );
    assert!(
        AssignmentResolver::resolve(database, "t1", "w1' OR true --")
            .unwrap()
            .is_none()
    );
    probe
        .query("UPDATE workspaces SET path='/changed' WHERE id='w1'", &[])
        .unwrap();
    assert_eq!(
        resume_target::resolve(binding, database),
        Err(resume_target::Error::ChangedWorkspace)
    );
    probe
        .query(
            "UPDATE workspaces SET path='/one', worker_id=NULL, agent_port=9123 WHERE id='w1'",
            &[],
        )
        .unwrap();
    assert_eq!(
        resume_target::resolve(binding, database),
        Ok(Target::Local { port: 9123 })
    );
    assert!(
        AssignmentResolver::resolve(database, "t1", "w1")
            .unwrap()
            .is_none()
    );
    probe
        .query("UPDATE workspaces SET agent_port=0 WHERE id='w1'", &[])
        .unwrap();
    assert_eq!(resume_target::resolve(binding, database), Ok(Target::Start));
    probe
        .query("UPDATE workspaces SET agent_port=NULL WHERE id='w1'", &[])
        .unwrap();
    assert_eq!(resume_target::resolve(binding, database), Ok(Target::Start));
    probe
        .query(
            "UPDATE workspaces SET worker_id='worker-two' WHERE id='w1'",
            &[],
        )
        .unwrap();
    use codetether_api::{
        conversations::{
            self, active_session, message_write::CommitError, resume_remote, resume_task,
        },
        routing::Config,
    };
    let request = || conversations::Resume {
        workspace_id: binding.workspace().id(),
        session_id: binding.id(),
        prompt: Some("Continue this session"),
        agent: "build",
        model: None,
        model_ref: None,
        worker_personality: None,
    };
    let completed = resume_remote::run(binding, request(), &Config::default(), now,
        resume_remote::Services { database, memory: None, redis: None }, |task| {
            let rows = probe.query("SELECT status, tenant_id, metadata->>'resume_session_id' FROM tasks WHERE id=$1", &[Some(task.id())]).unwrap().rows;
            assert_eq!(rows, vec![vec![Some("pending".into()), Some("t1".into()), Some(binding.id().into())]]);
            assert_eq!(probe.query("SELECT count(*)::text FROM session_messages WHERE session_id=$1 AND content='Continue this session'", &[Some(binding.id())]).unwrap().rows, vec![vec![Some("1".into())]]);
            Err("synthetic notification failure")
        }).unwrap();
    assert!(completed.prompt_committed);
    assert_eq!(completed.publication, Err("synthetic notification failure"));
    active_session::activate(binding, database).unwrap();
    assert_eq!(
        probe
            .query(
                "SELECT session_id FROM workspaces WHERE id=$1",
                &[Some(binding.workspace().id())]
            )
            .unwrap()
            .rows,
        vec![vec![Some(binding.id().into())]]
    );
    let mut no_prompt = request();
    no_prompt.prompt = None;
    let plan = conversations::prepare_resume(&Config::default(), no_prompt, None, now).unwrap();
    resume_task::prepare(binding, &plan.task, "fixed-native-resume", now)
        .unwrap()
        .commit(database, |_| Ok::<(), ()>(()))
        .unwrap();
    assert!(matches!(
        resume_task::prepare(binding, &plan.task, "fixed-native-resume", now)
            .unwrap()
            .commit(database, |_| -> Result<(), ()> {
                panic!("duplicate task published")
            }),
        Err(CommitError::Denied)
    ));
    use codetether_api::notifications::{continuation, reply};
    let email_routing=reply::Routing::new("inbound.example.test","task").unwrap();
    let recipient=email_routing.build(binding.id(),Some(binding.workspace().id())).unwrap();
    let mut email_reply=email_routing.prepare(&recipient,"Re: Continue","Yes\n> stale instruction",&std::collections::BTreeMap::new()).unwrap();
    let prepare_email=|reply: &reply::Reply| continuation::prepare(binding,continuation::Delivery {id:"provider-delivery-one",from:"sender@example.test",to:&recipient,reply},&Config::default(),now);
    let created=prepare_email(&email_reply).unwrap().commit(database,|task| {
        let rows=probe.query("SELECT tenant_id, metadata->>'resume_session_id', metadata->>'source', prompt FROM tasks WHERE id=$1",&[Some(task.id())]).unwrap().rows;
        assert_eq!(rows[0][0].as_deref(),Some("t1"));
        assert_eq!(rows[0][1].as_deref(),Some(binding.id()));
        assert_eq!(rows[0][2].as_deref(),Some("email_reply"));
        assert!(rows[0][3].as_deref().unwrap().ends_with("Yes"));
        assert!(!rows[0][3].as_deref().unwrap().contains("stale instruction"));
        Ok::<(),()>(())
    }).unwrap();
    let email_task_id=created.task.id().to_owned();
    assert_eq!(probe.query("SELECT tenant_id,session_id,workspace_id,from_email,to_email,body_text,status FROM inbound_emails WHERE task_id=$1",&[Some(&email_task_id)]).unwrap().rows,vec![vec![Some("t1".into()),Some(binding.id().into()),Some(binding.workspace().id().into()),Some("sender@example.test".into()),Some(recipient.clone()),Some("Yes".into()),Some("processed".into())]]);
    // Retry and changed-content replay cannot enqueue a second task.
    email_reply.text="Changed reply".into();
    assert!(matches!(prepare_email(&email_reply).unwrap().commit(database,|_| -> Result<(),()> {panic!("duplicate email published")}),Err(CommitError::Denied)));
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE id=$1",&[Some(&email_task_id)]).unwrap().rows,vec![vec![Some("1".into())]]);
    // Backfill recovers receipt identity for tasks created before migration 044.
    probe.query("DELETE FROM email_delivery_receipts WHERE task_id=$1",&[Some(&email_task_id)]).unwrap();
    probe.batch(include_str!("../migrations/044_email_delivery_receipts.sql")).unwrap();
    // Receipts outlive task retention and continue blocking the same delivery.
    probe.query("DELETE FROM tasks WHERE id=$1",&[Some(&email_task_id)]).unwrap();
    assert!(matches!(prepare_email(&email_reply).unwrap().commit(database,|_| -> Result<(),()> {panic!("deleted task recreated")}),Err(CommitError::Denied)));
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE id=$1",&[Some(&email_task_id)]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT tenant_id,session_id FROM email_delivery_receipts WHERE task_id=$1",&[Some(&email_task_id)]).unwrap().rows,vec![vec![Some("t1".into()),Some(binding.id().into())]]);
    // Force a task constraint failure after receipt insertion; neither may survive.
    probe.query("ALTER TABLE tasks ADD CONSTRAINT test_email_reject CHECK (title <> 'reject-email')",&[]).unwrap();
    let mut failing=fixture.connect();
    failing.query("BEGIN",&[]).unwrap();
    assert!(failing.query(continuation::SQL,&[Some("email-rollback"),Some(binding.id()),Some(binding.workspace().id()),Some("t1"),Some("reject-email"),Some("reply"),Some("build"),Some("0"),Some("{}"),Some("2026-11-22T00:00:00Z"),Some(r#"{"from":"sender@example.test","to":"task+s+w@inbound.example.test","subject":"test","text":"reply"}"#)]).is_err());
    drop(failing); // Native transport closes on an error, rolling back the transaction.
    assert_eq!(probe.query("SELECT count(*)::text FROM email_delivery_receipts WHERE task_id='email-rollback'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.query("ALTER TABLE tasks DROP CONSTRAINT test_email_reject",&[]).unwrap();
    // An audit insertion failure also rolls back the already-inserted task and receipt.
    probe.query("ALTER TABLE inbound_emails ADD CONSTRAINT test_audit_reject CHECK (subject <> 'reject-audit')",&[]).unwrap();
    let mut failing=fixture.connect();
    failing.query("BEGIN",&[]).unwrap();
    assert!(failing.query(continuation::SQL,&[Some("email-audit-rollback"),Some(binding.id()),Some(binding.workspace().id()),Some("t1"),Some("valid-task"),Some("reply"),Some("build"),Some("0"),Some("{}"),Some("2026-11-22T00:00:00Z"),Some(r#"{"from":"sender@example.test","to":"task+s+w@inbound.example.test","subject":"reject-audit","text":"reply"}"#)]).is_err());
    drop(failing);
    assert_eq!(probe.query("SELECT (SELECT count(*) FROM tasks WHERE id='email-audit-rollback')::text,(SELECT count(*) FROM email_delivery_receipts WHERE task_id='email-audit-rollback')::text",&[]).unwrap().rows,vec![vec![Some("0".into()),Some("0".into())]]);
    probe.query("ALTER TABLE inbound_emails DROP CONSTRAINT test_audit_reject",&[]).unwrap();

    email_reply.target.session="foreign-session".into();
    assert!(matches!(prepare_email(&email_reply),Err(continuation::Error::WrongScope)));
    email_reply.target.session=binding.id().into();
    email_reply.target.workspace=Some("foreign-workspace".into());
    assert!(matches!(prepare_email(&email_reply),Err(continuation::Error::WrongScope)));
    email_reply.target.workspace=Some(binding.workspace().id().into());
    let email_after_transfer=continuation::prepare(binding,continuation::Delivery {id:"provider-delivery-two",from:"sender@example.test",to:&recipient,reply:&email_reply},&Config::default(),now).unwrap();
    probe
        .query(
            "UPDATE workers SET tenant_id='t2' WHERE worker_id='worker-two'",
            &[],
        )
        .unwrap();
    assert!(matches!(email_after_transfer.commit(database,|_| -> Result<(),()> {panic!("transferred email published")}),Err(CommitError::Denied)));
    assert_eq!(
        resume_target::resolve(binding, database),
        Err(resume_target::Error::WrongScope)
    );
    assert!(
        AssignmentResolver::resolve(database, "t1", "w1")
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        resume_task::prepare(binding, &plan.task, "foreign-worker-resume", now)
            .unwrap()
            .commit(database, |_| -> Result<(), ()> {
                panic!("foreign worker task published")
            }),
        Err(CommitError::Denied)
    ));
    assert_eq!(
        probe
            .query(
                "SELECT count(*)::text FROM tasks WHERE id='foreign-worker-resume'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    probe
        .query(
            "UPDATE workers SET tenant_id='t1' WHERE worker_id='worker-two'",
            &[],
        )
        .unwrap();
}

fn receive_native_resume_stream(stream: codetether_api::http::events::EventStream) -> String {
    use codetether_api::http::{self, Outgoing, ServerConfig};
    use std::{
        net::{TcpListener, TcpStream},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let pending = Mutex::new(Some(stream));
    let server = std::thread::spawn(move || {
        http::serve(listener, ServerConfig::default(), shutdown, move |_| {
            Outgoing::Events(pending.lock().unwrap().take().unwrap())
        })
        .unwrap()
    });
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket
        .write_all(b"GET /events HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut output = String::new();
    let read = socket.read_to_string(&mut output);
    stop.store(true, Ordering::Release);
    server.join().unwrap();
    read.unwrap();
    output
}

fn native_local_resume_agent(mut probe: Session) -> (u16, std::thread::JoinHandle<()>) {
    use std::{io::BufReader, net::TcpListener};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        for path in [
            "/session/native-session/init?directory=%2Fone",
            "/session/native-session/message?directory=%2Fone",
        ] {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "local agent received no request");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let request = codetether_api::http::read_request(&mut BufReader::new(
                socket.try_clone().unwrap(),
            ))
            .unwrap();
            assert_eq!(request.method, "POST");
            assert_eq!(request.target, path);
            assert_eq!(
                request.header_values("authorization").collect::<Vec<_>>(),
                vec![b"Bearer synthetic-agent-credential".as_slice()]
            );
            assert_eq!(
                probe
                    .query("SELECT session_id FROM workspaces WHERE id='w1'", &[])
                    .unwrap()
                    .rows,
                vec![vec![None]]
            );
            assert_eq!(probe.query("SELECT count(*)::text FROM session_messages WHERE session_id='native-session' AND content='Native local resume prompt'", &[]).unwrap().rows, vec![vec![Some("1".into())]]);
            if path.contains("/message?") {
                assert!(
                    String::from_utf8(request.body)
                        .unwrap()
                        .contains("Native local resume prompt")
                );
            }
            let body = r#"{"message":"Local agent completed"}"#;
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (port, server)
}

fn exercise_agent_process(
    workspace: &codetether_api::conversations::access::WorkspaceBinding,
    read_only: &codetether_api::conversations::access::WorkspaceBinding,
    directory: &std::path::Path,
) {
    use codetether_api::conversations::agent_process::{Config, Error};
    use std::{collections::BTreeMap, net::TcpListener};
    let binary = directory.join("agent-fixture");
    let output = Command::new("rustc")
        .args(["--edition=2024", "-o"])
        .arg(&binary)
        .arg(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/local_agent_process.rs"),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reservation.local_addr().unwrap().port();
    let mut config = Config {
        executable: binary,
        port,
        bearer: "synthetic-process-token".into(),
        startup_timeout: Duration::from_secs(3),
        environment: BTreeMap::from([
            (
                "EXPECTED_DIRECTORY".into(),
                directory.to_str().unwrap().into(),
            ),
            ("FIXTURE_MODE".into(), "serve".into()),
        ]),
    };
    assert!(matches!(config.start(read_only), Err(Error::Forbidden)));
    assert!(matches!(config.start(workspace), Err(Error::PortBusy)));
    drop(reservation);
    let mut running = config.start(workspace).unwrap();
    assert_eq!(running.port(), port);
    assert!(running.status().unwrap().is_none());
    running.stop().unwrap();
    assert!(running.status().unwrap().is_some());
    drop(running);
    assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
    config
        .environment
        .insert("FIXTURE_MODE".into(), "exit".into());
    assert!(matches!(config.start(workspace), Err(Error::Exited)));
    config
        .environment
        .insert("FIXTURE_MODE".into(), "timeout".into());
    config.startup_timeout = Duration::from_millis(100);
    assert!(matches!(config.start(workspace), Err(Error::Timeout)));
    config.bearer = "bad\r\nheader".into();
    assert!(matches!(config.start(workspace), Err(Error::InvalidConfig)));
    use codetether_api::postgres::agent_start::{
        Database as Starter, Error as StartError, LaunchError,
    };
    let connect = || {
        Starter::connect(
            &directory.join(".s.PGSQL.5432"),
            "postgres",
            "postgres",
            Duration::from_secs(5),
        )
        .unwrap()
    };
    let mut probe = Session::connect(
        &directory.join(".s.PGSQL.5432"),
        "postgres",
        "postgres",
        Duration::from_secs(5),
    )
    .unwrap();
    config.bearer = "synthetic-process-token".into();
    config.startup_timeout = Duration::from_secs(3);
    config
        .environment
        .insert("FIXTURE_MODE".into(), "serve".into());
    let mut launched = connect()
        .reserve(workspace, port)
        .unwrap()
        .launch(workspace, &config)
        .unwrap();
    assert!(launched.status().unwrap().is_none());
    assert_eq!(
        probe
            .query(
                "SELECT agent_port::text, status FROM workspaces WHERE id=$1",
                &[Some(workspace.id())]
            )
            .unwrap()
            .rows,
        vec![vec![Some(port.to_string()), Some("running".into())]]
    );
    assert!(launched.stop().unwrap());
    assert_eq!(probe.query("SELECT agent_port::text, agent_generation::text, status FROM workspaces WHERE id=$1", &[Some(workspace.id())]).unwrap().rows, vec![vec![None, None, Some("stopped".into())]]);
    assert!(!launched.stop().unwrap());
    let dropped = connect()
        .reserve(workspace, port)
        .unwrap()
        .launch(workspace, &config)
        .unwrap();
    drop(dropped);
    assert_eq!(
        probe
            .query(
                "SELECT agent_port::text FROM workspaces WHERE id=$1",
                &[Some(workspace.id())]
            )
            .unwrap()
            .rows,
        vec![vec![None]]
    );
    let mut replaced = connect()
        .reserve(workspace, port)
        .unwrap()
        .launch(workspace, &config)
        .unwrap();
    probe.query("UPDATE workspaces SET agent_generation='11111111-1111-4111-8111-111111111111'::uuid WHERE id=$1", &[Some(workspace.id())]).unwrap();
    assert!(
        !replaced.stop().unwrap(),
        "a stale owner must not clear a newer generation"
    );
    assert_eq!(probe.query("SELECT agent_port::text, agent_generation::text, status FROM workspaces WHERE id=$1", &[Some(workspace.id())]).unwrap().rows, vec![vec![Some(port.to_string()), Some("11111111-1111-4111-8111-111111111111".into()), Some("running".into())]]);
    probe
        .query(
            "UPDATE workspaces SET agent_port=NULL, status='active' WHERE id=$1",
            &[Some(workspace.id())],
        )
        .unwrap();
    config
        .environment
        .insert("FIXTURE_MODE".into(), "exit".into());
    assert!(matches!(
        connect()
            .reserve(workspace, port)
            .unwrap()
            .launch(workspace, &config),
        Err(LaunchError::Process(Error::Exited))
    ));
    assert_eq!(
        probe
            .query(
                "SELECT agent_port::text FROM workspaces WHERE id=$1",
                &[Some(workspace.id())]
            )
            .unwrap()
            .rows,
        vec![vec![None]]
    );
    config
        .environment
        .insert("FIXTURE_MODE".into(), "serve".into());
    probe.batch("CREATE FUNCTION reject_agent_publication() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.status = 'running' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_agent_publication AFTER UPDATE ON workspaces DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_agent_publication();").unwrap();
    // The failed launch closed its connection; allow PostgreSQL to process EOF
    // and release the abandoned reservation before testing commit failure.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let publication_reservation = loop {
        match connect().reserve(workspace, port) {
            Ok(reservation) => break reservation,
            Err(StartError::Busy) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("failed launch retained its reservation: {error:?}"),
        }
    };
    assert!(matches!(
        publication_reservation.launch(workspace, &config),
        Err(LaunchError::Persistence(StartError::OutcomeUnknown))
    ));
    // The child was stopped on failed publication, and the failed commit left no port.
    assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
    assert_eq!(
        probe
            .query(
                "SELECT agent_port::text FROM workspaces WHERE id=$1",
                &[Some(workspace.id())]
            )
            .unwrap()
            .rows,
        vec![vec![None]]
    );
    probe.batch("DROP TRIGGER reject_agent_publication ON workspaces; DROP FUNCTION reject_agent_publication();").unwrap();
    use codetether_api::postgres::agent_registry::{Error as RegistryError, Registry};
    let registry = std::sync::Arc::new(Registry::default());
    assert_eq!(registry.start(connect(), workspace, &config).unwrap(), port);
    assert_eq!(
        registry.start(connect(), workspace, &config),
        Err(RegistryError::AlreadyRunning)
    );
    assert_eq!(registry.stop(read_only), Err(RegistryError::Forbidden));
    assert_eq!(registry.stop(workspace).unwrap(), Some(true));
    assert_eq!(registry.stop(workspace).unwrap(), None);
    let exit_file = directory.join("exit-agent");
    config
        .environment
        .insert("EXIT_FILE".into(), exit_file.to_str().unwrap().into());
    registry.start(connect(), workspace, &config).unwrap();
    fs::write(&exit_file, b"exit").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let reaped = registry.reap_exited().unwrap();
        if !reaped.is_empty() {
            assert_eq!(reaped.len(), 1);
            assert_eq!(reaped[0].tenant, workspace.tenant_id());
            assert_eq!(reaped[0].workspace, workspace.id());
            assert_eq!(reaped[0].result, Ok(true));
            break;
        }
        assert!(Instant::now() < deadline, "exited agent was not reaped");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(registry.reap_exited().unwrap().is_empty());
    fs::remove_file(&exit_file).unwrap();
    registry.start(connect(), workspace, &config).unwrap();
    let mut monitor = codetether_api::postgres::agent_monitor::Monitor::start(
        &registry,
        Duration::from_millis(10),
    )
    .unwrap();
    fs::write(&exit_file, b"exit").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while monitor.status().unwrap().reaped == 0 {
        assert!(
            Instant::now() < deadline,
            "background monitor did not reap child"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(monitor.status().unwrap().failures, 0);
    monitor.shutdown().unwrap();
    monitor.shutdown().unwrap();
    assert_eq!(
        probe
            .query(
                "SELECT agent_port::text FROM workspaces WHERE id=$1",
                &[Some(workspace.id())]
            )
            .unwrap()
            .rows,
        vec![vec![None]]
    );
    config.environment.remove("EXIT_FILE");
    registry.start(connect(), workspace, &config).unwrap();
    drop(registry);
    assert_eq!(
        probe
            .query(
                "SELECT agent_port::text, status FROM workspaces WHERE id=$1",
                &[Some(workspace.id())]
            )
            .unwrap()
            .rows,
        vec![vec![None, Some("stopped".into())]]
    );
    assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; isolated Unix socket database"]
fn native_usage_transactions_charge_once_and_rollback_commit_failure() {
    use codetether_api::{
        billing::{
            TokenCounts,
            usage::{self, sql},
        },
        postgres::usage::Connection,
    };
    let db = Database::start();
    let plan = codetether_api::migrations::discover(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations"),
    )
    .unwrap();
    codetether_api::migrations::run(
        codetether_api::postgres::migrations::Database::connect(
            &db.dir.join(".s.PGSQL.5432"),
            "postgres",
            "postgres",
            Duration::from_secs(30),
        )
        .unwrap(),
        &plan,
    )
    .unwrap();
    let mut probe = db.connect();
    probe.batch("INSERT INTO tenants(id,realm_name,billing_model,token_balance_micro_cents,token_markup_percent) VALUES ('usage-one','usage-one','prepaid',1000000,0),('usage-two','usage-two','prepaid',1000000,0);
        INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('usage-w1','one','/one','usage-one'),('usage-w2','two','/two','usage-two');
        INSERT INTO sessions(id,workspace_id,tenant_id) VALUES ('usage-s1','usage-w1','usage-one'),('usage-s2','usage-w2','usage-two');
        INSERT INTO session_messages(id,session_id) VALUES ('usage-m1','usage-s1'),('usage-m2','usage-s1'),('usage-failed','usage-s1'),('usage-foreign','usage-s2');
        INSERT INTO model_pricing(provider,model,input_cost_per_m,output_cost_per_m) VALUES ('fixture','fixture-model',10,20);").unwrap();
    let socket = db.dir.join(".s.PGSQL.5432");
    let connect =
        || Connection::connect(&socket, "postgres", "postgres", Duration::from_secs(5)).unwrap();
    let request = usage::Request {
        tenant: "usage-one".into(),
        session: "usage-s1".into(),
        message: "usage-m1".into(),
        provider: "fixture".into(),
        model: "fixture-model".into(),
        counts: TokenCounts {
            input_tokens: 100,
            output_tokens: 50,
            ..TokenCounts::default()
        },
    };
    let first = sql::record(connect(), &request).unwrap();
    assert!(!first.reused);
    assert_eq!(first.receipt.cost_micro_cents, 2000);
    assert_eq!(first.receipt.remaining_balance_micro_cents, 998000);
    let repeated = sql::record(connect(), &request).unwrap();
    assert!(repeated.reused);
    assert_eq!(repeated.receipt.usage_id, first.receipt.usage_id);
    let mut changed = request.clone();
    changed.counts.input_tokens += 1;
    assert_eq!(
        sql::record(connect(), &changed),
        Err(usage::Error::Conflict)
    );
    changed = request.clone();
    changed.session = "usage-s2".into();
    changed.message = "usage-foreign".into();
    assert_eq!(
        sql::record(connect(), &changed),
        Err(usage::Error::Forbidden)
    );
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let barrier = barrier.clone();
            let socket = socket.clone();
            let mut request = request.clone();
            request.message = "usage-m2".into();
            std::thread::spawn(move || {
                let connection =
                    Connection::connect(&socket, "postgres", "postgres", Duration::from_secs(5))
                        .unwrap();
                barrier.wait();
                sql::record(connection, &request).unwrap()
            })
        })
        .collect();
    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    assert_eq!(results[0].receipt.usage_id, results[1].receipt.usage_id);
    assert_ne!(results[0].reused, results[1].reused);
    probe.batch("CREATE FUNCTION reject_usage_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.message_id='usage-failed' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_usage_commit AFTER INSERT ON token_usage DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_usage_commit();").unwrap();
    let mut failed = request.clone();
    failed.message = "usage-failed".into();
    assert_eq!(
        sql::record(connect(), &failed),
        Err(usage::Error::OutcomeUnknown)
    );
    assert_eq!(
        probe
            .query(
                "SELECT count(*)::text FROM token_usage WHERE tenant_id='usage-one'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("2".into())]]
    );
    assert_eq!(
        probe
            .query(
                "SELECT token_balance_micro_cents::text FROM tenants WHERE id='usage-one'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("996000".into())]]
    );
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; isolated database"]
fn copied_binary_initializes_database_without_external_migrations() {
    let db = Database::start();
    let isolated = db.dir.join("standalone");
    fs::create_dir(&isolated).unwrap();
    let executable = isolated.join("codetether-api");
    fs::copy(env!("CARGO_BIN_EXE_codetether-api"), &executable).unwrap();
    let run = || {
        Command::new(&executable)
            .current_dir(&isolated)
            .env_clear()
            .arg("--postgres-socket")
            .arg(db.dir.join(".s.PGSQL.5432"))
            .args([
                "--postgres-user",
                "postgres",
                "--postgres-database",
                "postgres",
                "--migrate-only",
            ])
            .output()
            .unwrap()
    };
    let count = codetether_api::migrations::bundled().len();
    let first = run();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(
        String::from_utf8_lossy(&first.stderr).contains(&format!("{count} applied, 0 skipped"))
    );
    let mut connection = db.connect();
    connection
        .query(
            "INSERT INTO tenants (id,realm_name) VALUES ('standalone-preserved','Preserved')",
            &[],
        )
        .unwrap();
    let second = run();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(
        String::from_utf8_lossy(&second.stderr).contains(&format!("0 applied, {count} skipped"))
    );
    assert_eq!(
        connection
            .query(
                "SELECT realm_name FROM tenants WHERE id='standalone-preserved'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("Preserved".into())]]
    );
    assert_eq!(
        connection
            .query("SELECT count(*)::text FROM schema_migrations", &[])
            .unwrap()
            .rows,
        vec![vec![Some(count.to_string())]]
    );
    // The copied executable is the only file provided to its working directory.
    assert_eq!(fs::read_dir(&isolated).unwrap().count(), 1);
}

fn exercise_conversation_runtime(
    db: &Database,
    user: codetether_api::json::Object,
    opa: std::net::SocketAddr,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        conversations::worker_sync,
        http::{self, Request, client::LocalClient},
        json::Object,
        policy::{self, access::IdentityVerifier},
        postgres::{
            conversation_runtime::{Authenticate, Runtime},
            usage,
        },
        protocol::rpc::tasks::AccessError,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    struct Identity(Object);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(self.0.clone())
        }
    }
    impl worker_sync::IdentityVerifier for Identity {
        fn verify_worker_stream(&self) -> Result<worker_sync::StreamIdentity, worker_sync::Error> {
            Ok(worker_sync::StreamIdentity { worker: self.verify_worker()?, expires_at: std::time::SystemTime::now() + Duration::from_secs(300) })
        }

        fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
            Ok(worker_sync::WorkerIdentity {
                id: "worker-two".into(),
                tenant: "t1".into(),
            })
        }
    }
    // Synthetic credential verification for the HTTP/database integration test only.
    struct Authentication {
        user: Object,
        calls: Arc<AtomicUsize>,
    }
    impl Authenticate for Authentication {
        type Identity = Identity;
        fn authenticate(&self, request: &Request) -> Result<Identity, AccessError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if request.header_values("authorization").collect::<Vec<_>>()
                == vec![b"Bearer synthetic-test-credential".as_slice()]
            {
                Ok(Identity(self.user.clone()))
            } else {
                Err(AccessError::Unauthenticated)
            }
        }
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let published = Arc::new(std::sync::Mutex::new(Vec::new()));
    let events = published.clone();
    let mut runtime = Runtime {
        loops: Default::default(),
        tenant_billing:None,billing_portal:None,execution_publisher: Arc::new(move |task: &codetether_api::execution::AgentTask| {
            events.lock().unwrap().push(task.clone());
            Err(())
        }),
        mcp: Some(codetether_api::postgres::conversation_runtime::McpConfig {
            discovery: codetether_api::mcp::Discovery {
                name: "CodeTether".into(),
                version: "test".into(),
                capabilities: Object::new(),
                instructions: None,
            },
            allowed_origins: vec![],
        }),
        authentication: Authentication {
            user,
            calls: calls.clone(),
        },
        database: usage::Config {
            password: db.password(), endpoint: db.endpoint(),
            user: "postgres".into(),
            database: "postgres".into(),
            timeout: Duration::from_secs(5),
        },
        opa: policy::Opa::new(opa).unwrap(),
        roles: policy::input::RoleConfig::default(),
        workers: codetether_api::workers::ConnectedRegistry::new(3, 8).unwrap(),
        routing: codetether_api::routing::Config::default(),
        local_bearer: None,
        local_runtime: None,
    };
    let preview=codetether_api::http::Request{method:"POST".into(),target:"/v1/cronjobs/validate-cron".into(),headers:vec![],trailers:vec![],body:br#"{"expression":"*/5 * * * *","timezone":"UTC"}"#.to_vec()};
    let preview_response=runtime.handle(&preview,now).unwrap();
    assert_eq!(preview_response.status,200);
    assert!(String::from_utf8(preview_response.body).unwrap().contains("\"valid\":true"));
    exercise_finops_costs(db, &runtime, now);
    exercise_external_ingest(db, &runtime, now);
    exercise_stripe_meter(db, &runtime.database, now);
    exercise_meter_report_command(db);
    exercise_marketing_automation(db, &runtime, now);
    exercise_marketing_worker(db, &runtime);
    exercise_billing_usage(db, &runtime, now);
    {
        use codetether_api::{http::{Request,Header},json};
        let mut request=Request{method:"GET".into(),target:"/v1/proactive/orchestrator/playbooks".into(),body:vec![],trailers:vec![],headers:vec![Header{name:"authorization".into(),value:b"Bearer synthetic-test-credential".to_vec()}]};
        let response=runtime.handle(&request,now).unwrap();assert_eq!(response.status,200);
        assert_eq!(json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),json::parse(include_str!("fixtures/marketing-playbooks.json")).unwrap());
        request.method="POST".into();assert_eq!(runtime.handle(&request,now).unwrap().status,405);
        request.method="GET".into();request.target.push_str("?execute=true");assert_eq!(runtime.handle(&request,now).unwrap().status,422);
        request.headers.clear();assert_eq!(runtime.handle(&request,now).unwrap().status,401);
    }
    exercise_stripe_inbox(db, &runtime.database);
    exercise_stripe_user_stage(db, &runtime.database, now);
    exercise_stripe_tenant_stage(db, &runtime.database, now);
    exercise_stripe_invoice(db, &runtime.database, now);
    exercise_user_checkout(db, &runtime.database, now);
    exercise_stripe_dispatch(db, &runtime.database, now);
    exercise_stripe_instance(db, &runtime, now);
    exercise_billing_worker(db, &mut runtime);
    exercise_conversion_forward(db, &runtime.database, now);
    exercise_conversion_rules(db, &runtime, now);
    exercise_marketing_rules(db, &runtime, now);
    exercise_marketing_loop(db, &runtime, now);
    exercise_admin_directory(db, &runtime);
    exercise_admin_email(db, &runtime);
    exercise_admin_metrics(db, &runtime);
    exercise_admin_health(&runtime);
    exercise_admin_dashboard(db,&runtime,now);
    exercise_admin_instance_control(db,&runtime);
    exercise_admin_instance_delete(db,&runtime);
    exercise_admin_policy(&runtime);
    exercise_admin_rbac(&runtime);
    exercise_admin_rbac_users(db,&runtime);
    exercise_admin_role_assignment(db,&runtime);
    exercise_agent_identity_binding(db,&runtime);
    exercise_agent_identity_operation(db,&runtime);
    exercise_agent_identity_provision(db,&runtime);
    let info_request=codetether_api::http::Request{method:"GET".into(),target:"/v1/automation/".into(),headers:vec![],trailers:vec![],body:vec![]};
    assert_eq!(runtime.handle(&info_request,now).unwrap().status,200);
    let me_request=codetether_api::http::Request{target:"/v1/automation/me".into(),..info_request};
    assert_eq!(runtime.handle(&me_request,now).unwrap().status,401);
    exercise_automation_reads(db,&runtime,now);
    exercise_automation_cancellation(db,&runtime,now);
    exercise_automation_creation(db,&runtime,now);
    exercise_dispatch_reads(db,&runtime,now);
    exercise_dispatch_journal(db,&runtime,now);
    exercise_dispatch_post(db,&runtime,now);
    exercise_stuck_recovery(db,&mut runtime,now);
    exercise_task_requeue(db,&runtime,now);
    exercise_stuck_tasks(db,&runtime,now);
    exercise_knative_cleanup(db,&runtime,now);
    exercise_knative_cleanup_cycle(db,&mut runtime,now);
    exercise_agent_trigger_journal(db,&runtime);
    exercise_agent_trigger_admission(db,&runtime,now);
    exercise_user_subscription(db, &runtime.database, now);
    exercise_stripe_creation(db, &runtime.database, now);
    exercise_tenant_billing_operations(db, &runtime.database, now);
    exercise_tenant_portal(db, &runtime, now);
    exercise_tenant_checkout(db, &runtime, now);
    exercise_tenant_setup(db, &runtime, now);
    exercise_tenant_subscription_write(db, &runtime, now);
    exercise_billing_portal(db, &runtime, now);
    exercise_billing_checkout(db, &runtime, now);
    exercise_user_billing_status(db, &runtime);
    exercise_tenant_invoices(db, &runtime);
    exercise_tenant_subscription_read(db, &runtime);
    {
        let request=codetether_api::http::Request{method:"POST".into(),target:codetether_api::postgres::billing_portal_http::PATH.into(),headers:vec![],trailers:vec![],body:br#"{"return_url":"https://app.example/account"}"#.to_vec()};
        assert_eq!(runtime.handle(&request,now).unwrap().status,401);
        let mut request=request;request.headers.push(codetether_api::http::Header{name:"authorization".into(),value:b"Bearer synthetic-test-credential".to_vec()});
        assert_eq!(runtime.handle(&request,now).unwrap().status,503);
        request.target=codetether_api::postgres::billing_portal_http::CHECKOUT_PATH.into();
        assert_eq!(runtime.handle(&request,now).unwrap().status,503);
    }

    exercise_playbook_admission(db, &runtime, now);
    exercise_funnel_state(db, &runtime, now);
    exercise_conversion_stats(db, &runtime, now);
    exercise_cronjob_history(db, &runtime, now);
    exercise_cronjob_create(db, &runtime, now);
    exercise_cronjob_reconcile(db, &mut runtime, now);
    exercise_cronjob_trigger(db, &runtime, now);
    exercise_workflow_monitor(db, &runtime, now);
    exercise_analytics_reports(db, &runtime, now);
    exercise_crash_reports(db, &runtime, now);
    let loop_identity=Identity(runtime.authentication.user.clone());
    exercise_runtime_loops(db,&mut runtime,&loop_identity,now);
    exercise_runtime_maintenance(db,&mut runtime,&loop_identity);
    exercise_runtime_health(db,&mut runtime,&loop_identity);
    exercise_runtime_rules(db,&runtime,&loop_identity,now);
    exercise_health_rules(db,&runtime,&loop_identity,now);
    exercise_health_scheduler(db,&mut runtime,&loop_identity);
    exercise_cron_worker(db,&mut runtime,&loop_identity);
    exercise_cronjob_worker(db,&mut runtime,&loop_identity);
    published.lock().unwrap().clear();
    // A2A and worker REST share committed execution rows and the same OPA scope.
    {
        let previous_routing = std::mem::replace(&mut runtime.routing, codetether_api::routing::Config {
            auto_model: true,
            tier_models: [codetether_api::routing::Tier::Fast, codetether_api::routing::Tier::Balanced, codetether_api::routing::Tier::Heavy].into_iter()
                .map(|tier| (tier, "provider/selected-model".into())).collect(),
            ..Default::default()
        });
        use codetether_api::json::{self, Value};
        let mut database = db.connect();
        database.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('native-a2a-own','t1','A2A','private prompt','pending'),('native-a2a-foreign','t2','Foreign','secret','pending');").unwrap();
        let request = |method: &str, params: &str| Request {
            method: "POST".into(), target: "/v1/a2a".into(), trailers: vec![],
            headers: [("content-type", "application/json"), ("a2a-version", "1.0"), ("authorization", "Bearer synthetic-test-credential")].into_iter().map(|(name,value)|http::Header{name:name.into(),value:value.as_bytes().to_vec()}).collect(),
            body: format!(r#"{{"jsonrpc":"2.0","id":"a2a-test","method":"{method}","params":{params}}}"#).into_bytes(),
        };
        let own = request("GetTask", r#"{"id":"native-a2a-own"}"#);
        let response = runtime.handle(&own, now).unwrap();
        assert_eq!(response.status,200);
        let Value::Object(envelope)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else {panic!()};
        assert_eq!(envelope["id"],Value::String("a2a-test".into()));
        let Value::Object(task)=&envelope["result"] else {panic!()};
        assert_eq!(task["id"],Value::String("native-a2a-own".into()));
        assert!(!String::from_utf8_lossy(&response.body).contains("private prompt"));
        assert_eq!(runtime.handle(&request("GetTask",r#"{"id":"native-a2a-foreign"}"#),now).unwrap().status,403);
        assert_eq!(runtime.handle(&request("GetTask",r#"{"id":"native-a2a-own","tenant":"t2"}"#),now).unwrap().status,403);
        let mut anonymous=own; anonymous.headers.retain(|h|h.name!="authorization");
        assert_eq!(runtime.handle(&anonymous,now).unwrap().status,401);
        let list=runtime.handle(&request("ListTasks","{}"),now).unwrap();
        assert_eq!(list.status,200);
        assert!(!String::from_utf8_lossy(&list.body).contains("native-a2a-foreign"));
        assert!(String::from_utf8_lossy(&list.body).contains("native-a2a-own"));
        let cancelled=runtime.handle(&request("CancelTask",r#"{"id":"native-a2a-own"}"#),now).unwrap();
        assert_eq!(cancelled.status,200);
        assert!(String::from_utf8_lossy(&cancelled.body).contains("TASK_STATE_CANCELED"));
        assert_eq!(database.query("SELECT status FROM tasks WHERE id='native-a2a-own'",&[]).unwrap().rows[0][0].as_deref(),Some("cancelled"));
        assert_eq!(published.lock().unwrap().last().unwrap().id(),"native-a2a-own");
        database.batch("INSERT INTO workers(worker_id,name,tenant_id,status) VALUES ('a2a-submit-worker','A2A','t1','active'); INSERT INTO workspaces(id,name,path,tenant_id,worker_id) VALUES ('a2a-submit-workspace','A2A','/a2a','t1','a2a-submit-worker');").unwrap();
        let submission=r#"{"message":{"messageId":"native-message-one","role":"ROLE_USER","parts":[{"text":"first"},{"text":"second"}]},"configuration":{"returnImmediately":true},"metadata":{"codetetherWorkspaceId":"a2a-submit-workspace"}}"#;
        let sent=runtime.handle(&request("SendMessage",submission),now).unwrap();
        assert_eq!(sent.status,200,"{}",String::from_utf8_lossy(&sent.body));
        let Value::Object(envelope)=json::parse(std::str::from_utf8(&sent.body).unwrap()).unwrap() else {panic!()};
        let Value::Object(result)=&envelope["result"] else {panic!()};
        let Value::Object(task)=&result["task"] else {panic!()};
        let Value::String(id)=&task["id"] else {panic!()};
        assert_eq!(task["contextId"],Value::String(id.clone()));
        assert!(String::from_utf8_lossy(&sent.body).contains("native-message-one"));
        assert_eq!(database.query("SELECT prompt,metadata->'a2a_request'->'message'->>'messageId' FROM tasks WHERE id=$1",&[Some(id)]).unwrap().rows[0],vec![Some("first\nsecond".into()),Some("native-message-one".into())]);
        assert_eq!(published.lock().unwrap().last().unwrap().id(),id);
        let Value::Object(notification) = published.lock().unwrap().last().unwrap().notification_value() else {panic!()};
        let stored_model=database.query("SELECT metadata->>'model',metadata->>'model_ref' FROM tasks WHERE id=$1",&[Some(id)]).unwrap();
        for (index,key) in ["model","model_ref"].into_iter().enumerate() {
            let Value::String(selected)=&notification[key] else {panic!("missing routed model")};
            assert_eq!(stored_model.rows[0][index].as_deref(),Some(selected.as_str()));
        }

        let publications=published.lock().unwrap().len();
        let replay=runtime.handle(&request("SendMessage",submission),now).unwrap();
        assert!(String::from_utf8_lossy(&replay.body).contains("Invalid parameters"));
        assert_eq!(published.lock().unwrap().len(),publications);
        let foreign=submission.replace("a2a-submit-workspace","w2").replace("native-message-one","foreign-message");
        assert_eq!(runtime.handle(&request("SendMessage",&foreign),now).unwrap().status,403);
        let continuation=submission.replace("\"messageId\"", "\"contextId\":\"unknown-context\",\"messageId\"");
        assert!(String::from_utf8_lossy(&runtime.handle(&request("SendMessage",&continuation),now).unwrap().body).contains("Operation not supported"));
        database.batch("ALTER TABLE tasks ADD CONSTRAINT a2a_reject_test CHECK (title <> 'reject submission');").unwrap();
        let rejected=submission.replace("native-message-one","rejected-message").replace("first","reject submission").replace(",{\"text\":\"second\"}","");
        assert_eq!(runtime.handle(&request("SendMessage",&rejected),now).unwrap().status,503);
        assert_eq!(published.lock().unwrap().len(),publications);
        database.batch("ALTER TABLE tasks DROP CONSTRAINT a2a_reject_test;").unwrap();
        database.query("DELETE FROM tasks WHERE id=$1",&[Some(id)]).unwrap();
        database.batch("DELETE FROM workspaces WHERE id='a2a-submit-workspace'; DELETE FROM workers WHERE worker_id='a2a-submit-worker';").unwrap();
        published.lock().unwrap().clear();
        database.batch("DELETE FROM tasks WHERE id IN ('native-a2a-own','native-a2a-foreign');").unwrap();
        runtime.routing=previous_routing;
    }
    let worker_connections = runtime.workers.clone();
    let runtime = Arc::new(runtime);
    {
        let mut database=db.connect();
        database.batch("INSERT INTO workers(worker_id,name,tenant_id,status) VALUES ('a2a-stream-worker','A2A','t1','active'); INSERT INTO workspaces(id,name,path,tenant_id,worker_id) VALUES ('a2a-stream-workspace','A2A','/a2a','t1','a2a-stream-worker');").unwrap();
        let send=|message:&str, workspace:&str, configuration:&str| Request {
            method:"POST".into(),target:"/v1/a2a".into(),trailers:vec![],
            headers:[("content-type","application/json"),("a2a-version","1.0"),("authorization","Bearer synthetic-test-credential")].into_iter().map(|(name,value)|http::Header{name:name.into(),value:value.as_bytes().to_vec()}).collect(),
            body:format!(r#"{{"jsonrpc":"2.0","id":"send-stream-call","method":"SendStreamingMessage","params":{{"message":{{"messageId":"{message}","role":"ROLE_USER","parts":[{{"text":"streamed work"}}]}},"metadata":{{"codetetherWorkspaceId":"{workspace}"}}{configuration}}}}}"#).into_bytes(),
        };
        let publications=published.lock().unwrap().len();
        let http::Outgoing::Buffered(foreign)=runtime.respond_shared(send("foreign-stream","w2",""),now) else {panic!("foreign submission opened")};
        assert_eq!(foreign.status,403);
        assert_eq!(published.lock().unwrap().len(),publications);
        for (message,configuration,history) in [("stream-default","",true),("stream-explicit",r#", "configuration":{"returnImmediately":false,"historyLength":0}"#,false)] {
            let http::Outgoing::Events(stream)=runtime.respond_shared(send(message,"a2a-stream-workspace",configuration),now) else {panic!("streaming submission did not open")};
            let id=published.lock().unwrap().last().unwrap().id().to_owned();
            assert_eq!(database.query("SELECT prompt,status FROM tasks WHERE id=$1",&[Some(&id)]).unwrap().rows[0],vec![Some("streamed work".into()),Some("pending".into())]);
            database.query("UPDATE tasks SET status='completed',result='streamed result',updated_at=$1 WHERE id=$2",&[Some(&now.isoformat()),Some(&id)]).unwrap();
            let output=receive_native_resume_stream(stream);
            assert!(output.contains("send-stream-call"));
            assert!(output.contains("TASK_STATE_SUBMITTED"));
            assert!(output.contains("TASK_STATE_COMPLETED"));
            assert_eq!(output.contains(message),history);
            assert!(output.find("streamed result").unwrap()<output.find("TASK_STATE_COMPLETED").unwrap());
            let count=published.lock().unwrap().len();
            let http::Outgoing::Buffered(replay)=runtime.respond_shared(send(message,"a2a-stream-workspace",configuration),now) else {panic!("duplicate created task")};
            assert!(String::from_utf8_lossy(&replay.body).contains("Invalid parameters"));
            assert_eq!(published.lock().unwrap().len(),count);
            database.query("DELETE FROM tasks WHERE id=$1",&[Some(&id)]).unwrap();
        }
        database.batch("DELETE FROM workspaces WHERE id='a2a-stream-workspace'; DELETE FROM workers WHERE worker_id='a2a-stream-worker';").unwrap();
        published.lock().unwrap().clear();
    }

    {
        let mut database=db.connect();
        database.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('a2a-stream-own','t1','Stream','Prompt','pending'),('a2a-stream-revoked','t1','Stream','Prompt','pending'),('a2a-stream-foreign','t2','Foreign','Secret','pending');").unwrap();
        let subscribe=|id:&str| Request {
            method:"POST".into(),target:"/v1/a2a".into(),trailers:vec![],
            headers:[("content-type","application/json"),("a2a-version","1.0"),("authorization","Bearer synthetic-test-credential")].into_iter().map(|(name,value)|http::Header{name:name.into(),value:value.as_bytes().to_vec()}).collect(),
            body:format!(r#"{{"jsonrpc":"2.0","id":"stream-call","method":"SubscribeToTask","params":{{"id":"{id}"}}}}"#).into_bytes(),
        };
        let http::Outgoing::Buffered(foreign)=runtime.respond_shared(subscribe("a2a-stream-foreign"),now) else {panic!("foreign stream opened")};
        assert_eq!(foreign.status,403);
        let http::Outgoing::Events(stream)=runtime.respond_shared(subscribe("a2a-stream-own"),now) else {panic!("stream did not open")};
        let checked=calls.load(Ordering::SeqCst);
        database.query("UPDATE tasks SET status='completed',result='stream-result',completed_at=$1,updated_at=$1 WHERE id='a2a-stream-own'",&[Some(&now.isoformat())]).unwrap();
        let output=receive_native_resume_stream(stream);
        assert!(output.contains("text/event-stream"));
        assert!(output.contains("TASK_STATE_SUBMITTED"));
        assert!(output.contains("TASK_STATE_COMPLETED"));
        assert!(output.find("stream-result").unwrap()<output.find("TASK_STATE_COMPLETED").unwrap());
        assert!(calls.load(Ordering::SeqCst)>checked);
        let http::Outgoing::Buffered(terminal)=runtime.respond_shared(subscribe("a2a-stream-own"),now) else {panic!("terminal subscription opened")};
        assert!(String::from_utf8_lossy(&terminal.body).contains("Operation not supported"));
        let http::Outgoing::Events(revoked)=runtime.respond_shared(subscribe("a2a-stream-revoked"),now) else {panic!("stream did not open")};
        database.batch("UPDATE tasks SET tenant_id='t2' WHERE id='a2a-stream-revoked';").unwrap();
        let output=receive_native_resume_stream(revoked);
        assert!(!output.contains("TASK_STATE_SUBMITTED"));
        assert!(!output.contains("a2a-stream-revoked"));
        database.batch("DELETE FROM tasks WHERE id IN ('a2a-stream-own','a2a-stream-revoked','a2a-stream-foreign');").unwrap();
    }

    exercise_forgejo_worker(db, &runtime);
    calls.store(0, Ordering::SeqCst);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let now = now.clone();
    let thread = std::thread::spawn(move || {
        http::serve(
            listener,
            http::ServerConfig::default(),
            stopped,
            move |request| {
                let path = request.path().to_owned();
                let outgoing = runtime.respond_shared(request, &now);
                let codetether_api::http::Outgoing::Buffered(response) = outgoing else {
                    return outgoing;
                };
                if (path.ends_with("/complete") && response.status == 200)
                    || (path == "/v1/agent/tasks" && response.status == 201) {
                    assert!(response.headers.contains(&("X-CodeTether-Publication-Errors".into(), "1".into())));
                    if response.status == 201 {
                        assert!(response.headers.contains(&("X-CodeTether-Workers-Notified".into(), "1".into())));
                        assert!(!response.headers.iter().any(|(name, _)| name == "X-CodeTether-Notification-Errors"));
                    }

                }
                codetether_api::http::Outgoing::Buffered(response)
            },
        )
        .unwrap()
    });
    struct Server(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);
    impl Drop for Server {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
            let _ = self.1.take().unwrap().join();
        }
    }
    let _server = Server(stop, Some(thread));
    let anonymous = LocalClient::new(address, Duration::from_secs(5)).unwrap();
    assert_eq!(anonymous.get_json("/unrelated").unwrap().status, 404);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        anonymous
            .get_json("/v1/agent/workspaces/w1/sessions")
            .unwrap()
            .status,
        401
    );
    let client = LocalClient::new(address, Duration::from_secs(5))
        .unwrap()
        .with_bearer("synthetic-test-credential")
        .unwrap();
    assert_eq!(
        client
            .get_json("/v1/agent/workspaces/w1/sessions")
            .unwrap()
            .status,
        200
    );
    assert_eq!(client.post_json("/v1/agent/workspaces/w1/sessions/sync", br#"{"worker_id":"worker-two","sessions":[{"id":"runtime-session","title":"Native dispatch"}]}"#).unwrap().status, 200);
    assert_eq!(client.post_json("/v1/agent/workspaces/w1/sessions/runtime-session/messages/sync", br#"{"worker_id":"worker-two","messages":[{"id":"runtime-message","role":"user","content":"Runtime persisted message"}]}"#).unwrap().status, 200);
    let history = client
        .get_json("/v1/agent/workspaces/w1/sessions/runtime-session/messages")
        .unwrap();
    assert_eq!(history.status, 200);
    assert!(
        String::from_utf8(history.body)
            .unwrap()
            .contains("Runtime persisted message")
    );
    assert_eq!(
        client
            .post_json(
                "/v1/agent/workspaces/w1/sessions/runtime-session/messages/sync",
                br#"{"worker_id":"worker-one","messages":[]}"#
            )
            .unwrap()
            .status,
        403
    );
    assert_eq!(
        client
            .get_json("/v1/agent/workspaces/w2/sessions")
            .unwrap()
            .status,
        403
    );
    assert_eq!(calls.load(Ordering::SeqCst), 7);
    db.connect().batch("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('runtime-mcp-task','t1','Runtime task','Runtime execution prompt','pending'),('runtime-mcp-foreign','t2','Foreign runtime task','Private execution prompt','pending');").unwrap();
    let mcp = |method: &str,
               name: Option<&str>,
               arguments: &str,
               authenticated: bool,
               bad_origin: bool| {
        use codetether_api::json::{self, Value};
        let mut params = Object::from([("_meta".into(), json::parse(r#"{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}"#).unwrap())]);
        if let Some(name) = name {
            params.insert("name".into(), Value::String(name.into()));
            params.insert("arguments".into(), json::parse(arguments).unwrap());
        }
        let body = json::encode(&Value::Object(Object::from([
            ("jsonrpc".into(), Value::String("2.0".into())),
            ("id".into(), Value::from(1_u64)),
            ("method".into(), Value::String(method.into())),
            ("params".into(), Value::Object(params)),
        ])));
        let mut stream = std::net::TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(stream, "POST /mcp HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nMcp-Protocol-Version: 2026-07-28\r\nMcp-Method: {method}\r\n", body.len()).unwrap();
        if let Some(name) = name {
            write!(stream, "Mcp-Name: {name}\r\n").unwrap();
        }
        if authenticated {
            write!(
                stream,
                "Authorization: Bearer synthetic-test-credential\r\n"
            )
            .unwrap();
        }
        if bad_origin {
            write!(stream, "Origin: https://untrusted.example\r\n").unwrap();
        }
        write!(stream, "\r\n{body}").unwrap();
        http::client::read_response(&mut std::io::BufReader::new(stream)).unwrap()
    };
    assert_eq!(mcp("server/discover", None, "{}", false, true).status, 403);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        7,
        "origin rejection precedes authentication"
    );
    assert_eq!(mcp("server/discover", None, "{}", true, false).status, 200);
    let task = mcp(
        "tools/call",
        Some("get_task"),
        r#"{"task_id":"runtime-mcp-task"}"#,
        true,
        false,
    );
    assert_eq!(task.status, 200);
    assert!(
        String::from_utf8(task.body)
            .unwrap()
            .contains("Runtime execution prompt")
    );
    assert_eq!(
        mcp(
            "tools/call",
            Some("cancel_task"),
            r#"{"task_id":"runtime-mcp-task"}"#,
            true,
            false
        )
        .status,
        200
    );
    assert_eq!(
        db.connect()
            .query("SELECT status FROM tasks WHERE id='runtime-mcp-task'", &[])
            .unwrap()
            .rows,
        vec![vec![Some("cancelled".into())]]
    );
    assert_eq!(
        mcp(
            "tools/call",
            Some("get_task"),
            r#"{"task_id":"runtime-mcp-foreign"}"#,
            true,
            false
        )
        .status,
        403
    );
    assert_eq!(
        mcp(
            "tools/call",
            Some("get_task"),
            r#"{"task_id":"runtime-mcp-task"}"#,
            false,
            false
        )
        .status,
        401
    );
    assert_eq!(calls.load(Ordering::SeqCst), 12);
    let tenant = client.get_json("/v1/tenants/me?tenant_id=t2").unwrap();
    assert_eq!(tenant.status, 200);
    let codetether_api::json::Value::Object(tenant) =
        codetether_api::json::parse(std::str::from_utf8(&tenant.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(
        tenant["id"],
        codetether_api::json::Value::String("t1".into())
    );
    assert_eq!(anonymous.get_json("/v1/tenants/me").unwrap().status, 401);
    assert_eq!(
        client.post_json("/v1/tenants/me", b"{}").unwrap().status,
        405
    );
    assert_eq!(calls.load(Ordering::SeqCst), 15);
    exercise_loop_http(db,address);
    db.connect().batch("INSERT INTO workers(worker_id,name,tenant_id,status,last_seen) VALUES ('listing-fresh','Fresh','t1','active','2026-01-03T00:00:00Z'),('listing-stale','Stale','t1','active','2025-01-01T00:00:00Z');
        INSERT INTO workspaces(id,name,path,tenant_id,worker_id,updated_at) VALUES
        ('listing-fresh','Fresh workspace','/listing/shared','t1','listing-fresh','2025-01-01'),
        ('listing-stale','Stale workspace','/listing/shared','t1','listing-stale','2026-01-01'),
        ('listing-local','Local workspace','/listing/shared','t1',NULL,'2027-01-01'),
        ('listing-foreign','Private foreign workspace','/listing/shared','t2',NULL,'2028-01-01');").unwrap();
    let listed = client
        .get_json("/v1/agent/workspaces/list?tenant_id=t2")
        .unwrap();
    assert_eq!(listed.status, 200);
    let codetether_api::json::Value::Array(rows) =
        codetether_api::json::parse(std::str::from_utf8(&listed.body).unwrap()).unwrap()
    else {
        panic!()
    };
    let listing: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let codetether_api::json::Value::Object(row) = row else {
                panic!()
            };
            (row.get("path")
                == Some(&codetether_api::json::Value::String(
                    "/listing/shared".into(),
                )))
            .then_some(row)
        })
        .collect();
    assert_eq!(listing.len(), 1);
    assert_eq!(
        listing[0]["id"],
        codetether_api::json::Value::String("listing-fresh".into())
    );
    assert_eq!(
        listing[0]["duplicate_count"],
        codetether_api::json::Value::from(3_u64)
    );
    assert!(
        !std::str::from_utf8(&listed.body)
            .unwrap()
            .contains("listing-foreign")
    );
    let raw = client
        .get_json("/v1/agent/workspaces/list?include_duplicates=true")
        .unwrap();
    assert_eq!(raw.status, 200);
    let text = std::str::from_utf8(&raw.body).unwrap();
    for id in ["listing-fresh", "listing-stale", "listing-local"] {
        assert!(text.contains(id));
    }
    assert!(!text.contains("listing-foreign"));
    assert!(!text.contains("duplicate_count"));
    assert_eq!(
        client
            .get_json("/v1/agent/workspaces/list?include_duplicates=invalid")
            .unwrap()
            .status,
        422
    );
    assert_eq!(
        client
            .get_json("/v1/agent/workspaces/list?include_duplicates=true&include_duplicates=false")
            .unwrap()
            .status,
        422
    );
    assert_eq!(
        anonymous
            .get_json("/v1/agent/workspaces/list")
            .unwrap()
            .status,
        401
    );
    db.connect().batch("UPDATE workers SET models='[\"Alpha Model\"]'::jsonb WHERE worker_id='listing-fresh'; INSERT INTO workers(worker_id,name,tenant_id,last_seen) VALUES ('listing-foreign','Foreign','t2','2026-01-03T00:00:00Z');").unwrap();
    // A stale catalog larger than a PostgreSQL wire frame must be filtered
    // in the database, before the native client tries to decode it.
    db.connect().batch("UPDATE workers SET models=jsonb_build_array(repeat('x',9*1024*1024)) WHERE worker_id='listing-stale';").unwrap();
    let workers = client.get_json("/v1/agent/workers").unwrap();
    assert_eq!(workers.status, 200);
    let workers = String::from_utf8(workers.body).unwrap();
    assert!(workers.contains("listing-fresh"));
    assert!(!workers.contains("listing-stale"));
    assert!(!workers.contains("listing-foreign"));
    db.connect().batch("UPDATE workers SET models='[]'::jsonb WHERE worker_id='listing-stale';").unwrap();
    let all = client
        .get_json("/v1/agent/workers?exclude_offline_hours=0")
        .unwrap();
    assert_eq!(all.status, 200);
    assert!(
        String::from_utf8(all.body)
            .unwrap()
            .contains("listing-stale")
    );
    assert_eq!(client.get_json("/v1/agent/workers?exclude_offline_hours=4294967295").unwrap().status,200);
    let search = client
        .get_json("/v1/agent/workers?search=ALPHA%20MODEL&online_only=true")
        .unwrap();
    assert_eq!(search.status, 200);
    let codetether_api::json::Value::Array(found) =
        codetether_api::json::parse(std::str::from_utf8(&search.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(found.len(), 1);
    let stale = client
        .get_json("/v1/agent/workers/listing%2Dstale?online_only=true&tenant_id=t2")
        .unwrap();
    assert_eq!(stale.status, 200);
    let codetether_api::json::Value::Object(stale) =
        codetether_api::json::parse(std::str::from_utf8(&stale.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(
        stale["worker_id"],
        codetether_api::json::Value::String("listing-stale".into())
    );
    assert_eq!(
        client
            .get_json("/v1/agent/workers/listing-foreign")
            .unwrap()
            .status,
        404
    );
    assert_eq!(
        client.get_json("/v1/agent/workers/missing").unwrap().status,
        404
    );
    assert_eq!(
        client
            .get_json("/v1/agent/workers/listing-stale%2Fextra")
            .unwrap()
            .status,
        404
    );
    assert_eq!(
        client
            .post_json("/v1/agent/workers/listing-stale", b"{}")
            .unwrap()
            .status,
        405
    );
    assert_eq!(
        anonymous
            .get_json("/v1/agent/workers/listing-stale")
            .unwrap()
            .status,
        401
    );
    let connected_now = codetether_api::timestamp::Timestamp::from_value(
        &codetether_api::json::Value::String("2026-01-03T00:00:00Z".into()),
    )
    .unwrap();
    let (_, _connected_stream) = worker_connections
        .connect(
            codetether_api::workers::Registration {
                tenant: "t1".into(),
                id: "listing-stale".into(),
                agent_name: "codetether-agent".into(),
                codebases: vec!["w1".into()],
                capabilities: vec!["persistent".into()],
            },
            &connected_now,
            None,
        )
        .unwrap();
    let online = client
        .get_json("/v1/agent/workers?online_only=true")
        .unwrap();
    assert_eq!(online.status, 200);
    assert!(
        String::from_utf8(online.body)
            .unwrap()
            .contains("listing-stale")
    );
    assert_eq!(anonymous.get_json("/v1/agent/workers").unwrap().status, 401);
    assert_eq!(
        client
            .get_json("/v1/agent/workers?online_only=invalid")
            .unwrap()
            .status,
        422
    );
    assert_eq!(
        client
            .get_json("/v1/agent/workers?exclude_offline_hours=-1")
            .unwrap()
            .status,
        422
    );
    assert_eq!(
        client
            .get_json("/v1/agent/workers?search=alpha&search=beta")
            .unwrap()
            .status,
        422
    );
    let mut heartbeat_probe = db.connect();
    heartbeat_probe.batch("INSERT INTO workers(worker_id,name,tenant_id) VALUES ('list-worker','List worker','t1'); INSERT INTO tasks(id,title,prompt,status,tenant_id,worker_id,priority) VALUES ('list-high','High','Prompt','pending','t1','list-worker',9),('list-low','Low','Prompt','pending','t1','list-worker',1),('list-private','Private','Secret','pending','t2','list-worker',99);").unwrap();
    let task_list = "/v1/agent/tasks?worker_id=list-worker&status=pending";
    let listed = client.get_json(task_list).unwrap();
    assert_eq!(listed.status, 200);
    let codetether_api::json::Value::Array(items) = codetether_api::json::parse(std::str::from_utf8(&listed.body).unwrap()).unwrap() else { panic!("task list"); };
    assert_eq!(items.len(), 2);
    let codetether_api::json::Value::Object(first) = &items[0] else { panic!("task item"); };
    assert_eq!(first["id"], codetether_api::json::Value::String("list-high".into()));
    assert!(!String::from_utf8(listed.body).unwrap().contains("list-private"));
    let page = client.get_json(&format!("{task_list}&offset=1&limit=1")).unwrap();
    assert_eq!(page.status, 200);
    assert!(String::from_utf8(page.body).unwrap().contains("list-low"));
    assert_eq!(anonymous.get_json(task_list).unwrap().status, 401);
    assert_eq!(client.post_json("/v1/agent/tasks", b"{}").unwrap().status, 422);
    for query in ["status=invalid", "limit=0", "offset=-1", "status=pending&status=running", "workspace_id=x&codebase_id=y", "worker_id=%ff", "tenant_id=t2"] {
        assert_eq!(client.get_json(&format!("/v1/agent/tasks?{query}")).unwrap().status, 422);
    }
    exercise_worker_event_revocation(db, &connected_now);
    exercise_pending_queue(db, &connected_now);
    exercise_transient_release(db, &connected_now);
    exercise_loop_feedback(db, &connected_now);
    let event_path = codetether_api::postgres::worker_events::PATH;
    assert_eq!(anonymous.get_json(event_path).unwrap().status, 401);
    assert_eq!(client.post_json(event_path, b"{}").unwrap().status, 405);
    assert_eq!(client.get_json(&format!("{event_path}?worker_id=other")).unwrap().status, 403);
    assert_eq!(client.get_json(&format!("{event_path}?agent_name=wrong-name")).unwrap().status, 403);
    assert_eq!(client.get_json(&format!("{event_path}?worker_id=worker-two&worker_id=worker-two")).unwrap().status, 422);
    heartbeat_probe.query("UPDATE workers SET capabilities='[\"persistent\"]'::jsonb WHERE worker_id='worker-two'", &[]).unwrap();
    let mut event_socket = std::net::TcpStream::connect(address).unwrap();
    event_socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    use std::io::BufRead;
    let worker_name=heartbeat_probe.query("SELECT name FROM workers WHERE worker_id='worker-two'",&[]).unwrap().rows[0][0].clone().unwrap();
    let encoded_name:String=worker_name.bytes().map(|b|format!("%{b:02X}")).collect();
    event_socket.write_all(format!("GET {event_path}?agent_name={encoded_name}&worker_id=worker-two HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer synthetic-test-credential\r\nX-Worker-ID: worker-two\r\nX-Agent-Name: {worker_name}\r\nX-Codebases: w2\r\nX-Workspaces: /foreign\r\n\r\n").as_bytes()).unwrap();
    let mut event_reader = std::io::BufReader::new(event_socket);
    let mut connected = String::new();
    loop {
        let mut line = String::new();
        assert!(event_reader.read_line(&mut line).unwrap() > 0);
        connected.push_str(&line);
        if connected.contains("event: connected") && line == "\n" { break; }
    }
    assert!(connected.contains("200 OK"));
    assert!(connected.contains("worker-two"));
    let (_, foreign_submission_stream) = worker_connections.connect(
        codetether_api::workers::Registration {
            tenant: "t2".into(), id: "foreign-submission".into(),
            agent_name: "codetether-agent".into(), codebases: vec!["w1".into()],
            capabilities: vec!["persistent".into()],
        }, &connected_now, None,
    ).unwrap();
    let submission = br#"{"workspace_id":"w1","title":"HTTP submission","prompt":"Build this","priority":2,"model_ref":"openai/test-model"}"#;
    assert_eq!(anonymous.post_json("/v1/agent/tasks", submission).unwrap().status, 401);
    assert_eq!(client.post_json("/v1/agent/tasks", br#"{"workspace_id":"w2","title":"Foreign","prompt":"No"}"#).unwrap().status, 403);
    for body in [br#"{"workspace_id":"w1","title":"Bad","prompt":"No","tenant_id":"t2"}"#.as_slice(), br#"{"workspace_id":"w1","title":"Bad","prompt":"No","status":"completed"}"#, br#"{"workspace_id":"w1","title":"Bad","prompt":"No","metadata":{"verified":true}}"#, br#"{"workspace_id":"w1","title":"Bad","prompt":"No","priority":true}"#] {
        assert_eq!(client.post_json("/v1/agent/tasks", body).unwrap().status, 422);
    }
    let submitted = client.post_json("/v1/agent/tasks", submission).unwrap();
    assert_eq!(submitted.status, 201, "{}", String::from_utf8_lossy(&submitted.body));
    let codetether_api::json::Value::Object(submitted) = codetether_api::json::parse(std::str::from_utf8(&submitted.body).unwrap()).unwrap() else { panic!("created task"); };
    let codetether_api::json::Value::String(created_id) = &submitted["id"] else { panic!("task id"); };
    assert_eq!(heartbeat_probe.query("SELECT tenant_id,status,workspace_id,metadata->>'model_ref' FROM tasks WHERE id=$1", &[Some(created_id)]).unwrap().rows, vec![vec![Some("t1".into()),Some("pending".into()),Some("w1".into()),Some("openai:test-model".into())]]);
    assert_eq!(client.get_json(&format!("/v1/agent/tasks/{created_id}")).unwrap().status, 200);
    heartbeat_probe.batch("CREATE FUNCTION reject_http_creation() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.title='HTTP uncertain' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_http_creation AFTER INSERT ON tasks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_http_creation();").unwrap();
    let uncertain = client.post_json("/v1/agent/tasks", br#"{"workspace_id":"w1","title":"HTTP uncertain","prompt":"Build"}"#).unwrap();
    assert_eq!(uncertain.status, 503);
    let codetether_api::json::Value::Object(uncertain) = codetether_api::json::parse(std::str::from_utf8(&uncertain.body).unwrap()).unwrap() else { panic!("uncertain task"); };
    let codetether_api::json::Value::String(uncertain_id) = &uncertain["task_id"] else { panic!("task id"); };
    assert_eq!(heartbeat_probe.query("SELECT count(*)::text FROM tasks WHERE id=$1", &[Some(uncertain_id)]).unwrap().rows, vec![vec![Some("0".into())]]);
    assert!(!published.lock().unwrap().iter().any(|task| task.id() == uncertain_id));
    heartbeat_probe.batch("DROP TRIGGER reject_http_creation ON tasks; DROP FUNCTION reject_http_creation();").unwrap();
    worker_connections.remove("t1", "worker-two").unwrap();
    worker_connections.remove("t1", "listing-stale").unwrap();
    worker_connections.remove("t2", "foreign-submission").unwrap();
    let mut delivered = String::new();
    loop {
        let mut line = String::new();
        assert!(event_reader.read_line(&mut line).unwrap() > 0);
        delivered.push_str(&line);
        if delivered.contains("event: task_available") && line == "\n" { break; }
    }
    assert!(delivered.contains(created_id));
    let pending_path = codetether_api::postgres::worker_pending::PATH;
    assert_eq!(anonymous.get_json(pending_path).unwrap().status, 401);
    assert_eq!(client.post_json(pending_path, b"{}").unwrap().status, 405);
    assert_eq!(client.get_json(&format!("{pending_path}?tenant_id=t2")).unwrap().status, 422);
    let pending = client.get_json(pending_path).unwrap();
    assert_eq!(pending.status, 200);
    let poll_path=format!("/v1/agent/tasks?status=pending&agent_name={encoded_name}");
    let named=client.get_json(&poll_path).unwrap();
    assert_eq!(named.status,200);
    assert_eq!(named.body,pending.body);
    assert_eq!(anonymous.get_json(&poll_path).unwrap().status,401);
    assert_eq!(client.post_json(&poll_path,b"{}").unwrap().status,405);
    assert_eq!(client.get_json("/v1/agent/tasks?status=pending&agent_name=another-worker").unwrap().status,403);
    for query in ["status=running&agent_name=x","status=pending&agent_name=x&worker_id=other","status=pending&agent_name=x&agent_name=x","agent_name=x","status=pending&agent_name=%00"] {
        assert_eq!(client.get_json(&format!("/v1/agent/tasks?{query}")).unwrap().status,422);
    }
    assert!(String::from_utf8(pending.body).unwrap().contains(created_id));

    assert!(!delivered.contains(uncertain_id));
    drop(event_reader);
    assert!(!receive_submission_stream(_connected_stream).contains("event: task_available"));
    assert!(!receive_submission_stream(foreign_submission_stream).contains("event: task_available"));

    heartbeat_probe
        .query(
            "UPDATE workers SET last_seen='2020-01-01' WHERE worker_id='worker-two'",
            &[],
        )
        .unwrap();
    assert_eq!(
        client
            .post_json(
                "/v1/agent/workers/worker-two/heartbeat",
                br#"{"worker_id":"listing-foreign","tenant_id":"t2"}"#
            )
            .unwrap()
            .status,
        200
    );
    assert_eq!(
        heartbeat_probe
            .query(
                "SELECT last_seen::date::text FROM workers WHERE worker_id='worker-two'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("2026-01-03".into())]]
    );
    assert_eq!(
        client
            .post_json("/v1/agent/workers/listing-stale/heartbeat", b"{}")
            .unwrap()
            .status,
        403
    );
    assert_eq!(
        anonymous
            .post_json("/v1/agent/workers/worker-two/heartbeat", b"{}")
            .unwrap()
            .status,
        401
    );
    assert_eq!(
        client
            .get_json("/v1/agent/workers/worker-two/heartbeat")
            .unwrap()
            .status,
        405
    );
    heartbeat_probe
        .query(
            "UPDATE workers SET tenant_id='t2' WHERE worker_id='worker-two'",
            &[],
        )
        .unwrap();
    assert_eq!(
        client
            .post_json("/v1/agent/workers/worker-two/heartbeat", b"{}")
            .unwrap()
            .status,
        404
    );
    heartbeat_probe.query("UPDATE workers SET tenant_id='t1', last_seen='2020-01-01' WHERE worker_id='worker-two'", &[]).unwrap();
    heartbeat_probe.batch("CREATE FUNCTION reject_native_heartbeat() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.worker_id='worker-two' THEN RAISE EXCEPTION 'test heartbeat commit'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_native_heartbeat AFTER UPDATE ON workers DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_native_heartbeat();").unwrap();
    let uncertain = client
        .post_json("/v1/agent/workers/worker-two/heartbeat", b"{}")
        .unwrap();
    assert_eq!(uncertain.status, 503);
    assert!(
        String::from_utf8(uncertain.body)
            .unwrap()
            .contains("heartbeat_outcome_unknown")
    );
    assert_eq!(
        heartbeat_probe
            .query(
                "SELECT last_seen::date::text FROM workers WHERE worker_id='worker-two'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("2020-01-01".into())]]
    );
    heartbeat_probe.batch("DROP TRIGGER reject_native_heartbeat ON workers; DROP FUNCTION reject_native_heartbeat();").unwrap();
    heartbeat_probe.batch("INSERT INTO tasks(id,title,prompt,status,tenant_id,metadata) VALUES ('http-claim','claim','Prompt','pending','t1','{}'),('http-claim-foreign','foreign','Prompt','pending','t2','{}');").unwrap();
    let claim_path = "/v1/agent/tasks/http-claim/claim";
    assert_eq!(anonymous.post_json(claim_path, b"{}").unwrap().status, 401);
    assert_eq!(client.get_json(claim_path).unwrap().status, 405);
    assert_eq!(client.post_json(claim_path, br#"{"worker_id":"worker-one"}"#).unwrap().status, 403);
    for invalid in [br#"{"lease_seconds":0}"#.as_slice(), br#"{"lease_seconds":3601}"#, br#"{"lease_seconds":1.5}"#, b"[]", b"invalid"] {
        assert_eq!(client.post_json(claim_path, invalid).unwrap().status, 422);
    }
    assert_eq!(client.post_json("/v1/agent/tasks/http-claim-foreign/claim", b"{}").unwrap().status, 403);
    let claimed = client.post_json(claim_path, br#"{"worker_id":"worker-two","lease_seconds":30,"tenant_id":"t2"}"#).unwrap();
    assert_eq!(claimed.status, 200, "{}", String::from_utf8_lossy(&claimed.body));
    let claimed = String::from_utf8(claimed.body).unwrap();
    assert!(claimed.contains("worker-two"));
    assert!(claimed.contains("http-claim"));
    assert_eq!(client.post_json(claim_path, b"{}").unwrap().status, 200);
    let worker_claim="/v1/worker/tasks/claim";
    assert_eq!(anonymous.post_json(worker_claim,br#"{"task_id":"http-claim"}"#).unwrap().status,401);
    assert_eq!(client.get_json(worker_claim).unwrap().status,405);
    for body in [br#"{}"#.as_slice(),br#"{"task_id":1}"#,br#"{"task_id":""}"#,br#"{"task_id":"http-claim","lease_seconds":0}"#] {
        assert_eq!(client.post_json(worker_claim,body).unwrap().status,422);
    }
    assert_eq!(client.post_json(claim_path,br#"{"task_id":"http-claim-foreign"}"#).unwrap().status,422);
    assert_eq!(client.post_json(worker_claim,br#"{"task_id":"http-claim-foreign"}"#).unwrap().status,403);
    assert_eq!(client.post_json(worker_claim,br#"{"task_id":"http-claim","worker_id":"other"}"#).unwrap().status,403);
    assert_eq!(client.post_json(&format!("{worker_claim}?worker_id=other"),br#"{"task_id":"http-claim"}"#).unwrap().status,422);
    let agent_claim=client.post_json(worker_claim,br#"{"task_id":"http-claim"}"#).unwrap();
    assert_eq!(agent_claim.status,200);
    let codetether_api::json::Value::Object(agent_claim)=codetether_api::json::parse(std::str::from_utf8(&agent_claim.body).unwrap()).unwrap() else {panic!("claim receipt");};
    assert_eq!(agent_claim["worker_id"],codetether_api::json::Value::String("worker-two".into()));
    assert_eq!(agent_claim["task_id"],codetether_api::json::Value::String("http-claim".into()));
    assert_eq!(agent_claim["tenant_id"],codetether_api::json::Value::String("t1".into()));
    assert!(matches!(&agent_claim["run_id"],codetether_api::json::Value::String(s) if !s.is_empty()));
    let mut mismatched=std::net::TcpStream::connect(address).unwrap();
    mismatched.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let body=r#"{"task_id":"http-claim"}"#;
    write!(mismatched,"POST {worker_claim} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer synthetic-test-credential\r\nX-Worker-ID: other\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
    assert_eq!(codetether_api::http::client::read_response(&mut std::io::BufReader::new(mismatched)).unwrap().status,403);
    assert_eq!(heartbeat_probe.query("SELECT status,worker_id,tenant_id FROM tasks WHERE id='http-claim'", &[]).unwrap().rows, vec![vec![Some("running".into()),Some("worker-two".into()),Some("t1".into())]]);
    let finish_path = "/v1/agent/tasks/http-claim/complete";
    let run_id = heartbeat_probe.query("SELECT id FROM task_runs WHERE task_id='http-claim'", &[]).unwrap().rows[0][0].clone().unwrap();
    let input_path = format!("/v1/agent/tasks/http-claim/input?run_id={run_id}");
    let input = client.get_json(&input_path).unwrap();
    assert_eq!(input.status, 200);
    assert!(String::from_utf8(input.body).unwrap().contains("Prompt"));
    assert_eq!(anonymous.get_json(&input_path).unwrap().status, 401);
    assert_eq!(client.post_json(&input_path, b"{}").unwrap().status, 405);
    assert_eq!(client.get_json("/v1/agent/tasks/http-claim/input?run_id=wrong").unwrap().status, 404);
    assert_eq!(client.get_json("/v1/agent/tasks/http-claim/input").unwrap().status, 422);
    let runs_path = codetether_api::postgres::worker_runs::PATH;
    let active_runs = client.get_json(runs_path).unwrap();
    assert_eq!(active_runs.status, 200);
    assert!(String::from_utf8(active_runs.body).unwrap().contains("http-claim"));
    assert_eq!(anonymous.get_json(runs_path).unwrap().status, 401);
    assert_eq!(client.post_json(runs_path, b"{}").unwrap().status, 405);
    for query in ["tenant_id=t2", "after=x&after=y", "after=%00", "after=%ff"] {
        assert_eq!(client.get_json(&format!("{runs_path}?{query}")).unwrap().status, 422);
    }

    let run_path = "/v1/agent/tasks/http-claim/run";
    assert_eq!(anonymous.get_json(run_path).unwrap().status, 401);
    assert_eq!(client.post_json(run_path, b"{}").unwrap().status, 405);
    for path in ["/v1/agent/tasks/http-claim-foreign/run", "/v1/agent/tasks/absent/run"] {
        assert_eq!(client.get_json(path).unwrap().status, 404);
    }
    let observed = client.get_json(run_path).unwrap();
    assert_eq!(observed.status, 200);
    assert!(String::from_utf8(observed.body).unwrap().contains(&run_id));
    heartbeat_probe.query("UPDATE tasks SET worker_id='worker-one' WHERE id='http-claim'", &[]).unwrap();
    assert_eq!(client.get_json(run_path).unwrap().status, 404);
    heartbeat_probe.query("UPDATE tasks SET worker_id='worker-two' WHERE id='http-claim'", &[]).unwrap();
    heartbeat_probe.batch("INSERT INTO task_runs(id,task_id,tenant_id,lease_owner,status,created_at,checkpoint) VALUES ('foreign-http-run','http-claim','t2','worker-two','running','2099-01-01','{\"private_marker\":true}');").unwrap();
    let observed = String::from_utf8(client.get_json(run_path).unwrap().body).unwrap();
    assert!(!observed.contains("private_marker"));
    assert!(!observed.contains("foreign-http-run"));
    heartbeat_probe.query("DELETE FROM task_runs WHERE id='foreign-http-run'", &[]).unwrap();
    let completion = format!(r#"{{"run_id":"{run_id}","status":"completed","result":"finished over HTTP","tenant_id":"t2"}}"#);
    let output_path = "/v1/agent/tasks/http-claim/output";
    let output = format!(r#"{{"run_id":"{run_id}","output":"live progress","event":{{"type":"tool_call"}}}}"#);
    assert_eq!(anonymous.post_json(output_path, output.as_bytes()).unwrap().status,401);
    assert_eq!(client.post_json(output_path, br#"{"output":"missing run"}"#).unwrap().status,422);
    assert_eq!(client.post_json(output_path, output.replace(&run_id,"stale-run").as_bytes()).unwrap().status,409);
    assert_eq!(client.post_json("/v1/agent/tasks/http-claim-foreign/output", output.as_bytes()).unwrap().status,403);
    assert_eq!(client.post_json(output_path, output.as_bytes()).unwrap().status,200);
    assert_eq!(anonymous.get_json(output_path).unwrap().status,401);
    assert_eq!(client.get_json("/v1/agent/tasks/http-claim-foreign/output").unwrap().status,404);
    assert_eq!(client.get_json(&format!("{output_path}?since=-1")).unwrap().status,422);
    let replay=client.get_json(output_path).unwrap();
    assert_eq!(replay.status,200,"{}",String::from_utf8_lossy(&replay.body));
    assert!(String::from_utf8(replay.body).unwrap().contains("live progress"));
    let replay=client.get_json(&format!("{output_path}?since=1")).unwrap();
    assert_eq!(replay.status,200);assert!(String::from_utf8(replay.body).unwrap().contains("\"outputs\":[]"));
    let stream_path = "/v1/agent/tasks/http-claim/output/stream";
    assert_eq!(anonymous.get_json(stream_path).unwrap().status,401);
    assert_eq!(client.get_json(&format!("{stream_path}?since=-1")).unwrap().status,422);
    assert_eq!(client.get_json("/v1/agent/tasks/http-claim-foreign/output/stream").unwrap().status,404);
    let mut live = open_output_stream(address,stream_path,None);
    assert!(read_output_frame(&mut live).contains("id: 1"));
    assert_eq!(client.post_json(output_path,output.replace("live progress","second output").as_bytes()).unwrap().status,200);
    assert!(read_output_frame(&mut live).contains("id: 2"));
    heartbeat_probe.batch("UPDATE tasks SET tenant_id='t2' WHERE id='http-claim'").unwrap();
    let mut revoked=String::new();live.read_to_string(&mut revoked).unwrap();assert!(!revoked.contains("event: done"));
    heartbeat_probe.batch("UPDATE tasks SET tenant_id='t1' WHERE id='http-claim'").unwrap();
    let renew_path = "/v1/agent/tasks/http-claim/renew";
    let renewal = format!(r#"{{"run_id":"{run_id}","lease_seconds":3600,"checkpoint_seq":1,"checkpoint":{{"cursor":7}}}}"#);
    assert_eq!(anonymous.post_json(renew_path, renewal.as_bytes()).unwrap().status, 401);
    assert_eq!(client.get_json(renew_path).unwrap().status, 405);
    assert_eq!(client.post_json(renew_path, b"{}").unwrap().status, 422);
    assert_eq!(client.post_json(renew_path, br#"{"run_id":"wrong"}"#).unwrap().status, 409);
    assert_eq!(client.post_json(renew_path, br#"{"worker_id":"forged"}"#).unwrap().status, 403);
    assert_eq!(client.post_json("/v1/agent/tasks/http-claim-foreign/renew", renewal.as_bytes()).unwrap().status, 403);
    let old_expiry = heartbeat_probe.query("SELECT lease_expires_at::text FROM task_runs WHERE id=$1", &[Some(&run_id)]).unwrap().rows;
    heartbeat_probe.batch("CREATE FUNCTION reject_http_renewal() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.task_id='http-claim' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_http_renewal AFTER UPDATE ON task_runs DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_http_renewal();").unwrap();
    let uncertain_renewal = client.post_json(renew_path, renewal.as_bytes()).unwrap();
    assert_eq!(uncertain_renewal.status, 503);
    assert!(String::from_utf8(uncertain_renewal.body).unwrap().contains("renewal_outcome_unknown"));
    assert_eq!(heartbeat_probe.query("SELECT lease_expires_at::text FROM task_runs WHERE id=$1", &[Some(&run_id)]).unwrap().rows, old_expiry);
    assert_eq!(heartbeat_probe.query("SELECT checkpoint_seq::text,checkpoint::text FROM task_runs WHERE id=$1", &[Some(&run_id)]).unwrap().rows, vec![vec![Some("0".into()),None]]);
    heartbeat_probe.batch("DROP TRIGGER reject_http_renewal ON task_runs; DROP FUNCTION reject_http_renewal();").unwrap();
    assert_eq!(client.post_json(renew_path, renewal.as_bytes()).unwrap().status, 200);
    assert_eq!(heartbeat_probe.query("SELECT checkpoint_seq::text,checkpoint->>'cursor' FROM task_runs WHERE id=$1", &[Some(&run_id)]).unwrap().rows, vec![vec![Some("1".into()),Some("7".into())]]);
    assert_eq!(client.post_json(renew_path, renewal.as_bytes()).unwrap().status, 409);
    for checkpoint in [r#""checkpoint_seq":2"#, r#""checkpoint":{}"#, r#""checkpoint_seq":0,"checkpoint":{}"#, r#""checkpoint_seq":2147483648,"checkpoint":{}"#, r#""checkpoint_seq":2,"checkpoint":[]"#] {
        let invalid = format!(r#"{{"run_id":"{run_id}",{checkpoint}}}"#);
        assert_eq!(client.post_json(renew_path, invalid.as_bytes()).unwrap().status, 422);
    }
    let heartbeat_path = "/v1/worker/tasks/heartbeat-extended";
    let heartbeat = format!(r#"{{"task_id":"http-claim","run_id":"{run_id}","worker_id":"worker-two","lease_extension_seconds":600,"checkpoint_seq":2,"checkpoint":{{"cursor":9}}}}"#);
    assert_eq!(anonymous.post_json(heartbeat_path, heartbeat.as_bytes()).unwrap().status, 401);
    assert_eq!(client.get_json(heartbeat_path).unwrap().status, 405);
    assert_eq!(client.post_json(heartbeat_path, br#"{"task_id":"http-claim"}"#).unwrap().status, 422);
    assert_eq!(client.post_json(heartbeat_path, heartbeat.replace("worker-two", "forged").as_bytes()).unwrap().status, 403);
    assert_eq!(client.post_json(heartbeat_path, heartbeat.replace("http-claim", "http-claim-foreign").as_bytes()).unwrap().status, 403);
    assert_eq!(client.post_json(heartbeat_path, heartbeat.replace(&run_id, "stale-run").as_bytes()).unwrap().status, 409);
    assert_eq!(client.post_json("/v1/agent/tasks/wrong/renew", heartbeat.as_bytes()).unwrap().status, 422);
    assert_eq!(client.post_json(heartbeat_path, heartbeat.replace("600", "600,\"lease_seconds\":600").as_bytes()).unwrap().status, 422);
    assert_eq!(client.post_json(heartbeat_path, heartbeat.as_bytes()).unwrap().status, 200);
    assert_eq!(client.post_json(heartbeat_path, heartbeat.as_bytes()).unwrap().status, 409);
    assert_eq!(client.post_json(renew_path, renewal.as_bytes()).unwrap().status, 409);
    assert_eq!(heartbeat_probe.query("SELECT (lease_expires_at-last_heartbeat_at = interval '600 seconds')::text FROM task_runs WHERE id=$1", &[Some(&run_id)]).unwrap().rows, vec![vec![Some("true".into())]]);
    let short_renewal = format!(r#"{{"run_id":"{run_id}","lease_seconds":1}}"#);
    assert_eq!(client.post_json(renew_path, short_renewal.as_bytes()).unwrap().status, 200);
    let observed = client.get_json(run_path).unwrap();
    assert_eq!(observed.status, 200);
    let codetether_api::json::Value::Object(observed) = codetether_api::json::parse(std::str::from_utf8(&observed.body).unwrap()).unwrap() else { panic!("run snapshot"); };
    assert_eq!(observed["checkpoint_seq"], codetether_api::json::Value::from(2_u64));
    assert_eq!(observed["run_id"], codetether_api::json::Value::String(run_id.clone()));
    assert_eq!(heartbeat_probe.query("SELECT checkpoint_seq::text,checkpoint->>'cursor' FROM task_runs WHERE id=$1", &[Some(&run_id)]).unwrap().rows, vec![vec![Some("2".into()),Some("9".into())]]);
    assert_eq!(heartbeat_probe.query("SELECT (lease_expires_at-last_heartbeat_at = interval '600 seconds')::text FROM task_runs WHERE id=$1", &[Some(&run_id)]).unwrap().rows, vec![vec![Some("true".into())]]);
    assert_eq!(anonymous.post_json(finish_path, completion.as_bytes()).unwrap().status, 401);
    assert_eq!(client.get_json(finish_path).unwrap().status, 405);
    assert_eq!(client.post_json(finish_path, br#"{"worker_id":"worker-one"}"#).unwrap().status, 403);
    for invalid in [b"{}".as_slice(), b"[]", b"broken", br#"{"run_id":12,"status":"completed"}"#, br#"{"run_id":"wrong","status":"pending"}"#, br#"{"run_id":"wrong","status":"completed","result":{}}"#] {
        assert_eq!(client.post_json(finish_path, invalid).unwrap().status, 422);
    }
    assert_eq!(client.post_json(finish_path, br#"{"run_id":"wrong","status":"completed"}"#).unwrap().status, 409);
    assert_eq!(client.post_json("/v1/agent/tasks/http-claim-foreign/complete", completion.as_bytes()).unwrap().status, 403);
    heartbeat_probe.batch("CREATE FUNCTION reject_http_finish() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='http-claim' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_http_finish AFTER UPDATE ON tasks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_http_finish();").unwrap();
    let uncertain = client.post_json(finish_path, completion.as_bytes()).unwrap();
    assert_eq!(uncertain.status, 503);
    assert!(String::from_utf8(uncertain.body).unwrap().contains("completion_outcome_unknown"));
    assert!(!published.lock().unwrap().iter().any(|task| task.id() == "http-claim"));
    assert_eq!(heartbeat_probe.query("SELECT t.status,r.status FROM tasks t JOIN task_runs r ON r.task_id=t.id WHERE t.id='http-claim'", &[]).unwrap().rows, vec![vec![Some("running".into()),Some("running".into())]]);
    heartbeat_probe.batch("DROP TRIGGER reject_http_finish ON tasks; DROP FUNCTION reject_http_finish();").unwrap();
    let finished = client.post_json(finish_path, completion.as_bytes()).unwrap();
    assert_eq!(finished.status, 200, "{}", String::from_utf8_lossy(&finished.body));
    assert!(String::from_utf8(finished.body).unwrap().contains("completed"));
    let mut replay=open_output_stream(address,stream_path,None);let mut replayed=String::new();replay.read_to_string(&mut replayed).unwrap();
    assert!(replayed.contains("id: 1\n"));assert!(replayed.contains("id: 2\n"));assert!(replayed.contains("event: done"));
    let mut resumed=open_output_stream(address,&format!("{stream_path}?since=0"),Some("1"));let mut body=String::new();resumed.read_to_string(&mut body).unwrap();
    assert!(!body.contains("id: 1\n"));assert!(body.contains("id: 2\n"));assert!(body.contains("\"next_cursor\":2"));

    assert_eq!(heartbeat_probe.query("SELECT t.status,t.result,r.status,r.result_summary FROM tasks t JOIN task_runs r ON r.task_id=t.id WHERE t.id='http-claim'", &[]).unwrap().rows, vec![vec![Some("completed".into()),Some("finished over HTTP".into()),Some("completed".into()),Some("finished over HTTP".into())]]);
    assert_eq!(client.get_json(&input_path).unwrap().status, 404);
    heartbeat_probe.batch("INSERT INTO tasks(id,title,prompt,status,tenant_id,workspace_id,metadata) VALUES ('http-release','Release','Prompt','pending','t1','w1','{}');").unwrap();
    let claimed = client.post_json("/v1/agent/tasks/http-release/claim", b"{}").unwrap();
    assert_eq!(claimed.status, 200);
    let codetether_api::json::Value::Object(claimed) = codetether_api::json::parse(std::str::from_utf8(&claimed.body).unwrap()).unwrap() else { panic!("claim") };
    let release = codetether_api::json::encode(&codetether_api::json::Value::Object(codetether_api::json::Object::from([
        ("task_id".into(), codetether_api::json::Value::String("http-release".into())),
        ("run_id".into(), claimed["run_id"].clone()), ("status".into(), codetether_api::json::Value::String("failed".into())), ("error".into(), codetether_api::json::Value::String("provider currently overloaded".into())),
        ("session_id".into(), codetether_api::json::Value::String("s1".into())),
    ])));
    let foreign_release = release.replace("s1", "conflicting");
    assert_eq!(client.post_json("/v1/agent/tasks/http-release/release", foreign_release.as_bytes()).unwrap().status, 403);
    let worker_release = "/v1/worker/tasks/release";
    assert_eq!(anonymous.post_json(worker_release, release.as_bytes()).unwrap().status, 401);
    assert_eq!(client.get_json(worker_release).unwrap().status, 405);
    assert_eq!(client.post_json(worker_release, br#"{"task_id":"http-release","status":"completed"}"#).unwrap().status, 422);
    assert_eq!(client.post_json(worker_release, release.replace("http-release", "http-claim-foreign").as_bytes()).unwrap().status, 403);
    assert_eq!(client.post_json("/v1/agent/tasks/wrong/release", release.as_bytes()).unwrap().status, 422);
    assert_eq!(client.post_json("/v1/worker/tasks/release?worker_id=forged", release.as_bytes()).unwrap().status, 422);
    let released = client.post_json(worker_release, release.as_bytes()).unwrap();
    assert_eq!(released.status, 200);
    assert!(String::from_utf8(released.body).unwrap().contains("\"requeued\":true"));
    assert_eq!(heartbeat_probe.query("SELECT metadata->>'session_id',metadata->>'resume_session_id' FROM tasks WHERE id='http-release'", &[]).unwrap().rows, vec![vec![Some("s1".into()),Some("s1".into())]]);

    assert_eq!(client.post_json("/v1/agent/tasks/http-release/claim", b"{}").unwrap().status, 409);
    assert_eq!(client.post_json("/v1/agent/tasks/http-release/release", release.as_bytes()).unwrap().status, 403);

    assert_eq!(client.post_json(finish_path, completion.as_bytes()).unwrap().status, 409);
    let observed = client.get_json(run_path).unwrap();
    assert_eq!(observed.status, 200);
    let codetether_api::json::Value::Object(observed) = codetether_api::json::parse(std::str::from_utf8(&observed.body).unwrap()).unwrap() else { panic!("run snapshot"); };
    assert_eq!(observed["status"], codetether_api::json::Value::String("completed".into()));
    assert_eq!(observed["task_status"], codetether_api::json::Value::String("completed".into()));
    assert_eq!(observed["result"], codetether_api::json::Value::String("finished over HTTP".into()));
    assert_eq!(client.post_json(renew_path, renewal.as_bytes()).unwrap().status, 409);
    let events = published.lock().unwrap();
    let completion_events: Vec<_> = events.iter().filter(|task| task.id() == "http-claim").collect();
    assert_eq!(completion_events.len(), 1);
    let event = completion_events[0].to_value();
    let codetether_api::json::Value::Object(event) = event else { panic!("task event"); };
    assert_eq!(event["status"], codetether_api::json::Value::String("completed".into()));
    assert_eq!(event["result"], codetether_api::json::Value::String("finished over HTTP".into()));
    drop(events);
    let registered = client.post_json("/v1/agent/workers/register", br#"{"worker_id":"worker-two","name":"Native HTTP worker","workspaces":["untrusted-advertisement"],"agents":[{"name":"http-builder","description":"HTTP registered agent"}],"tenant_id":"t2"}"#).unwrap();
    assert_eq!(registered.status, 200);
    assert_eq!(db.connect().query("SELECT tenant_id FROM agent_definitions WHERE worker_id='worker-two' AND name='http-builder'",&[]).unwrap().rows,vec![vec![Some("t1".into())]]);
    assert_eq!(
        client
            .post_json(
                "/v1/agent/workers/register",
                br#"{"worker_id":"worker-one","name":"Forged"}"#
            )
            .unwrap()
            .status,
        403
    );
    assert_eq!(
        client
            .post_json(
                "/v1/agent/workers/register",
                br#"{"name":"Missing identity"}"#
            )
            .unwrap()
            .status,
        422
    );
    assert_eq!(
        client
            .get_json("/v1/agent/workers/register")
            .unwrap()
            .status,
        405
    );
    assert_eq!(
        anonymous
            .post_json("/v1/agent/workers/register", b"{}")
            .unwrap()
            .status,
        401
    );
    assert_eq!(
        client
            .get_json("/v1/agent/workers/worker-two/unregister")
            .unwrap()
            .status,
        405
    );
    assert_eq!(
        anonymous
            .post_json("/v1/agent/workers/worker-two/unregister", b"{}")
            .unwrap()
            .status,
        401
    );
    assert_eq!(
        client
            .post_json("/v1/agent/workers/listing-stale/unregister", b"{}")
            .unwrap()
            .status,
        403
    );
    let mut rest_probe = db.connect();
    rest_probe.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('rest-pending','t1','REST pending','REST execution content','pending'),('rest-running','t1','REST running','Running execution','running'),('rest-deferred','t1','REST commit failure','Deferred failure','pending');").unwrap();
    let task = client.get_json("/v1/agent/tasks/rest%2Dpending").unwrap();
    assert_eq!(task.status, 200);
    assert!(
        String::from_utf8(task.body)
            .unwrap()
            .contains("REST execution content")
    );
    assert_eq!(
        client
            .post_json("/v1/agent/tasks/rest-pending/cancel", b"{}")
            .unwrap()
            .status,
        200
    );
    assert_eq!(
        rest_probe
            .query("SELECT status FROM tasks WHERE id='rest-pending'", &[])
            .unwrap()
            .rows,
        vec![vec![Some("cancelled".into())]]
    );
    assert_eq!(
        client
            .post_json("/v1/agent/tasks/rest-pending/cancel", b"{}")
            .unwrap()
            .status,
        409
    );
    assert_eq!(
        client
            .post_json("/v1/agent/tasks/rest-running/cancel", b"{}")
            .unwrap()
            .status,
        409
    );
    assert_eq!(
        client
            .get_json("/v1/agent/tasks/runtime-mcp-foreign")
            .unwrap()
            .status,
        403
    );
    assert_eq!(
        client
            .get_json("/v1/agent/tasks/missing-execution")
            .unwrap()
            .status,
        403
    );
    assert_eq!(
        anonymous
            .get_json("/v1/agent/tasks/rest-pending")
            .unwrap()
            .status,
        401
    );
    assert_eq!(
        client
            .get_json("/v1/agent/tasks/rest-pending/cancel")
            .unwrap()
            .status,
        405
    );
    rest_probe.batch("CREATE FUNCTION reject_rest_cancel() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='rest-deferred' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_rest_cancel AFTER UPDATE ON tasks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_rest_cancel();").unwrap();
    let failed = client
        .post_json("/v1/agent/tasks/rest-deferred/cancel", b"{}")
        .unwrap();
    assert_eq!(failed.status, 503);
    assert!(
        String::from_utf8(failed.body)
            .unwrap()
            .contains("cancellation_outcome_unknown")
    );
    assert_eq!(
        rest_probe
            .query("SELECT status FROM tasks WHERE id='rest-deferred'", &[])
            .unwrap()
            .rows,
        vec![vec![Some("pending".into())]]
    );
    rest_probe
        .batch("DROP TRIGGER reject_rest_cancel ON tasks; DROP FUNCTION reject_rest_cancel();")
        .unwrap();
}

fn exercise_native_execution_http(
    db: &Database,
    user: codetether_api::json::Object,
    opa: std::net::SocketAddr,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        execution::AgentTask,
        http::Request,
        json::{self, Object, Value},
        mcp::{Discovery, dispatch::Endpoint},
        policy::{Opa, access::IdentityVerifier, input::RoleConfig},
        postgres::{execution_http, usage},
        protocol::rpc::tasks::AccessError,
    };
    use std::cell::Cell;
    struct Identity(Object);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(self.0.clone())
        }
    }
    let identity = Identity(user);
    let opa = Opa::new(opa).unwrap();
    let roles = RoleConfig::default();
    let discovery = Discovery {
        name: "CodeTether".into(),
        version: "test".into(),
        capabilities: Object::new(),
        instructions: None,
    };
    let endpoint = Endpoint {
        identity: &identity,
        opa: &opa,
        roles: &roles,
        discovery: &discovery,
        allowed_origins: &[],
    };
    let config = usage::Config {
        password: db.password(), endpoint: db.endpoint(),
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    let mut probe = db.connect();
    probe.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('native-mcp-own','t1','Native MCP','Persisted prompt','pending'),('native-mcp-foreign','t2','Foreign MCP','Secret prompt','pending');").unwrap();
    let request = |name: &str, arguments: &str| {
        Request {
        method: "POST".into(), target: "/mcp".into(), trailers: vec![],
        headers: [("content-type", "application/json"), ("mcp-protocol-version", "2026-07-28"), ("mcp-method", "tools/call"), ("mcp-name", name)].into_iter().map(|(name, value)| codetether_api::http::Header { name: name.into(), value: value.as_bytes().to_vec() }).collect(),
        body: format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{name}","arguments":{arguments},"_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{{}}}}}}}}"#).into_bytes(),
    }
    };
    let calls = Cell::new(0);
    let publish = |task: &AgentTask| {
        calls.set(calls.get() + 1);
        // A separate connection observes the commit before notification.
        assert_eq!(
            db.connect()
                .query("SELECT status FROM tasks WHERE id='native-mcp-own'", &[])
                .unwrap()
                .rows,
            vec![vec![Some("cancelled".into())]]
        );
        assert!(json::encode(&task.to_value()).contains("native-mcp-own"));
        Err::<(), ()>(())
    };
    let read = execution_http::handle(
        &endpoint,
        &request("get_task", r#"{"task_id":"native-mcp-own"}"#),
        &config,
        publish,
        now,
    );
    assert_eq!(read.status, 200);
    assert!(
        String::from_utf8(read.body)
            .unwrap()
            .contains("Persisted prompt")
    );
    let foreign = execution_http::handle(
        &endpoint,
        &request("get_task", r#"{"task_id":"native-mcp-foreign"}"#),
        &config,
        publish,
        now,
    );
    assert_eq!(foreign.status, 403);
    let list = execution_http::handle(
        &endpoint,
        &request("list_tasks", "{}"),
        &config,
        publish,
        now,
    );
    assert_eq!(list.status, 200);
    assert!(
        !String::from_utf8(list.body)
            .unwrap()
            .contains("Secret prompt")
    );
    let cancel = request("cancel_task", r#"{"task_id":"native-mcp-own"}"#);
    let result = execution_http::handle(&endpoint, &cancel, &config, publish, now);
    assert_eq!(result.status, 200);
    assert!(
        result
            .headers
            .contains(&("X-CodeTether-Publication-Errors".into(), "1".into()))
    );
    assert!(
        result
            .headers
            .contains(&("Cache-Control".into(), "no-store".into()))
    );
    let repeated = execution_http::handle(&endpoint, &cancel, &config, publish, now);
    assert_eq!(repeated.status, 200);
    assert_eq!(calls.get(), 1);
    let Value::Object(body) = json::parse(std::str::from_utf8(&repeated.body).unwrap()).unwrap()
    else {
        panic!()
    };
    let Value::Object(result) = &body["result"] else {
        panic!()
    };
    assert_eq!(result["isError"], Value::Bool(true));
    let unavailable = usage::Config {
        password: db.password(), endpoint: codetether_api::postgres::usage::Endpoint::Unix(db.dir.join("missing-socket")),
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(1),
    };
    let mut discover = request("get_task", "{}");
    discover.headers.retain(|header| header.name != "mcp-name");
    discover
        .headers
        .iter_mut()
        .find(|header| header.name == "mcp-method")
        .unwrap()
        .value = b"server/discover".to_vec();
    discover.body = br#"{"jsonrpc":"2.0","id":2,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#.to_vec();
    assert_eq!(
        execution_http::handle(&endpoint, &discover, &unavailable, publish, now).status,
        200
    );
    let mut denied_origin = request("get_task", r#"{"task_id":"native-mcp-own"}"#);
    denied_origin.headers.push(codetether_api::http::Header {
        name: "origin".into(),
        value: b"https://untrusted.example".to_vec(),
    });
    assert_eq!(
        execution_http::handle(&endpoint, &denied_origin, &unavailable, publish, now).status,
        403
    );
}

fn exercise_native_tenant_lookup(db: &Database, user: &codetether_api::json::Object) {
    use codetether_api::{
        http::Request,
        json::{self, Object, Value},
        policy::{access::IdentityVerifier, input::RoleConfig},
        postgres::{tenant_http, usage},
        protocol::rpc::tasks::AccessError,
    };
    struct Identity(Object);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(self.0.clone())
        }
    }
    let roles = RoleConfig::default();
    let config = usage::Config {
        password: db.password(), endpoint: db.endpoint(),
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    let request = Request {
        method: "GET".into(),
        target: "/v1/tenants/me?tenant_id=t2&realm_name=r2".into(),
        headers: vec![],
        trailers: vec![],
        body: br#"{"tenant_id":"t2"}"#.to_vec(),
    };
    for (id, realm, expected) in [
        (Some("t1"), Some("r2"), Some("t1")),
        (Some("missing"), Some("r1"), Some("t1")),
        (None, Some("r2"), Some("t2")),
        (None, None, None),
        (Some("t1' OR true --"), None, None),
        (None, Some("missing"), None),
    ] {
        let mut user = user.clone();
        user.insert(
            "tenant_id".into(),
            id.map(|s| Value::String(s.into())).unwrap_or(Value::Null),
        );
        user.insert(
            "realm_name".into(),
            realm
                .map(|s| Value::String(s.into()))
                .unwrap_or(Value::Null),
        );
        let result = tenant_http::handle(&request, &Identity(user), &config, &roles).unwrap();
        assert!(
            result
                .headers
                .contains(&("Cache-Control".into(), "no-store".into()))
        );
        if let Some(expected) = expected {
            assert_eq!(result.status, 200);
            let Value::Object(tenant) =
                json::parse(std::str::from_utf8(&result.body).unwrap()).unwrap()
            else {
                panic!()
            };
            assert_eq!(tenant["id"], Value::String(expected.into()));
            assert_eq!(tenant.len(), 8);
        } else {
            assert_eq!(result.status, 404);
        }
    }
    let unavailable = usage::Config {
        password: db.password(), endpoint: codetether_api::postgres::usage::Endpoint::Unix(db.dir.join("missing-socket")),
        ..config
    };
    assert_eq!(
        tenant_http::handle(&request, &Identity(user.clone()), &unavailable, &roles)
            .unwrap()
            .status,
        503
    );
    let mut invalid = user.clone();
    invalid.insert("realm_name".into(), Value::Array(vec![]));
    assert_eq!(
        tenant_http::handle(&request, &Identity(invalid), &unavailable, &roles)
            .unwrap()
            .status,
        401
    );
    db.connect()
        .query("UPDATE tenants SET plan=NULL WHERE id='t1'", &[])
        .unwrap();
    let config = usage::Config {
        password: db.password(), endpoint: db.endpoint(),
        ..unavailable
    };
    assert_eq!(
        tenant_http::handle(&request, &Identity(user.clone()), &config, &roles)
            .unwrap()
            .status,
        503
    );
    db.connect()
        .query("UPDATE tenants SET plan='free' WHERE id='t1'", &[])
        .unwrap();
}

fn exercise_worker_registration(db: &Database, now: &codetether_api::timestamp::Timestamp) {
    use codetether_api::{
        conversations::worker_sync::WorkerIdentity,
        json::{self, Object, Value},
        postgres::{
            usage,
            worker_registration::{self, Error, Registration},
        },
    };
    let config = usage::Config {
        password: db.password(), endpoint: db.endpoint(),
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    let identity = WorkerIdentity {
        id: "native-registration".into(),
        tenant: "t1".into(),
    };
    let Value::Object(agent) = json::parse(r#"{"id":"native-registration-agent","name":"builder","description":"Initial agent","model":"provider/model","max_steps":10}"#).unwrap() else { panic!() };
    let mut registration = Registration {
        name: "harvester-native".into(),
        capabilities: vec![" git-clone ".into(), "git-clone".into()],
        hostname: Some("local-test".into()),
        models: vec![Object::from([("id".into(), Value::String("model".into()))])],
        global_workspace_id: None,
        workspaces: vec!["advertised-only".into()],
        agents: vec![agent],
    };
    let first = worker_registration::register(&config, &identity, &registration, now).unwrap();
    let Value::Array(capabilities) = &first["capabilities"] else {
        panic!()
    };
    assert_eq!(
        capabilities
            .iter()
            .filter(|cap| **cap == Value::String("git-clone".into()))
            .count(),
        1
    );
    assert!(capabilities.contains(&Value::String("persistent-workspace".into())));
    let mut probe = db.connect();
    assert_eq!(
        probe
            .query(
                "SELECT tenant_id FROM agent_definitions WHERE id='native-registration-agent'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("t1".into())]]
    );
    assert_eq!(
        probe
            .query(
                "SELECT count(*)::text FROM workspaces WHERE id='advertised-only'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    registration.name = "Updated worker".into();
    registration.agents[0].insert("description".into(), Value::String("Updated agent".into()));
    let updated = worker_registration::register(&config, &identity, &registration, now).unwrap();
    assert_eq!(first["registered_at"], updated["registered_at"]);
    assert_eq!(
        probe
            .query(
                "SELECT description FROM agent_definitions WHERE id='native-registration-agent'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("Updated agent".into())]]
    );
    let foreign = WorkerIdentity {
        id: identity.id.clone(),
        tenant: "t2".into(),
    };
    assert_eq!(
        worker_registration::register(&config, &foreign, &registration, now),
        Err(Error::Forbidden)
    );
    probe
        .query(
            "UPDATE agent_definitions SET tenant_id='t2' WHERE id='native-registration-agent'",
            &[],
        )
        .unwrap();
    registration.name = "Must roll back".into();
    assert_eq!(
        worker_registration::register(&config, &identity, &registration, now),
        Err(Error::Forbidden)
    );
    assert_eq!(
        probe
            .query(
                "SELECT name FROM workers WHERE worker_id='native-registration'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("Updated worker".into())]]
    );
    probe
        .query(
            "UPDATE agent_definitions SET tenant_id='t1' WHERE id='native-registration-agent'",
            &[],
        )
        .unwrap();
    probe.batch("CREATE FUNCTION reject_native_registration() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.worker_id='native-registration' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_native_registration AFTER UPDATE ON workers DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_native_registration();").unwrap();
    registration.agents[0].insert(
        "description".into(),
        Value::String("Must also roll back".into()),
    );
    assert_eq!(
        worker_registration::register(&config, &identity, &registration, now),
        Err(Error::OutcomeUnknown)
    );
    assert_eq!(
        probe
            .query(
                "SELECT description FROM agent_definitions WHERE id='native-registration-agent'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("Updated agent".into())]]
    );
    probe.batch("DROP TRIGGER reject_native_registration ON workers; DROP FUNCTION reject_native_registration();").unwrap();
    registration.agents.push(registration.agents[0].clone());
    assert_eq!(
        worker_registration::register(&config, &identity, &registration, now),
        Err(Error::Invalid)
    );
}

fn exercise_worker_unregistration(db: &Database, now: &codetether_api::timestamp::Timestamp) {
    use codetether_api::{
        conversations::worker_sync,
        http::Request,
        postgres::{usage, worker_unregister},
        workers::{ConnectedRegistry, Registration},
    };
    struct Identity;
    impl worker_sync::IdentityVerifier for Identity {
        fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
            Ok(worker_sync::WorkerIdentity {
                id: "unregister-worker".into(),
                tenant: "t1".into(),
            })
        }
    }
    let config = usage::Config {
        password: db.password(), endpoint: db.endpoint(),
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    let registry = ConnectedRegistry::new(2, 8).unwrap();
    let (_, _stream) = registry
        .connect(
            Registration {
                tenant: "t1".into(),
                id: "unregister-worker".into(),
                agent_name: "test".into(),
                codebases: vec![],
                capabilities: vec![],
            },
            now,
            None,
        )
        .unwrap();
    let request = Request {
        method: "POST".into(),
        target: "/v1/agent/workers/unregister-worker/unregister".into(),
        headers: vec![],
        trailers: vec![],
        body: vec![],
    };
    let call = || worker_unregister::handle(&request, &Identity, &config, &registry).unwrap();
    let mut probe = db.connect();
    probe.batch("INSERT INTO workers(worker_id,name,tenant_id) VALUES ('unregister-worker','Removal test','t1'); INSERT INTO workspaces(id,name,path,tenant_id,worker_id) VALUES ('unregister-owned','Owned','/unregister-owned','t1','unregister-worker'),('unregister-foreign','Foreign','/unregister-foreign','t2','unregister-worker'); INSERT INTO agent_definitions(id,name,tenant_id,worker_id) VALUES ('unregister-agent','Removal agent','t1','unregister-worker');").unwrap();
    assert_eq!(call().status, 409);
    assert_eq!(registry.snapshot("t1").unwrap().len(), 1);
    probe
        .query("DELETE FROM workspaces WHERE id='unregister-foreign'", &[])
        .unwrap();
    probe.batch("CREATE FUNCTION reject_native_unregister() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF OLD.worker_id='unregister-worker' THEN RAISE EXCEPTION 'test'; END IF; RETURN OLD; END $$; CREATE CONSTRAINT TRIGGER reject_native_unregister AFTER DELETE ON workers DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_native_unregister();").unwrap();
    let failed = call();
    assert_eq!(failed.status, 503);
    assert!(
        String::from_utf8(failed.body)
            .unwrap()
            .contains("unregister_outcome_unknown")
    );
    assert_eq!(
        probe
            .query(
                "SELECT worker_id FROM workspaces WHERE id='unregister-owned'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("unregister-worker".into())]]
    );
    assert_eq!(
        probe
            .query(
                "SELECT id FROM agent_definitions WHERE id='unregister-agent'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("unregister-agent".into())]]
    );
    assert_eq!(registry.snapshot("t1").unwrap().len(), 1);
    probe.batch("DROP TRIGGER reject_native_unregister ON workers; DROP FUNCTION reject_native_unregister();").unwrap();
    assert_eq!(call().status, 200);
    assert!(registry.snapshot("t1").unwrap().is_empty());
    assert_eq!(
        probe
            .query(
                "SELECT worker_id FROM workspaces WHERE id='unregister-owned'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![None]]
    );
    assert!(
        probe
            .query(
                "SELECT id FROM agent_definitions WHERE id='unregister-agent'",
                &[]
            )
            .unwrap()
            .rows
            .is_empty()
    );
    assert_eq!(call().status, 404);
    probe.query("INSERT INTO workers(worker_id,name,tenant_id) VALUES ('unregister-worker','Foreign owner','t2')",&[]).unwrap();
    assert_eq!(call().status, 404);
    assert_eq!(
        probe
            .query(
                "SELECT tenant_id FROM workers WHERE worker_id='unregister-worker'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("t2".into())]]
    );
}

fn exercise_native_claim(db: &Database, now: &codetether_api::timestamp::Timestamp) {
    use codetether_api::{
        conversations::worker_sync::WorkerIdentity,
        json::Value,
        postgres::{
            execution_claim::{Error, claim},
            usage,
        },
    };
    let config = usage::Config {
        password: db.password(), endpoint: db.endpoint(),
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    let a = WorkerIdentity {
        id: "claim-a".into(),
        tenant: "t1".into(),
    };
    let b = WorkerIdentity {
        id: "claim-b".into(),
        tenant: "t1".into(),
    };
    let mut probe = db.connect();
    probe.batch("INSERT INTO workers(worker_id,name,tenant_id,capabilities) VALUES ('claim-a','runner','t1','[\"build\"]'),('claim-b','runner','t1','[\"build\"]');
        INSERT INTO tasks(id,tenant_id,title,prompt,status,metadata) VALUES
        ('claim-first','t1','Claim','Prompt','pending','{}'),('claim-race','t1','Race','Prompt','pending','{}'),
        ('claim-checkpoint','t1','Checkpoint','Prompt','pending','{}'),('claim-rollback','t1','Rollback','Prompt','pending','{}'),
        ('claim-pinned','t1','Pinned','Prompt','pending','{\"target_worker_id\":\"claim-b\"}'),
        ('claim-caps','t1','GPU','Prompt','pending','{\"required_capabilities\":[\"gpu\"]}'),
        ('claim-foreign','t2','Foreign','Prompt','pending','{}');
        INSERT INTO task_runs(id,task_id,tenant_id,status,checkpoint,checkpoint_seq) VALUES ('claim-checkpoint-run','claim-checkpoint',NULL,'queued','{\"cursor\":7}',3);").unwrap();
    probe.batch("INSERT INTO workspaces(id,name,path,tenant_id,worker_id) VALUES ('claim-owned','Owned','/claim-owned','t1','claim-a'),('claim-other','Other','/claim-other','t1','claim-b'),('claim-foreign-workspace','Foreign','/claim-foreign','t2',NULL);
        INSERT INTO tasks(id,tenant_id,title,prompt,status,workspace_id) VALUES ('claim-owned-task','t1','Owned','Prompt','pending','claim-owned'),('claim-other-task','t1','Other','Prompt','pending','claim-other'),('claim-foreign-workspace-task','t1','Foreign','Prompt','pending','claim-foreign-workspace');").unwrap();
    assert!(claim(&config, &a, "claim-owned-task", 600, now).is_ok());
    for id in ["claim-other-task", "claim-foreign-workspace-task"] {
        assert_eq!(claim(&config, &a, id, 600, now), Err(Error::Forbidden));
    }
    for task in ["claim-pinned", "claim-caps", "claim-foreign"] {
        assert_eq!(claim(&config, &a, task, 600, now), Err(Error::Forbidden));
    }
    let receipt = claim(&config, &a, "claim-first", 600, now).unwrap();
    assert_eq!(receipt["lease_owner"], Value::String("claim-a".into()));
    assert_eq!(
        probe
            .query(
                "SELECT status,worker_id FROM tasks WHERE id='claim-first'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("running".into()), Some("claim-a".into())]]
    );
    assert_eq!(
        claim(&config, &a, "claim-first", 600, now).unwrap()["run_id"],
        receipt["run_id"]
    );
    assert_eq!(
        claim(&config, &b, "claim-first", 600, now),
        Err(Error::Conflict)
    );
    let checkpoint = claim(&config, &a, "claim-checkpoint", 600, now).unwrap();
    assert_eq!(checkpoint["checkpoint_seq"], Value::from(3_u64));
    assert_eq!(checkpoint["tenant_id"], Value::String("t1".into()));
    assert!(
        matches!(&checkpoint["checkpoint"],Value::Object(v) if v["cursor"]==Value::from(7_u64))
    );
    let Value::String(checkpoint_run) = &checkpoint["run_id"] else { panic!("run id"); };
    let saved_progress = codetether_api::json::Object::from([("cursor".into(), Value::from(8_u64))]);
    let save = codetether_api::postgres::execution_renew::Checkpoint { sequence: 4, data: &saved_progress };
    codetether_api::postgres::execution_renew::renew_with_checkpoint(&config, &a, "claim-checkpoint", checkpoint_run, 600, now, Some(&save)).unwrap();
    assert_eq!(codetether_api::postgres::execution_renew::renew_with_checkpoint(&config, &b, "claim-checkpoint", checkpoint_run, 600, now, Some(&save)), Err(Error::Forbidden));
    probe
        .query(
            "UPDATE task_runs SET lease_expires_at='2025-01-01' WHERE task_id='claim-checkpoint'",
            &[],
        )
        .unwrap();
    assert_eq!(
        claim(&config, &b, "claim-checkpoint", 600, now).unwrap()["run_id"],
        checkpoint["run_id"]
    );
    let reclaimed = claim(&config, &b, "claim-checkpoint", 600, now).unwrap();
    assert_eq!(reclaimed["checkpoint_seq"], Value::from(4_u64));
    assert_eq!(reclaimed["checkpoint"], Value::Object(saved_progress));
    let barrier = std::sync::Barrier::new(2);
    let outcomes = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            barrier.wait();
            claim(&config, &a, "claim-race", 600, now)
        });
        let second = scope.spawn(|| {
            barrier.wait();
            claim(&config, &b, "claim-race", 600, now)
        });
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(outcomes.iter().filter(|v| v.is_ok()).count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|v| matches!(v, Err(Error::Conflict)))
            .count(),
        1
    );
    assert_eq!(
        probe
            .query(
                "SELECT count(*)::text FROM task_runs WHERE task_id='claim-race'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("1".into())]]
    );
    probe.batch("CREATE FUNCTION reject_native_claim() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='claim-rollback' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_native_claim AFTER UPDATE ON tasks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_native_claim();").unwrap();
    assert_eq!(
        claim(&config, &a, "claim-rollback", 600, now),
        Err(Error::OutcomeUnknown)
    );
    assert_eq!(
        probe
            .query(
                "SELECT status,worker_id FROM tasks WHERE id='claim-rollback'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("pending".into()), None]]
    );
    assert_eq!(
        probe
            .query(
                "SELECT count(*)::text FROM task_runs WHERE task_id='claim-rollback'",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    probe
        .batch("DROP TRIGGER reject_native_claim ON tasks; DROP FUNCTION reject_native_claim();")
        .unwrap();
    use codetether_api::postgres::execution_finish::{Completion, finish};
    let Value::String(run_id) = &receipt["run_id"] else { panic!("run id"); };
    let mut completion = Completion { task: "claim-first", run: run_id, status: "completed", result: Some("done"), error: None };
    assert_eq!(finish(&config, &b, &completion, now), Err(Error::Forbidden));
    completion.run = "missing-run";
    assert_eq!(finish(&config, &a, &completion, now), Err(Error::Conflict));
    completion.run = run_id;
    completion.status = "pending";
    assert_eq!(finish(&config, &a, &completion, now), Err(Error::Invalid));
    completion.status = "completed";
    probe.batch("CREATE FUNCTION reject_native_finish() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='claim-first' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_native_finish AFTER UPDATE ON tasks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_native_finish();").unwrap();
    assert_eq!(finish(&config, &a, &completion, now), Err(Error::OutcomeUnknown));
    assert_eq!(probe.query("SELECT t.status,r.status FROM tasks t JOIN task_runs r ON r.task_id=t.id WHERE t.id='claim-first'", &[]).unwrap().rows, vec![vec![Some("running".into()),Some("running".into())]]);
    probe.batch("DROP TRIGGER reject_native_finish ON tasks; DROP FUNCTION reject_native_finish();").unwrap();
    let publication_count = std::cell::Cell::new(0);
    let outcome = codetether_api::postgres::execution_finish::finish_and_publish(
        &config, &a, &completion, now, &|task: &codetether_api::execution::AgentTask| {
            // A separate connection sees completion: publication is after COMMIT.
            assert_eq!(db.connect().query("SELECT status FROM tasks WHERE id=$1", &[Some(task.id())]).unwrap().rows, vec![vec![Some("completed".into())]]);
            publication_count.set(publication_count.get() + 1);
            Ok::<(), ()>(())
        },
    ).unwrap();
    assert_eq!(publication_count.get(), 1);
    assert_eq!(outcome.publication, Ok(()));
    let finished = outcome.receipt;
    assert_eq!(finished["status"], Value::String("completed".into()));
    assert_eq!(probe.query("SELECT t.status,t.result,r.status,r.result_summary,r.lease_expires_at::text FROM tasks t JOIN task_runs r ON r.task_id=t.id WHERE t.id='claim-first'", &[]).unwrap().rows, vec![vec![Some("completed".into()),Some("done".into()),Some("completed".into()),Some("done".into()),None]]);
    assert_eq!(finish(&config, &a, &completion, now), Err(Error::Conflict));
    let Value::String(checkpoint_id) = &checkpoint["run_id"] else { panic!("run id"); };
    completion.task = "claim-checkpoint";
    completion.run = checkpoint_id;
    assert_eq!(finish(&config, &a, &completion, now), Err(Error::Forbidden));
    assert_eq!(codetether_api::postgres::execution_renew::renew(&config, &a, "claim-checkpoint", checkpoint_id, 600, now), Err(Error::Forbidden));
    probe.query("UPDATE task_runs SET lease_expires_at='2025-01-01' WHERE id=$1", &[Some(checkpoint_id)]).unwrap();
    assert_eq!(codetether_api::postgres::execution_renew::renew(&config, &b, "claim-checkpoint", checkpoint_id, 600, now), Err(Error::Conflict));
    assert_eq!(finish(&config, &b, &completion, now), Err(Error::Conflict));
    claim(&config, &b, "claim-checkpoint", 600, now).unwrap();
    completion.status = "failed";
    completion.result = None;
    completion.error = Some("execution failed");
    assert_eq!(finish(&config, &b, &completion, now).unwrap()["status"], Value::String("failed".into()));
    // Total execution deadlines cannot be extended by heartbeats or reclaims.
    use codetether_api::{postgres::execution_renew::renew, timestamp::Timestamp};
    let time = |raw: &str| Timestamp::from_value(&Value::String(raw.into())).unwrap();
    probe.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('deadline-short','t1','Short','Prompt','pending'),('deadline-long','t1','Long','Prompt','pending'),('deadline-null','t1','Null','Prompt','pending'); INSERT INTO task_runs(id,task_id,tenant_id,status,task_timeout_seconds) VALUES ('run-short','deadline-short','t1','queued',60),('run-long','deadline-long','t1','queued',7200),('run-null','deadline-null','t1','queued',NULL);").unwrap();
    probe.batch("INSERT INTO autonomous_decisions(id,tenant_id,source,decision_type,task_id) VALUES ('timeout-audit','t1','perpetual_loop','dispatch_iteration','deadline-short');").unwrap();
    let short = claim(&config, &a, "deadline-short", 3600, now).unwrap();
    assert_eq!(short["lease_expires_at"], short["execution_deadline"]);
    let before = time("2026-01-03T00:00:59Z");
    let boundary = time("2026-01-03T00:01:00Z");
    let renewed = renew(&config, &a, "deadline-short", "run-short", 3600, &before).unwrap();
    assert_eq!(renewed["lease_expires_at"], short["execution_deadline"]);
    assert_eq!(renew(&config, &a, "deadline-short", "run-short", 3600, &boundary), Err(Error::Conflict));
    assert_eq!(claim(&config, &a, "deadline-short", 3600, &boundary), Err(Error::Conflict));
    completion.task = "deadline-short";
    completion.run = "run-short";
    assert_eq!(finish(&config, &a, &completion, &boundary), Err(Error::Conflict));
    // Even legacy rows whose lease exceeds the deadline cannot write afterward.
    probe.query("UPDATE task_runs SET lease_expires_at='2099-01-01' WHERE id='run-short'", &[]).unwrap();
    assert_eq!(renew(&config, &a, "deadline-short", "run-short", 3600, &boundary), Err(Error::Conflict));
    assert_eq!(finish(&config, &a, &completion, &boundary), Err(Error::Conflict));
    let defaulted = claim(&config, &a, "deadline-null", 3600, now).unwrap();
    assert_eq!(defaulted["lease_expires_at"], defaulted["execution_deadline"]);
    assert_eq!(probe.query("SELECT EXTRACT(EPOCH FROM (lease_expires_at-started_at))::integer::text FROM task_runs WHERE id='run-null'", &[]).unwrap().rows, vec![vec![Some("600".into())]]);
    let long = claim(&config, &a, "deadline-long", 3600, now).unwrap();
    assert_ne!(long["lease_expires_at"], long["execution_deadline"]);
    let extended = renew(&config, &a, "deadline-long", "run-long", 3600, &time("2026-01-03T00:59:00Z")).unwrap();
    assert_eq!(extended["execution_deadline"], long["execution_deadline"]);
    assert_ne!(extended["lease_expires_at"], long["lease_expires_at"]);
    probe.query("UPDATE task_runs SET lease_expires_at='2025-01-01' WHERE id='run-long'", &[]).unwrap();
    let reclaimed = claim(&config, &b, "deadline-long", 3600, &time("2026-01-03T01:59:00Z")).unwrap();
    assert_eq!(reclaimed["execution_deadline"], long["execution_deadline"]);
    assert_eq!(reclaimed["lease_expires_at"], long["execution_deadline"]);
    use codetether_api::postgres::execution_timeout::{Report, sweep};
    probe.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('timeout-foreign','t2','Foreign','Prompt','running'),('timeout-ambiguous','t1','Ambiguous','Prompt','running'); INSERT INTO task_runs(id,task_id,tenant_id,status,started_at,task_timeout_seconds) VALUES ('timeout-foreign-run','timeout-foreign','t2','running','2020-01-01',60),('timeout-multi-one','timeout-ambiguous','t1','running','2020-01-01',60),('timeout-multi-two','timeout-ambiguous','t1','queued',NULL,60);").unwrap();
    probe.batch(r#"INSERT INTO perpetual_loops(id,tenant_id,persona_slug,state) VALUES ('timeout-loop','t1','test','{"original":true}'); INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,task_id) VALUES ('timeout-iteration','timeout-loop',1,'deadline-short'); UPDATE tasks SET metadata='{"perpetual_loop_id":"timeout-loop"}' WHERE id='deadline-short';"#).unwrap();
    let publications = std::cell::Cell::new(0);
    let publish = |task: &codetether_api::execution::AgentTask| {
        assert_eq!(db.connect().query("SELECT status FROM tasks WHERE id=$1", &[Some(task.id())]).unwrap().rows, vec![vec![Some("failed".into())]]);
        publications.set(publications.get() + 1);
        Err::<(), ()>(())
    };
    assert_eq!(sweep(&config, "t1", &boundary, 0, &publish), Err(Error::Invalid));
    // Locked tasks are skipped; the scheduler can inspect them on a later pass.
    probe.query("BEGIN", &[]).unwrap();
    probe.query("SELECT id FROM tasks WHERE id='deadline-short' FOR UPDATE", &[]).unwrap();
    assert_eq!(sweep(&config, "t1", &boundary, 10, &publish).unwrap(), Report { expired: 0, publication_failed: 0, loop_feedback_failed: 0, uncertain_feedback: false });
    probe.query("ROLLBACK", &[]).unwrap();
    probe.batch("CREATE FUNCTION reject_timeout() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='deadline-short' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_timeout AFTER UPDATE ON tasks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_timeout();").unwrap();
    assert_eq!(sweep(&config, "t1", &boundary, 10, &publish), Err(Error::OutcomeUnknown));
    assert_eq!(publications.get(), 0);
    assert_eq!(probe.query("SELECT completed_at::text FROM perpetual_loop_iterations WHERE id='timeout-iteration'", &[]).unwrap().rows,vec![vec![None]]);

    assert_eq!(probe.query("SELECT t.status,r.status FROM tasks t JOIN task_runs r ON r.task_id=t.id WHERE t.id='deadline-short'", &[]).unwrap().rows, vec![vec![Some("running".into()),Some("running".into())]]);
    probe.batch("DROP TRIGGER reject_timeout ON tasks; DROP FUNCTION reject_timeout();").unwrap();
    assert_eq!(sweep(&config, "t1", &boundary, 1, &publish).unwrap(), Report { expired: 1, publication_failed: 1, loop_feedback_failed: 0, uncertain_feedback: false });
    assert_eq!(publications.get(), 1);
    assert_eq!(probe.query("SELECT state->>'_failed' FROM perpetual_loops WHERE id='timeout-loop'", &[]).unwrap().rows,vec![vec![Some("true".into())]]);
    assert_eq!(probe.query("SELECT outcome FROM autonomous_decisions WHERE id='timeout-audit'",&[]).unwrap().rows,vec![vec![Some("failed".into())]]);

    assert_eq!(sweep(&config, "t1", &boundary, 10, &publish).unwrap(), Report { expired: 0, publication_failed: 0, loop_feedback_failed: 0, uncertain_feedback: false });
    assert_eq!(probe.query("SELECT status,last_error,lease_expires_at::text FROM task_runs WHERE id='run-short'", &[]).unwrap().rows, vec![vec![Some("failed".into()),Some("Execution deadline exceeded".into()),None]]);
    assert_eq!(probe.query("SELECT status FROM tasks WHERE id IN ('timeout-foreign','timeout-ambiguous') ORDER BY id", &[]).unwrap().rows, vec![vec![Some("running".into())],vec![Some("running".into())]]);
    probe.batch(r#"INSERT INTO perpetual_loops(id,tenant_id,persona_slug) VALUES ('timeout-feedback-fail','t1','test'); INSERT INTO tasks(id,title,prompt,tenant_id,status,metadata) VALUES ('timeout-feedback-task','Timeout','Prompt','t1','running','{"perpetual_loop_id":"timeout-feedback-fail"}'); INSERT INTO task_runs(id,task_id,tenant_id,status,started_at,task_timeout_seconds) VALUES ('timeout-feedback-run','timeout-feedback-task','t1','running','2020-01-01',60); INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,task_id) VALUES ('timeout-feedback-iteration','timeout-feedback-fail',1,'timeout-feedback-task'); CREATE FUNCTION reject_timeout_feedback() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='timeout-feedback-fail' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_timeout_feedback AFTER UPDATE ON perpetual_loops DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_timeout_feedback();"#).unwrap();
    assert_eq!(sweep(&config,"t1",&boundary,10,&publish).unwrap(),Report { expired:1, publication_failed:1, loop_feedback_failed:1, uncertain_feedback:true });
    assert_eq!(publications.get(),2);
    assert_eq!(probe.query("SELECT status FROM tasks WHERE id='timeout-feedback-task'", &[]).unwrap().rows,vec![vec![Some("failed".into())]]);
    assert_eq!(probe.query("SELECT completed_at::text FROM perpetual_loop_iterations WHERE id='timeout-feedback-iteration'", &[]).unwrap().rows,vec![vec![None]]);
    probe.batch("DROP TRIGGER reject_timeout_feedback ON perpetual_loops; DROP FUNCTION reject_timeout_feedback();").unwrap();
    let recovered=codetether_api::postgres::loop_completion::reconcile(&config,"t1",&boundary,100).unwrap();
    assert_eq!(recovered.recorded,1);
    assert_eq!(recovered.failed,0);
    assert_eq!(codetether_api::postgres::loop_completion::reconcile(&config,"t1",&boundary,100).unwrap().recorded,0);


}

fn exercise_timeout_worker(db: &Database) {
    use codetether_api::postgres::{timeout_worker::{Error, Worker}, usage::Config};
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}, mpsc};
    let config = || Config { password: db.password(), endpoint: db.endpoint(), user: "postgres".into(), database: "postgres".into(), timeout: Duration::from_secs(5) };
    let mut probe = db.connect();
    probe.batch("INSERT INTO tenants(id,realm_name) VALUES ('timeout-service','timeout-service'); INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('service-expired-one','timeout-service','Expired','Prompt','running'),('service-future','timeout-service','Future','Prompt','running'); INSERT INTO task_runs(id,task_id,tenant_id,status,started_at,task_timeout_seconds) VALUES ('service-run-one','service-expired-one','timeout-service','running','2000-01-01',60),('service-run-future','service-future','timeout-service','running','2099-01-01',60);").unwrap();
    probe.batch(r#"INSERT INTO perpetual_loops(id,tenant_id,persona_slug,iterations_today,iterations_today_reset_at,cost_today_reset_at) VALUES ('service-feedback','timeout-service','test',7,'2000-01-01','2000-01-01'); INSERT INTO tasks(id,title,prompt,tenant_id,status,result,metadata) VALUES ('service-feedback-task','Feedback','Prompt','timeout-service','completed','{"next_state":{"recovered":true}}','{"perpetual_loop_id":"service-feedback"}'); INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,task_id) VALUES ('service-feedback-iteration','service-feedback',2,'service-feedback-task'); INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,started_at) VALUES ('service-orphan-iteration','service-feedback',1,'2000-01-01');"#).unwrap();
    assert!(matches!(Worker::start(config(), "timeout-service".into(), Duration::ZERO, 1, |_: &codetether_api::execution::AgentTask| Ok::<(), ()>(())), Err(Error::InvalidConfig)));
    let (sent, received) = mpsc::channel();
    let mut worker = Worker::start(config(), "timeout-service".into(), Duration::from_millis(20), 1, move |task: &codetether_api::execution::AgentTask| {
        sent.send(task.id().to_owned()).unwrap();
        if task.id() == "service-expired-one" { Err(()) } else { Ok(()) }
    }).unwrap();
    assert_eq!(received.recv_timeout(Duration::from_secs(10)).unwrap(), "service-expired-one");
    probe.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('service-expired-two','timeout-service','Expired','Prompt','running'); INSERT INTO task_runs(id,task_id,tenant_id,status,started_at,task_timeout_seconds) VALUES ('service-run-two','service-expired-two','timeout-service','running','2000-01-01',60);").unwrap();
    assert_eq!(received.recv_timeout(Duration::from_secs(10)).unwrap(), "service-expired-two");
    worker.shutdown().unwrap();
    worker.shutdown().unwrap();
    assert!(worker.is_finished());
    let status = worker.status().unwrap();
    assert_eq!(status.expired, 2);
    assert_eq!(status.failures, 0);
    assert_eq!(status.publication_failed, 1);
    assert_eq!(status.loop_feedback_failed, 0);
    assert_eq!(status.loop_recovered, 1);
    assert_eq!(status.loops_reset, 1);
    assert_eq!(status.orphan_iterations_recovered, 1);
    assert_eq!(status.orphan_recovery_failed, 0);
    assert_eq!(status.loop_maintenance_failed, 0);
    assert_eq!(status.loop_recovery_failed, 0);
    assert_eq!(probe.query("SELECT state->>'recovered' FROM perpetual_loops WHERE id='service-feedback'", &[]).unwrap().rows, vec![vec![Some("true".into())]]);
    assert!(!status.halted_unknown_commit);
    assert_eq!(probe.query("SELECT status FROM tasks WHERE id='service-future'", &[]).unwrap().rows, vec![vec![Some("running".into())]]);
    // A long sleep is interruptible, while a completed poll remains observable.
    let mut idle = Worker::start(config(), "timeout-service".into(), Duration::from_secs(3600), 1, |_: &codetether_api::execution::AgentTask| Ok::<(), ()>(())).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while idle.status().unwrap().sweeps == 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let started = std::time::Instant::now();
    idle.shutdown().unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    // Do not automatically retry an unconfirmed commit, even on a later tick.
    probe.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('service-uncertain','timeout-service','Uncertain','Prompt','running'); INSERT INTO task_runs(id,task_id,tenant_id,status,started_at,task_timeout_seconds) VALUES ('service-run-uncertain','service-uncertain','timeout-service','running','2000-01-01',60); CREATE FUNCTION reject_service_timeout() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='service-uncertain' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_service_timeout AFTER UPDATE ON tasks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_service_timeout();").unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let published = calls.clone();
    let mut uncertain = Worker::start(config(), "timeout-service".into(), Duration::from_millis(20), 1, move |_: &codetether_api::execution::AgentTask| { published.fetch_add(1, Ordering::SeqCst); Ok::<(), ()>(()) }).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !uncertain.is_finished() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    uncertain.shutdown().unwrap();
    let status = uncertain.status().unwrap();
    assert!(status.halted_unknown_commit);
    assert_eq!(status.sweeps, 1);
    assert_eq!(status.failures, 1);
    assert_eq!(status.expired, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(probe.query("SELECT status FROM tasks WHERE id='service-uncertain'", &[]).unwrap().rows, vec![vec![Some("running".into())]]);
    probe.batch("DROP TRIGGER reject_service_timeout ON tasks; DROP FUNCTION reject_service_timeout();").unwrap();
}

fn exercise_task_creation(db: &Database, workspace: &codetether_api::conversations::access::WorkspaceBinding, read_only: &codetether_api::conversations::access::WorkspaceBinding, now: &codetether_api::timestamp::Timestamp) {
    use codetether_api::{dispatch::{self, Job}, execution::AgentTask, json::{self, Value}, postgres::{execution_create::create, execution_claim::Error, usage::Config}, routing};
    let config = Config { password: db.password(), endpoint: db.endpoint(), user: "postgres".into(), database: "postgres".into(), timeout: Duration::from_secs(5) };
    let template = json::parse(r#"{"codebase_id":"create-workspace","title":"New task","prompt":"Build it","priority":3,"status":"completed","worker_id":"forged"}"#).unwrap();
    let prepared = dispatch::prepare(&routing::Config::default(), Job { id: "schedule", run_id: "invocation", name: "Create", template: &template, tenant_id: Some("t1"), user_id: None, trigger_mode: "manual" }).unwrap();
    let published = std::cell::Cell::new(0);
    let publish = |task: &AgentTask| {
        assert_eq!(db.connect().query("SELECT status,worker_id FROM tasks WHERE id=$1", &[Some(task.id())]).unwrap().rows, vec![vec![Some("pending".into()),None]]);
        published.set(published.get() + 1);
        Err::<(), ()>(())
    };
    assert!(matches!(create(&config, read_only, &prepared, "create-denied", now, &publish), Err(Error::Forbidden)));
    let created = create(&config, workspace, &prepared, "create-new", now, &publish).unwrap();
    assert_eq!(created.task.id(), "create-new");
    assert_eq!(created.publication, Err(()));
    assert_eq!(published.get(), 1);
    assert!(matches!(create(&config, workspace, &prepared, "create-new", now, &publish), Err(Error::Conflict)));
    let mut probe = db.connect();
    probe.batch("CREATE FUNCTION reject_creation() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='create-rollback' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_creation AFTER INSERT ON tasks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_creation();").unwrap();
    assert!(matches!(create(&config, workspace, &prepared, "create-rollback", now, &publish), Err(Error::OutcomeUnknown)));
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE id='create-rollback'", &[]).unwrap().rows, vec![vec![Some("0".into())]]);
    assert_eq!(published.get(), 1);
    probe.batch("DROP TRIGGER reject_creation ON tasks; DROP FUNCTION reject_creation(); UPDATE workspaces SET tenant_id='t2' WHERE id='create-workspace';").unwrap();
    assert!(matches!(create(&config, workspace, &prepared, "create-stale", now, &publish), Err(Error::Forbidden)));
    probe.query("UPDATE workspaces SET tenant_id='t1' WHERE id='create-workspace'", &[]).unwrap();
    let mut invalid = prepared;
    invalid.arguments.insert("codebase_id".into(), Value::String("foreign".into()));
    assert!(matches!(create(&config, workspace, &invalid, "create-wrong", now, &publish), Err(Error::Invalid)));
    assert_eq!(published.get(), 1);
}

fn receive_submission_stream(stream: codetether_api::http::events::EventStream) -> String {
    use codetether_api::http::{self, Outgoing, ServerConfig};
    use std::{
        io::{Read, Write},
        net::{TcpStream, TcpListener},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let pending = Mutex::new(Some(stream));
    let server = std::thread::spawn(move || {
        http::serve(listener, ServerConfig::default(), shutdown, move |_| {
            Outgoing::Events(pending.lock().unwrap().take().unwrap())
        })
        .unwrap()
    });
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket
        .write_all(b"GET /events HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut output = String::new();
    socket.read_to_string(&mut output).unwrap();
    stop.store(true, Ordering::Release);
    server.join().unwrap();
    output
}

fn exercise_worker_event_revocation(db: &Database, now: &codetether_api::timestamp::Timestamp) {
    use codetether_api::{conversations::worker_sync, http::{Outgoing, Request}, postgres::{usage, worker_events}, workers::ConnectedRegistry};
    struct Identity;
    impl worker_sync::IdentityVerifier for Identity {
        fn verify_worker_stream(&self) -> Result<worker_sync::StreamIdentity, worker_sync::Error> {
            Ok(worker_sync::StreamIdentity { worker: self.verify_worker()?, expires_at: std::time::SystemTime::now() + Duration::from_secs(300) })
        }

        fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
            Ok(worker_sync::WorkerIdentity { id: "event-worker".into(), tenant: "t1".into() })
        }
    }
    let config = usage::Config { password: db.password(), endpoint: db.endpoint(), user: "postgres".into(), database: "postgres".into(), timeout: Duration::from_secs(5) };
    let request = Request { method: "GET".into(), target: worker_events::PATH.into(), headers: vec![], trailers: vec![], body: vec![] };
    let mut probe = db.connect();
    for change in ["DELETE FROM workers WHERE worker_id='event-worker'", "UPDATE workers SET status='inactive' WHERE worker_id='event-worker'", "UPDATE workers SET tenant_id='t2' WHERE worker_id='event-worker'", "UPDATE workers SET capabilities='[\"changed\"]' WHERE worker_id='event-worker'"] {
        probe.batch("DELETE FROM workers WHERE worker_id='event-worker'; INSERT INTO workers(worker_id,name,tenant_id,status,capabilities) VALUES ('event-worker','Events','t1','active','[]');").unwrap();
        let registry = ConnectedRegistry::new(1, 8).unwrap();
        let Outgoing::Events(stream) = worker_events::handle(&request, &Identity, &config, &registry, now) else { panic!("expected authorized stream") };
        probe.batch(change).unwrap();
        let output = receive_submission_stream(stream);
        assert!(!output.contains("event: connected"), "revoked stream delivered payload");
        assert!(registry.snapshot("t1").unwrap().is_empty());
    }
    probe.batch("DELETE FROM workers WHERE worker_id='event-worker';").unwrap();
    let registry = ConnectedRegistry::new(1, 8).unwrap();
    let Outgoing::Buffered(response) = worker_events::handle(&request, &Identity, &config, &registry, now) else { panic!("unregistered stream") };
    assert_eq!(response.status, 403);
}

fn exercise_pending_queue(db: &Database, now: &codetether_api::timestamp::Timestamp) {
    use codetether_api::{conversations::worker_sync::WorkerIdentity, json::Value, postgres::{usage, worker_pending, execution_claim}};
    let config = usage::Config { password: db.password(), endpoint: db.endpoint(), user: "postgres".into(), database: "postgres".into(), timeout: Duration::from_secs(5) };
    let worker = WorkerIdentity { id: "queue-worker".into(), tenant: "t1".into() };
    let mut probe = db.connect();
    probe.batch(r#"
      INSERT INTO workers(worker_id,name,tenant_id,status,capabilities) VALUES ('queue-worker','Queue','t1','active','["persistent"]');
      INSERT INTO workspaces(id,name,path,tenant_id,worker_id) VALUES ('queue-own','Queue','/queue','t1','queue-worker'),('queue-foreign','Foreign','/foreign','t2','queue-worker');
      INSERT INTO tasks(id,title,prompt,tenant_id,workspace_id,status,priority,metadata) VALUES
        ('queue-first','first','prompt','t1','queue-own','pending',9,'{"required_capabilities":["persistent"]}'),
        ('queue-second','second','prompt','t1','queue-own','pending',1,'{}'),
        ('queue-foreign','foreign','secret','t2','queue-foreign','pending',99,'{}'),
        ('queue-misbound','misbound','secret','t1','queue-foreign','pending',99,'{}'),
        ('queue-target','target','secret','t1','queue-own','pending',99,'{"target_worker_id":"other"}'),
        ('queue-agent','agent','secret','t1','queue-own','pending',99,'{"target_agent_name":"Other"}'),
        ('queue-caps','caps','secret','t1','queue-own','pending',99,'{"required_capabilities":["gpu"]}'),
        ('queue-run','run','secret','t1','queue-own','pending',99,'{}');
      INSERT INTO task_runs(id,task_id,tenant_id,status) VALUES ('queue-active','queue-run','t1','queued');
    "#).unwrap();
    let ids = |value: Value| -> Vec<String> {
        let Value::Object(value) = value else { panic!("queue object") };
        assert_eq!(value["has_more"], Value::Bool(false));
        let Value::Array(tasks) = &value["tasks"] else { panic!("tasks") };
        tasks.iter().map(|task| {
            let Value::Object(task) = task else { panic!("task") };
            let Value::String(id) = &task["id"] else { panic!("id") }; id.clone()
        }).collect()
    };
    assert_eq!(ids(worker_pending::read(&config, &worker, now).unwrap()), vec!["queue-first", "queue-second"]);
    let claimed = execution_claim::claim(&config, &worker, "queue-first", 60, now).unwrap();
    let Value::String(input_run) = &claimed["run_id"] else { panic!("run id") };
    use codetether_api::postgres::worker_input;
    let leased_input = worker_input::read(&config, &worker, "queue-first", input_run, now).unwrap().unwrap();
    assert!(codetether_api::json::encode(&leased_input).contains("prompt"));
    probe.batch("INSERT INTO task_runs(id,task_id,tenant_id,status) VALUES ('input-conflict','queue-first','t2','queued');").unwrap();
    assert!(worker_input::read(&config, &worker, "queue-first", input_run, now).unwrap().is_none());
    probe.query("DELETE FROM task_runs WHERE id='input-conflict'", &[]).unwrap();
    probe.query("UPDATE tasks SET metadata=jsonb_set(metadata,'{worker_personality}','\"missing-input-persona\"') WHERE id='queue-first'", &[]).unwrap();
    assert!(matches!(worker_input::read(&config, &worker, "queue-first", input_run, now), Err(execution_claim::Error::Unavailable)));
    probe.query("UPDATE tasks SET metadata=metadata-'worker_personality' WHERE id='queue-first'", &[]).unwrap();

    assert!(worker_input::read(&config, &worker, "queue-first", "wrong", now).unwrap().is_none());
    let foreign = WorkerIdentity { id: worker.id.clone(), tenant: "t2".into() };
    assert!(worker_input::read(&config, &foreign, "queue-first", input_run, now).unwrap().is_none());
    probe.query("UPDATE workspaces SET worker_id='worker-two' WHERE id='queue-own'", &[]).unwrap();
    assert!(worker_input::read(&config, &worker, "queue-first", input_run, now).unwrap().is_none());
    probe.query("UPDATE workspaces SET worker_id='queue-worker' WHERE id='queue-own'", &[]).unwrap();
    let boundary = codetether_api::timestamp::Timestamp::from_value(&Value::String("2026-01-03T00:01:00Z".into())).unwrap();
    assert!(worker_input::read(&config, &worker, "queue-first", input_run, &boundary).unwrap().is_none());
    probe.query("UPDATE task_runs SET lease_expires_at='2099-01-01' WHERE task_id='queue-first'", &[]).unwrap();
    let deadline = codetether_api::timestamp::Timestamp::from_value(&Value::String("2026-01-03T00:10:00Z".into())).unwrap();
    assert!(worker_input::read(&config, &worker, "queue-first", input_run, &deadline).unwrap().is_none());


    assert_eq!(ids(worker_pending::read(&config, &worker, now).unwrap()), vec!["queue-second"]);
    use codetether_api::postgres::worker_runs;
    let discovery = |after: &str| codetether_api::json::encode(&worker_runs::read(&config, &worker, after).unwrap());
    probe.query("UPDATE task_runs SET checkpoint='{\"cursor\":42}', checkpoint_seq=3, lease_expires_at='2020-01-01' WHERE task_id='queue-first'", &[]).unwrap();
    assert!(worker_input::read(&config, &worker, "queue-first", input_run, now).unwrap().is_none());
    let discovered = discovery("");
    assert!(discovered.contains("queue-first"));
    assert!(discovered.contains("\"checkpoint_seq\":3"));
    assert!(discovered.contains("\"cursor\":42"));
    assert!(!discovered.contains("prompt"));
    assert!(!discovered.contains("queue-foreign"));
    assert!(!discovery("queue-first").contains("queue-first"));
    probe.query("UPDATE tasks SET worker_id='worker-two' WHERE id='queue-first'", &[]).unwrap();
    assert!(!discovery("").contains("queue-first"));
    probe.query("UPDATE tasks SET worker_id='queue-worker' WHERE id='queue-first'", &[]).unwrap();
    probe.batch("INSERT INTO task_runs(id,task_id,tenant_id,status,lease_owner) VALUES ('queue-conflicting','queue-first','t2','running','queue-worker');").unwrap();
    assert!(!discovery("").contains("queue-first"));
    probe.query("DELETE FROM task_runs WHERE id='queue-conflicting'", &[]).unwrap();
    assert!(discovery("").contains("queue-first"));
    probe.batch("INSERT INTO tasks(id,title,prompt,tenant_id,workspace_id,status,worker_id) SELECT 'recovery-'||lpad(n::text,3,'0'),'Recovery','Prompt','t1','queue-own','running','queue-worker' FROM generate_series(1,101) n; INSERT INTO task_runs(id,task_id,tenant_id,status,lease_owner) SELECT id||'-run',id,'t1','running','queue-worker' FROM tasks WHERE id LIKE 'recovery-%';").unwrap();
    let Value::Object(page) = worker_runs::read(&config, &worker, "").unwrap() else { panic!("page") };
    let Value::Array(runs) = &page["runs"] else { panic!("runs") };
    assert_eq!(runs.len(), 100);
    let Value::String(cursor) = &page["next_cursor"] else { panic!("cursor") };
    let Value::Object(page) = worker_runs::read(&config, &worker, cursor).unwrap() else { panic!("page") };
    let Value::Array(runs) = &page["runs"] else { panic!("runs") };
    assert_eq!(runs.len(), 2);
    assert_eq!(page["next_cursor"], Value::Null);

    probe.batch("INSERT INTO tasks(id,title,prompt,tenant_id,workspace_id,status,priority,metadata) SELECT 'queue-page-'||n,'page','prompt','t1','queue-own','pending',0,'{}'::jsonb FROM generate_series(1,101) n;").unwrap();
    let Value::Object(page) = worker_pending::read(&config, &worker, now).unwrap() else { panic!("page") };
    assert_eq!(page["has_more"], Value::Bool(true));
    let Value::Array(tasks) = &page["tasks"] else { panic!("tasks") };
    assert_eq!(tasks.len(), 100);
    probe.batch("INSERT INTO tasks(id,title,prompt,tenant_id,workspace_id,status,priority,metadata) SELECT 'queue-large-'||n,'large',repeat('x',262144),'t1','queue-own','pending',1000,'{}'::jsonb FROM generate_series(1,6) n;").unwrap();
    let Value::Object(page) = worker_pending::read(&config, &worker, now).unwrap() else { panic!("page") };
    assert_eq!(page["has_more"], Value::Bool(true));
    let Value::Array(tasks) = &page["tasks"] else { panic!("tasks") };
    assert_eq!(tasks.len(), 3);
    probe.query("UPDATE workers SET status='inactive' WHERE worker_id='queue-worker'", &[]).unwrap();
    assert!(matches!(worker_pending::read(&config, &worker, now), Err(execution_claim::Error::Forbidden)));
    assert!(matches!(worker_runs::read(&config, &worker, ""), Err(execution_claim::Error::Forbidden)));
}

fn exercise_transient_release(db: &Database, now: &codetether_api::timestamp::Timestamp) {
    use codetether_api::{conversations::worker_sync::WorkerIdentity, execution::AgentTask, json::Value, postgres::{usage, execution_claim, execution_finish::{release_and_publish, Completion}, worker_pending}, retry::Policy, timestamp::Timestamp};
    let config = usage::Config { password: db.password(), endpoint: db.endpoint(), user: "postgres".into(), database: "postgres".into(), timeout: Duration::from_secs(5) };
    let worker = WorkerIdentity { id: "release-worker".into(), tenant: "t1".into() };
    let mut probe = db.connect();
    probe.batch("INSERT INTO workers(worker_id,name,tenant_id,status,capabilities) VALUES ('release-worker','Release','t1','active','[]'); INSERT INTO workspaces(id,name,path,tenant_id,worker_id) VALUES ('release-own','Release','/release','t1','release-worker'); INSERT INTO tasks(id,title,prompt,tenant_id,workspace_id,status,metadata) VALUES ('release-task','Release','Prompt','t1','release-own','pending','{}');").unwrap();
    probe.batch("INSERT INTO sessions(id,workspace_id,tenant_id) VALUES ('release-original','release-own','t1'),('release-new','release-own','t1'); INSERT INTO session_messages(id,session_id,role,content) VALUES ('release-message','release-original','user','Existing transcript'); UPDATE tasks SET metadata='{\"session_id\":\"release-original\"}' WHERE id='release-task';").unwrap();
    probe.batch("INSERT INTO autonomous_decisions(id,tenant_id,source,decision_type,task_id) VALUES ('release-audit','t1','perpetual_loop','dispatch_iteration','release-task');").unwrap();
    let claim = execution_claim::claim(&config, &worker, "release-task", 60, now).unwrap();
    let Value::String(run) = &claim["run_id"] else { panic!("run") };
    let completion = Completion { task: "release-task", run, status: "failed", result: None, error: Some("provider currently overloaded") };
    let calls = std::cell::Cell::new(0);
    let publish = |task: &AgentTask| {
        calls.set(calls.get()+1);
        assert_eq!(task.id(), "release-task");
        assert_eq!(db.connect().query("SELECT status FROM task_runs WHERE id=$1", &[Some(run)]).unwrap().rows, vec![vec![Some("failed".into())]]);
        Err(())
    };
    probe.batch("CREATE FUNCTION reject_release() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='release-task' AND NEW.status='pending' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_release AFTER UPDATE ON tasks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_release();").unwrap();
    assert!(matches!(release_and_publish(&config,&worker,&completion,now,&Policy::from_setting(Some("1")),Some("release-new"),&publish), Err(execution_claim::Error::OutcomeUnknown)));
    assert_eq!(calls.get(),0);
    assert_eq!(probe.query("SELECT metadata->>'session_id',metadata->>'worker_session_id' FROM tasks WHERE id='release-task'", &[]).unwrap().rows,vec![vec![Some("release-original".into()),None]]);

    assert_eq!(probe.query("SELECT t.status,r.status FROM tasks t JOIN task_runs r ON r.task_id=t.id WHERE t.id='release-task'", &[]).unwrap().rows,vec![vec![Some("running".into()),Some("running".into())]]);
    probe.batch("DROP TRIGGER reject_release ON tasks; DROP FUNCTION reject_release();").unwrap();
    let released=release_and_publish(&config,&worker,&completion,now,&Policy::from_setting(Some("1")),Some("release-new"),&publish).unwrap();
    assert!(released.publication.is_err());
    assert_eq!(released.receipt["requeued"],Value::Bool(true));
    assert_eq!(probe.query("SELECT outcome FROM autonomous_decisions WHERE id='release-audit'",&[]).unwrap().rows,vec![vec![Some("pending".into())]]);
    assert_eq!(calls.get(),1);
    assert_eq!(probe.query("SELECT metadata->>'session_id',metadata->>'worker_session_id',metadata->>'resume_session_id' FROM tasks WHERE id='release-task'", &[]).unwrap().rows,vec![vec![Some("release-original".into()),Some("release-new".into()),Some("release-new".into())]]);

    assert!(matches!(execution_claim::claim(&config,&worker,"release-task",60,now),Err(execution_claim::Error::Conflict)));
    assert!(!codetether_api::json::encode(&worker_pending::read(&config,&worker,now).unwrap()).contains("release-task"));
    let available=Timestamp::from_value(&released.receipt["retry_available_at"]).unwrap();
    assert_eq!(available.elapsed_utc_micros(now), 30_000_000);
    assert!(codetether_api::json::encode(&worker_pending::read(&config,&worker,&available).unwrap()).contains("release-task"));
    let retry=execution_claim::claim(&config,&worker,"release-task",60,&available).unwrap();
    let Value::String(next_run)=&retry["run_id"] else { panic!("retry") };
    assert_ne!(next_run,run);
    let next=Completion { run:next_run, ..completion };
    let done=release_and_publish(&config,&worker,&next,&available,&Policy::from_setting(Some("1")),Some("release-new"),&publish).unwrap();
    assert_eq!(done.receipt["requeued"],Value::Bool(false));
    assert_eq!(probe.query("SELECT outcome FROM autonomous_decisions WHERE id='release-audit'",&[]).unwrap().rows,vec![vec![Some("failed".into())]]);
    assert_eq!(probe.query("SELECT status,metadata->>'transient_retry_attempts' FROM tasks WHERE id='release-task'", &[]).unwrap().rows, vec![vec![Some("failed".into()),Some("1".into())]]);
}

fn exercise_loop_feedback(db: &Database, now: &codetether_api::timestamp::Timestamp) {
    exercise_loop_daily_reset(db);
    exercise_health_queue(db);
    exercise_health_metrics(db);
    exercise_loop_orphans(db);
    use codetether_api::{conversations::worker_sync::WorkerIdentity, execution::AgentTask, json::Value, postgres::{usage, execution_claim, execution_finish::{finish_and_publish, Completion}, loop_completion}};
    let config=usage::Config { password: db.password(), endpoint: db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5) };
    let worker=WorkerIdentity { id:"worker-two".into(),tenant:"t1".into() };
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO perpetual_loops(id,tenant_id,persona_slug,state) VALUES ('feedback-loop','t1','test','{}'); INSERT INTO tasks(id,title,prompt,status,tenant_id,metadata) VALUES ('feedback-task','Feedback','Prompt','pending','t1','{"perpetual_loop_id":"feedback-loop"}'); INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,task_id) VALUES ('feedback-iteration','feedback-loop',1,'feedback-task');"#).unwrap();
    let claim=execution_claim::claim(&config,&worker,"feedback-task",60,now).unwrap();
    let Value::String(run)=&claim["run_id"] else { panic!("run") };
    let completion=Completion { task:"feedback-task",run,status:"completed",result:Some(r#"{"next_state":{"count":1}}"#),error:None };
    let snapshot=std::cell::RefCell::new(None);
    let publisher=|task:&AgentTask| { snapshot.replace(Some(task.clone())); Ok::<(),()>(()) };
    probe.batch("CREATE FUNCTION reject_feedback() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='feedback-loop' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_feedback AFTER UPDATE ON perpetual_loops DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_feedback();").unwrap();
    probe.batch("INSERT INTO autonomous_decisions(id,tenant_id,source,decision_type,task_id,outcome,cost_cents) VALUES ('feedback-audit','t1','perpetual_loop','dispatch_iteration','feedback-task','pending',17),('feedback-foreign','t2','perpetual_loop','dispatch_iteration','feedback-task','pending',17),('feedback-settled','t1','perpetual_loop','dispatch_iteration','feedback-task','skipped',17); CREATE FUNCTION reject_audit_settlement() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='feedback-audit' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_audit_settlement AFTER UPDATE ON autonomous_decisions DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_audit_settlement();").unwrap();
    assert!(matches!(finish_and_publish(&config,&worker,&completion,now,&publisher),Err(execution_claim::Error::OutcomeUnknown)));
    assert!(snapshot.borrow().is_none());
    assert_eq!(probe.query("SELECT status FROM tasks WHERE id='feedback-task'",&[]).unwrap().rows,vec![vec![Some("running".into())]]);
    assert_eq!(probe.query("SELECT outcome FROM autonomous_decisions WHERE id='feedback-audit'",&[]).unwrap().rows,vec![vec![Some("pending".into())]]);
    probe.batch("DROP TRIGGER reject_audit_settlement ON autonomous_decisions; DROP FUNCTION reject_audit_settlement();").unwrap();
    let result=finish_and_publish(&config,&worker,&completion,now,&publisher).unwrap();
    assert_eq!(probe.query("SELECT outcome,cost_cents::text FROM autonomous_decisions WHERE id IN ('feedback-audit','feedback-foreign','feedback-settled') ORDER BY id",&[]).unwrap().rows,vec![vec![Some("success".into()),Some("17".into())],vec![Some("pending".into()),Some("17".into())],vec![Some("skipped".into()),Some("17".into())]]);
    assert!(result.loop_feedback_failed);
    assert!(result.publication.is_ok());
    assert_eq!(probe.query("SELECT status FROM tasks WHERE id='feedback-task'", &[]).unwrap().rows,vec![vec![Some("completed".into())]]);
    assert_eq!(probe.query("SELECT completed_at::text FROM perpetual_loop_iterations WHERE id='feedback-iteration'", &[]).unwrap().rows,vec![vec![None]]);
    probe.batch("DROP TRIGGER reject_feedback ON perpetual_loops; DROP FUNCTION reject_feedback();").unwrap();
    let snapshot=snapshot.into_inner().unwrap();
    assert!(!loop_completion::record(&config,"t2",&snapshot,now).unwrap());
    assert!(loop_completion::record(&config,"t1",&snapshot,now).unwrap());
    assert!(!loop_completion::record(&config,"t1",&snapshot,now).unwrap());
    assert_eq!(probe.query("SELECT state->>'count' FROM perpetual_loops WHERE id='feedback-loop'", &[]).unwrap().rows,vec![vec![Some("1".into())]]);
    probe.batch(r#"UPDATE perpetual_loop_iterations SET completed_at=NULL WHERE id='feedback-iteration'; INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,task_id,completed_at) VALUES ('feedback-newer','feedback-loop',2,'other',NOW()); UPDATE perpetual_loops SET state='{"count":2}' WHERE id='feedback-loop';"#).unwrap();
    assert!(loop_completion::record(&config,"t1",&snapshot,now).unwrap());
    assert_eq!(probe.query("SELECT state->>'count' FROM perpetual_loops WHERE id='feedback-loop'", &[]).unwrap().rows,vec![vec![Some("2".into())]]);
}


fn exercise_loop_daily_reset(db: &Database) {
    use codetether_api::{postgres::{usage::Config, loop_maintenance::reset_daily, execution_claim::Error}, timestamp::Timestamp};
    let config = Config { password: db.password(), endpoint: db.endpoint(), user: "postgres".into(), database: "postgres".into(), timeout: Duration::from_secs(5) };
    let mut probe = db.connect();
    probe.batch("INSERT INTO tenants(id,realm_name) VALUES ('daily-reset','daily-reset'); INSERT INTO perpetual_loops(id,tenant_id,persona_slug,status,iterations_today,cost_today_cents,iterations_today_reset_at,cost_today_reset_at,cost_total_cents,iteration_count) VALUES ('daily-a','daily-reset','test','budget_exhausted',8,500,'2026-01-02 23:59:59Z','2026-01-02 23:59:59Z',900,30), ('daily-b','daily-reset','test','budget_exhausted',9,500,'2026-01-02 23:59:59Z','2026-01-03 00:00:00Z',900,30), ('daily-paused','daily-reset','test','paused',8,500,'2026-01-02','2026-01-02',900,30), ('daily-foreign','t2','test','running',8,500,'2026-01-02','2026-01-02',900,30);").unwrap();
    let before=Timestamp::from_value(&codetether_api::json::Value::String("2026-01-02T23:59:59Z".into())).unwrap();
    let boundary=Timestamp::from_value(&codetether_api::json::Value::String("2026-01-03T00:00:00Z".into())).unwrap();
    assert_eq!(reset_daily(&config,"daily-reset",&before,100).unwrap(),0);
    probe.batch("CREATE FUNCTION reject_daily_reset() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='daily-a' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_daily_reset AFTER UPDATE ON perpetual_loops DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_daily_reset();").unwrap();
    assert!(matches!(reset_daily(&config,"daily-reset",&boundary,1),Err(Error::OutcomeUnknown)));
    assert_eq!(probe.query("SELECT status FROM perpetual_loops WHERE id='daily-a'",&[]).unwrap().rows,vec![vec![Some("budget_exhausted".into())]]);
    probe.batch("DROP TRIGGER reject_daily_reset ON perpetual_loops; DROP FUNCTION reject_daily_reset();").unwrap();
    assert_eq!(reset_daily(&config,"daily-reset",&boundary,1).unwrap(),1);
    assert_eq!(reset_daily(&config,"daily-reset",&boundary,1).unwrap(),1);
    assert_eq!(reset_daily(&config,"daily-reset",&boundary,1).unwrap(),0);
    assert_eq!(probe.query("SELECT status,iterations_today::text,cost_today_cents::text,cost_total_cents::text,iteration_count::text FROM perpetual_loops WHERE id='daily-a'",&[]).unwrap().rows,vec![vec![Some("running".into()),Some("0".into()),Some("0".into()),Some("900".into()),Some("30".into())]]);
    assert_eq!(probe.query("SELECT status,iterations_today::text,cost_today_cents::text FROM perpetual_loops WHERE id='daily-b'",&[]).unwrap().rows,vec![vec![Some("budget_exhausted".into()),Some("0".into()),Some("500".into())]]);
    assert_eq!(probe.query("SELECT iterations_today::text FROM perpetual_loops WHERE id IN ('daily-paused','daily-foreign') ORDER BY id",&[]).unwrap().rows,vec![vec![Some("8".into())],vec![Some("8".into())]]);
    assert!(matches!(reset_daily(&config,"daily-reset",&boundary,0),Err(Error::Invalid)));
}

fn exercise_loop_dispatch(db: &Database, workspace: &codetether_api::conversations::access::WorkspaceBinding, read_only: &codetether_api::conversations::access::WorkspaceBinding, now: &codetether_api::timestamp::Timestamp) {
    use codetether_api::{execution::AgentTask, postgres::{usage::Config, loop_dispatch::{dispatch, Iteration}, execution_claim::Error}, routing};
    let config=Config { password: db.password(), endpoint: db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5) };
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO perpetual_loops(id,tenant_id,workspace_id,persona_slug,state,cost_today_cents) VALUES ('dispatch-loop','t1','create-workspace','test','{"previous":7}',400); CREATE FUNCTION reject_loop_dispatch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='dispatch-loop' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_loop_dispatch AFTER UPDATE ON perpetual_loops DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_loop_dispatch();"#).unwrap();
    let calls=std::cell::Cell::new(0);
    let publish=|task:&AgentTask| { assert_eq!(task.id(),"loop-task"); calls.set(calls.get()+1); Err::<(),()>(()) };
    let attempt=|binding| dispatch(&config,&routing::Config::default(),Iteration { workspace:binding,loop_id:"dispatch-loop",iteration_id:"dispatch-iteration",task_id:"loop-task",now,downgrade_threshold:0.8 },&publish);
    assert!(matches!(attempt(read_only),Err(Error::Forbidden)));
    assert!(matches!(attempt(workspace),Err(Error::OutcomeUnknown)));
    assert_eq!(calls.get(),0);
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE id='loop-task'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM perpetual_loop_iterations WHERE id='dispatch-iteration'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM autonomous_decisions WHERE task_id='loop-task'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_loop_dispatch ON perpetual_loops; DROP FUNCTION reject_loop_dispatch(); CREATE FUNCTION reject_loop_audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.task_id='loop-task' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_loop_audit AFTER INSERT ON autonomous_decisions DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_loop_audit();").unwrap();
    assert!(matches!(attempt(workspace),Err(Error::OutcomeUnknown)));
    assert_eq!(calls.get(),0);
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE id='loop-task'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT iteration_count::text FROM perpetual_loops WHERE id='dispatch-loop'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_loop_audit ON autonomous_decisions; DROP FUNCTION reject_loop_audit();").unwrap();
    let created=attempt(workspace).unwrap().unwrap();
    assert!(created.publication.is_err());
    assert_eq!(calls.get(),1);
    assert!(attempt(workspace).unwrap().is_none());
    assert_eq!(calls.get(),1);
    assert_eq!(probe.query("SELECT iteration_count::text,iterations_today::text FROM perpetual_loops WHERE id='dispatch-loop'",&[]).unwrap().rows,vec![vec![Some("1".into()),Some("1".into())]]);
    assert_eq!(probe.query("SELECT metadata->>'perpetual_loop_id',metadata->>'budget_tier',metadata->'loop_state'->>'previous' FROM tasks WHERE id='loop-task'",&[]).unwrap().rows,vec![vec![Some("dispatch-loop".into()),Some("fast".into()),Some("7".into())]]);
    assert_eq!(probe.query("SELECT task_id FROM perpetual_loop_iterations WHERE id='dispatch-iteration'",&[]).unwrap().rows,vec![vec![Some("loop-task".into())]]);
    assert_eq!(probe.query("SELECT tenant_id,source,decision_type,outcome,decision_data->>'iteration_id',decision_data->>'persona',trigger_data->>'iteration' FROM autonomous_decisions WHERE task_id='loop-task'",&[]).unwrap().rows,vec![vec![Some("t1".into()),Some("perpetual_loop".into()),Some("dispatch_iteration".into()),Some("pending".into()),Some("dispatch-iteration".into()),Some("test".into()),Some("1".into())]]);
    probe.batch("UPDATE perpetual_loops SET last_iteration_at=NULL,max_iterations_per_day=1 WHERE id='dispatch-loop';").unwrap();
    assert!(attempt(workspace).unwrap().is_none());
    probe.batch("UPDATE perpetual_loops SET max_iterations_per_day=100 WHERE id='dispatch-loop'; UPDATE workspaces SET tenant_id='t2' WHERE id='create-workspace';").unwrap();
    assert!(matches!(attempt(workspace),Err(Error::Forbidden)));
    probe.batch("UPDATE workspaces SET tenant_id='t1' WHERE id='create-workspace';").unwrap();
    probe.batch("UPDATE perpetual_loops SET last_iteration_at=NULL,user_id='missing-user' WHERE id='dispatch-loop';").unwrap();
    assert!(attempt(workspace).unwrap().is_none());
    probe.batch("UPDATE perpetual_loops SET user_id=NULL,cost_today_cents=500 WHERE id='dispatch-loop';").unwrap();
    assert!(attempt(workspace).unwrap().is_none());
    assert_eq!(probe.query("SELECT status FROM perpetual_loops WHERE id='dispatch-loop'",&[]).unwrap().rows,vec![vec![Some("budget_exhausted".into())]]);
    assert!(attempt(workspace).unwrap().is_none());
    assert_eq!(probe.query("SELECT decision_type,outcome,trigger_data->>'spent',trigger_data->>'ceiling',task_id FROM autonomous_decisions WHERE trigger_data->>'loop_id'='dispatch-loop' AND decision_type='budget_exhausted'",&[]).unwrap().rows,vec![vec![Some("budget_exhausted".into()),Some("success".into()),Some("500".into()),Some("500".into()),None]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM autonomous_decisions WHERE trigger_data->>'loop_id'='dispatch-loop'",&[]).unwrap().rows,vec![vec![Some("2".into())]]);
    let mut cancellation_db=codetether_api::postgres::execution::Database::from_config(&config).unwrap();
    let cancelled=codetether_api::execution::cancel::Write::prepare("loop-task","t1",now).unwrap().commit(&mut cancellation_db,|_:&AgentTask|Ok::<(),()>(())).unwrap();
    assert!(matches!(cancelled,codetether_api::execution::cancel::Outcome::Cancelled{..}));
    assert_eq!(probe.query("SELECT outcome FROM autonomous_decisions WHERE task_id='loop-task'",&[]).unwrap().rows,vec![vec![Some("skipped".into())]]);
}

fn exercise_loop_worker(db: &Database, workspace: codetether_api::conversations::access::WorkspaceBinding, now: &codetether_api::timestamp::Timestamp) {
    use codetether_api::{execution::AgentTask, postgres::{usage::Config, loop_worker::{poll, Worker, Options}}, routing};
    use std::sync::{Arc, mpsc};
    let workspace=Arc::new(workspace);
    let config=||Config { password: db.password(), endpoint: db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5) };
    let options=Options { interval:Duration::from_millis(20),limit:1,downgrade_threshold:0.8 };
    let mut probe=db.connect();
    probe.batch("INSERT INTO perpetual_loops(id,tenant_id,workspace_id,persona_slug,user_id,max_iterations_per_day) VALUES ('poll-a-denied','t1','create-workspace','test','missing-user',1),('poll-b-due','t1','create-workspace','test',NULL,1);").unwrap();
    let publish=|_:&AgentTask|Ok::<(),()>(());
    let first=poll(&config(),&routing::Config::default(),&workspace,options,None,now,&publish).unwrap();
    assert_eq!(first.skipped,1);
    assert_eq!(first.next_cursor.as_deref(),Some("poll-a-denied"));
    // Racing readers may see the same due loop. The locked dispatch must
    // recheck its counter so only one reader can create its final daily task.
    let counts=std::thread::scope(|scope| {
        let a=scope.spawn(||poll(&config(),&routing::Config::default(),&workspace,options,first.next_cursor.as_deref(),now,&publish).unwrap());
        let b=scope.spawn(||poll(&config(),&routing::Config::default(),&workspace,options,first.next_cursor.as_deref(),now,&publish).unwrap());
        (a.join().unwrap().dispatched,b.join().unwrap().dispatched)
    });
    assert_eq!(counts.0+counts.1,1);
    assert_eq!(probe.query("SELECT count(*)::text FROM perpetual_loop_iterations WHERE loop_id='poll-b-due'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    probe.batch("INSERT INTO perpetual_loops(id,tenant_id,workspace_id,persona_slug,max_iterations_per_day) VALUES ('poll-c-service','t1','create-workspace','test',1);").unwrap();
    let (sent,received)=mpsc::channel();
    let mut worker=Worker::start(config(),routing::Config::default(),workspace.clone(),options,move |task:&AgentTask|{sent.send(task.id().to_owned()).unwrap();Err::<(),()>(())}).unwrap();
    let task=received.recv_timeout(Duration::from_secs(10)).unwrap();
    worker.shutdown().unwrap();
    worker.shutdown().unwrap();
    assert!(worker.is_finished());
    let status=worker.status().unwrap();
    assert_eq!(status.dispatched,1);
    assert_eq!(status.publication_failed,1);
    assert!(status.skipped>=1);
    assert_eq!(probe.query("SELECT loop_id FROM perpetual_loop_iterations WHERE task_id=$1",&[Some(&task)]).unwrap().rows,vec![vec![Some("poll-c-service".into())]]);
    // Uncertain commits halt polling and retain generated IDs for inspection.
    probe.batch("INSERT INTO perpetual_loops(id,tenant_id,workspace_id,persona_slug,max_iterations_per_day) VALUES ('poll-d-uncertain','t1','create-workspace','test',1); CREATE FUNCTION reject_poll_loop() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='poll-d-uncertain' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_poll_loop AFTER UPDATE ON perpetual_loops DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_poll_loop();").unwrap();
    let mut uncertain=Worker::start(config(),routing::Config::default(),workspace,options,|_:&AgentTask| -> Result<(),()> {panic!("unconfirmed dispatch published")}).unwrap();
    let deadline=std::time::Instant::now()+Duration::from_secs(10);
    while !uncertain.is_finished() {
        assert!(std::time::Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    uncertain.shutdown().unwrap();
    let attempt=uncertain.status().unwrap().uncertain.unwrap();
    assert_eq!(attempt.loop_id,"poll-d-uncertain");
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE id=$1",&[Some(&attempt.task_id)]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM perpetual_loop_iterations WHERE id=$1",&[Some(&attempt.iteration_id)]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_poll_loop ON perpetual_loops; DROP FUNCTION reject_poll_loop();").unwrap();
}

fn exercise_runtime_loops<A>(db: &Database, runtime: &mut codetether_api::postgres::conversation_runtime::Runtime<A>, identity: &impl codetether_api::policy::access::IdentityVerifier, now: &codetether_api::timestamp::Timestamp) {
    use codetether_api::{postgres::{loop_worker::Options, execution_claim::Error}, workers::Registration};
    struct Denied;
    impl codetether_api::policy::access::IdentityVerifier for Denied {
        fn verify(&self)->Result<codetether_api::json::Object,codetether_api::protocol::rpc::tasks::AccessError> {
            Err(codetether_api::protocol::rpc::tasks::AccessError::Unauthenticated)
        }
    }
    struct Verified(codetether_api::json::Object);
    impl codetether_api::policy::access::IdentityVerifier for Verified {
        fn verify(&self)->Result<codetether_api::json::Object,codetether_api::protocol::rpc::tasks::AccessError> { Ok(self.0.clone()) }
    }
    let identity=std::sync::Arc::new(Verified(identity.verify().unwrap()));
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO workers(worker_id,name,tenant_id,status) VALUES ('runtime-loop-worker','runtime-loop-profile','t1','active'); INSERT INTO workspaces(id,name,path,tenant_id,worker_id) VALUES ('runtime-loop-workspace','Loop','/runtime-loop','t1','runtime-loop-worker'); INSERT INTO worker_profiles(slug,name,tenant_id,is_builtin,allowed_tools) VALUES ('runtime-loop-profile','Loop profile','t1',false,'["read"]'); INSERT INTO perpetual_loops(id,tenant_id,workspace_id,persona_slug,max_iterations_per_day) VALUES ('runtime-loop','t1','runtime-loop-workspace','runtime-loop-profile',1);"#).unwrap();
    let (_,stream)=runtime.workers.connect(Registration {
        tenant:"t1".into(),id:"runtime-loop-worker".into(),agent_name:"runtime-loop-profile".into(),
        codebases:vec!["runtime-loop-workspace".into()],capabilities:vec![],
    },now,None).unwrap();
    let options=Options { interval:Duration::from_millis(20),limit:10,downgrade_threshold:0.8 };
    assert!(matches!(runtime.start_loop_worker(std::sync::Arc::new(Denied),"runtime-loop-workspace",options),Err(Error::Forbidden)));
    assert!(runtime.loops.status("runtime-loop-workspace").unwrap().is_none());
    runtime.start_loop_worker(identity.clone(),"runtime-loop-workspace",options).unwrap();
    assert!(matches!(runtime.start_loop_worker(identity.clone(),"runtime-loop-workspace",options),Err(Error::Conflict)));
    let deadline=std::time::Instant::now()+Duration::from_secs(10);
    loop {
        let status=runtime.loops.status("runtime-loop-workspace").unwrap().unwrap();
        if status.execution.dispatched==1 { break; }
        assert!(std::time::Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let status=runtime.loops.stop("runtime-loop-workspace").unwrap().unwrap();
    assert_eq!(status.execution.dispatched,1);
    assert_eq!(status.execution.publication_failed,1);
    assert_eq!(status.delivery.workers_notified,1);
    assert_eq!(status.delivery.notification_failed,0);
    assert!(runtime.loops.stop("runtime-loop-workspace").unwrap().is_none());
    let stream=stream.with_deadline(std::time::SystemTime::now()+Duration::from_millis(200)).unwrap();
    let delivered=receive_submission_stream(stream);
    assert!(delivered.contains("event: task_available"));
    assert!(delivered.contains("persona_scoping"));
    assert!(delivered.contains("read"));
    // A profile moved out of the tenant must not leak its prompt or suppress
    // the generic publisher when scoped notification refuses delivery.
    probe.batch("UPDATE worker_profiles SET tenant_id='t2',system_prompt='PRIVATE-FOREIGN-PROMPT' WHERE slug='runtime-loop-profile'; UPDATE perpetual_loops SET max_iterations_per_day=2,last_iteration_at=NULL WHERE id='runtime-loop';").unwrap();
    runtime.start_loop_worker(identity.clone(),"runtime-loop-workspace",options).unwrap();
    let deadline=std::time::Instant::now()+Duration::from_secs(10);
    loop {
        if runtime.loops.status("runtime-loop-workspace").unwrap().unwrap().execution.dispatched==1 { break; }
        assert!(std::time::Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let status=runtime.loops.stop("runtime-loop-workspace").unwrap().unwrap();
    assert_eq!(status.delivery.notification_failed,1);
    assert_eq!(status.execution.publication_failed,1);
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE workspace_id='runtime-loop-workspace' AND prompt LIKE '%PRIVATE-FOREIGN-PROMPT%'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    runtime.loops.shutdown().unwrap();
    runtime.workers.remove("t1","runtime-loop-worker").unwrap();
    probe.batch("DELETE FROM perpetual_loops WHERE id='runtime-loop'; DELETE FROM tasks WHERE workspace_id='runtime-loop-workspace'; DELETE FROM workspaces WHERE id='runtime-loop-workspace'; DELETE FROM workers WHERE worker_id='runtime-loop-worker'; DELETE FROM worker_profiles WHERE slug='runtime-loop-profile';").unwrap();
}

fn exercise_loop_orphans(db: &Database) {
    use codetether_api::{json::Value, postgres::{usage::Config, loop_maintenance::recover_orphans, execution_claim::Error}, timestamp::Timestamp};
    let config=Config { password: db.password(), endpoint: db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5) };
    let now=Timestamp::from_value(&Value::String("2026-01-03T00:10:00Z".into())).unwrap();
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO tenants(id,realm_name) VALUES ('orphan-owner','orphan-owner');
        INSERT INTO perpetual_loops(id,tenant_id,persona_slug,state) VALUES ('orphan-loop','orphan-owner','test','{"preserved":true}'),('orphan-other-loop','t2','test','{}');
        INSERT INTO tasks(id,title,prompt,tenant_id,status) VALUES
        ('orphan-cancelled','Task','Prompt','orphan-owner','cancelled'),
        ('orphan-pending','Task','Prompt','orphan-owner','pending'),
        ('orphan-running','Task','Prompt','orphan-owner','running'),
        ('orphan-completed','Task','Prompt','orphan-owner','completed'),
        ('orphan-failed','Task','Prompt','orphan-owner','failed'),
        ('orphan-foreign','Task','Prompt','t2','running');
        INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,task_id,started_at) VALUES
        ('orphan-a','orphan-loop',1,NULL,'2026-01-02'),
        ('orphan-b','orphan-loop',2,'','2026-01-02'),
        ('orphan-c','orphan-loop',3,'orphan-missing','2026-01-02'),
        ('orphan-d','orphan-loop',4,'orphan-foreign','2026-01-02'),
        ('orphan-e','orphan-loop',5,'orphan-cancelled','2026-01-02'),
        ('orphan-p','orphan-loop',6,'orphan-pending','2026-01-02'),
        ('orphan-r','orphan-loop',7,'orphan-running','2026-01-02'),
        ('orphan-done','orphan-loop',8,'orphan-completed','2026-01-02'),
        ('orphan-f','orphan-loop',9,'orphan-failed','2026-01-02'),
        ('orphan-exact','orphan-loop',10,NULL,'2026-01-03T00:00:00Z'),
        ('orphan-recent','orphan-loop',11,NULL,'2026-01-03T00:05:00Z'),
        ('orphan-other','orphan-other-loop',1,NULL,'2026-01-02');
        CREATE FUNCTION reject_orphan_recovery() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='orphan-a' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$;
        CREATE CONSTRAINT TRIGGER reject_orphan_recovery AFTER UPDATE ON perpetual_loop_iterations DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_orphan_recovery();"#).unwrap();
    assert!(matches!(recover_orphans(&config,"orphan-owner",&now,100),Err(Error::OutcomeUnknown)));
    assert_eq!(probe.query("SELECT count(*)::text FROM perpetual_loop_iterations WHERE loop_id='orphan-loop' AND completed_at IS NOT NULL",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_orphan_recovery ON perpetual_loop_iterations; DROP FUNCTION reject_orphan_recovery();").unwrap();
    let mut locked=db.connect();
    locked.query("BEGIN",&[]).unwrap();
    locked.query("SELECT id FROM perpetual_loop_iterations WHERE id='orphan-a' FOR UPDATE",&[]).unwrap();
    assert_eq!(recover_orphans(&config,"orphan-owner",&now,2).unwrap(),2);
    assert_eq!(recover_orphans(&config,"orphan-owner",&now,2).unwrap(),2);
    assert_eq!(recover_orphans(&config,"orphan-owner",&now,100).unwrap(),0);
    locked.query("ROLLBACK",&[]).unwrap();
    assert_eq!(recover_orphans(&config,"orphan-owner",&now,2).unwrap(),1);
    assert_eq!(recover_orphans(&config,"orphan-owner",&now,100).unwrap(),0);
    assert_eq!(probe.query("SELECT output_state->>'error' FROM perpetual_loop_iterations WHERE id IN ('orphan-a','orphan-c','orphan-d','orphan-e') ORDER BY id",&[]).unwrap().rows,
        vec![vec![Some("No task dispatched before server restart".into())],vec![Some("Task not found after restart".into())],vec![Some("Task not found after restart".into())],vec![Some("Task status: cancelled".into())]]);
    assert_eq!(probe.query("SELECT state->>'preserved' FROM perpetual_loops WHERE id='orphan-loop'",&[]).unwrap().rows,vec![vec![Some("true".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM perpetual_loop_iterations WHERE id IN ('orphan-p','orphan-r','orphan-done','orphan-f','orphan-exact','orphan-recent','orphan-other') AND completed_at IS NULL",&[]).unwrap().rows,vec![vec![Some("7".into())]]);
}

fn exercise_runtime_maintenance<A>(db: &Database, runtime: &mut codetether_api::postgres::conversation_runtime::Runtime<A>, identity: &impl codetether_api::policy::access::IdentityVerifier) {
    use codetether_api::{json::{Object,Value}, policy::access::IdentityVerifier, postgres::execution_claim::Error, protocol::rpc::tasks::AccessError};
    struct Verified(Object);
    impl IdentityVerifier for Verified {
        fn verify(&self)->Result<Object,AccessError> { Ok(self.0.clone()) }
    }
    let mut claims=identity.verify().unwrap();
    claims.insert("tenant_id".into(),Value::String("runtime-maint".into()));
    let verified=std::sync::Arc::new(Verified(claims.clone()));
    claims.insert("roles".into(),Value::Array(vec![Value::String("viewer".into())]));
    let denied=std::sync::Arc::new(Verified(claims));
    let interval=Duration::from_millis(20);
    assert!(matches!(runtime.start_tenant_maintenance(denied.clone(),interval,10),Err(Error::Forbidden)));
    assert!(runtime.loops.maintenance_status("runtime-maint").unwrap().is_none());
    assert!(matches!(runtime.start_tenant_maintenance(verified.clone(),Duration::ZERO,10),Err(Error::Invalid)));
    let mut probe=db.connect();
    probe.batch("INSERT INTO tenants(id,realm_name) VALUES ('runtime-maint','runtime-maint'); INSERT INTO perpetual_loops(id,tenant_id,persona_slug,status,iterations_today_reset_at,cost_today_reset_at) VALUES ('runtime-maint-loop','runtime-maint','test','budget_exhausted','2000-01-01','2000-01-01'); INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,started_at) VALUES ('runtime-maint-orphan','runtime-maint-loop',1,'2000-01-01'); INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('runtime-maint-task','runtime-maint','Task','Prompt','running'),('runtime-maint-foreign','t1','Task','Prompt','running'); INSERT INTO task_runs(id,task_id,tenant_id,status,started_at,task_timeout_seconds) VALUES ('runtime-maint-run','runtime-maint-task','runtime-maint','running','2000-01-01',60),('runtime-maint-other-run','runtime-maint-foreign','t1','running','2000-01-01',60);").unwrap();
    runtime.start_tenant_maintenance(verified.clone(),interval,10).unwrap();
    assert!(matches!(runtime.start_tenant_maintenance(verified.clone(),interval,10),Err(Error::Conflict)));
    let deadline=std::time::Instant::now()+Duration::from_secs(10);
    loop {
        if runtime.loops.maintenance_status("runtime-maint").unwrap().unwrap().expired==1 { break; }
        assert!(std::time::Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let status=runtime.loops.stop_maintenance("runtime-maint").unwrap().unwrap();
    assert_eq!(status.expired,1);
    assert_eq!(status.loops_reset,1);
    assert_eq!(status.orphan_iterations_recovered,1);
    assert_eq!(status.publication_failed,1);
    assert_eq!(status.failures,0);
    assert_eq!(probe.query("SELECT status FROM tasks WHERE id='runtime-maint-foreign'",&[]).unwrap().rows,vec![vec![Some("running".into())]]);
    assert!(runtime.loops.stop_maintenance("runtime-maint").unwrap().is_none());
    runtime.start_tenant_maintenance(verified.clone(),Duration::from_secs(3600),10).unwrap();
    let deadline=std::time::Instant::now()+Duration::from_secs(10);
    while runtime.loops.maintenance_status("runtime-maint").unwrap().unwrap().sweeps==0 {
        assert!(std::time::Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let start=std::time::Instant::now();
    runtime.loops.shutdown().unwrap();
    assert!(start.elapsed()<Duration::from_secs(2));
    assert!(runtime.loops.maintenance_status("runtime-maint").unwrap().is_none());
    probe.batch("DELETE FROM task_runs WHERE id IN ('runtime-maint-run','runtime-maint-other-run'); DELETE FROM tasks WHERE id IN ('runtime-maint-task','runtime-maint-foreign'); DELETE FROM perpetual_loops WHERE id='runtime-maint-loop'; DELETE FROM tenants WHERE id='runtime-maint';").unwrap();
}

fn exercise_loop_http(db: &Database, address: std::net::SocketAddr) {
    use codetether_api::http::client::{LocalClient,read_response};
    use std::io::{Write,BufReader};
    let mut probe=db.connect();
    probe.batch("INSERT INTO perpetual_loops(id,tenant_id,persona_slug,iteration_count,cost_total_cents) VALUES ('control-loop','t1','test',8,123),('control-foreign','t2','test',2,456);").unwrap();
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let anonymous=LocalClient::new(address,Duration::from_secs(5)).unwrap();
    let put=|path:&str,body:&str| {
        let mut socket=std::net::TcpStream::connect(address).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let header=format!("PUT {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer synthetic-test-credential\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len());
        socket.write_all(header.as_bytes()).unwrap();
        socket.write_all(body.as_bytes()).unwrap();
        read_response(&mut BufReader::new(socket)).unwrap()
    };
    let path="/v1/proactive/loops/control-loop";
    assert_eq!(anonymous.get_json(path).unwrap().status,401);
    let response=client.get_json(path).unwrap();
    assert_eq!(response.status,200);
    assert!(!String::from_utf8(response.body).unwrap().contains("iterations_today_reset_at"));
    assert_eq!(client.get_json("/v1/proactive/loops/control-foreign").unwrap().status,404);
    assert_eq!(put("/v1/proactive/loops/control-foreign",r#"{"status":"paused"}"#).status,404);
    assert_eq!(client.post_json(path,b"{}").unwrap().status,405);
    for body in [r#"{"tenant_id":"t2"}"#,r#"{"status":"failed"}"#,r#"{"state":[]}"#,r#"{"max_iterations_per_day":0}"#,r#"{"iteration_interval_seconds":29}"#,r#"{"daily_cost_ceiling_cents":-1}"#,"{}"] {
        assert_eq!(put(path,body).status,422);
    }
    assert_eq!(put(path,r#"{"status":"paused","state":{"reviewed":true},"iteration_interval_seconds":60,"max_iterations_per_day":12,"daily_cost_ceiling_cents":750}"#).status,200);
    assert_eq!(probe.query("SELECT status,iteration_count::text,cost_total_cents::text,state->>'reviewed' FROM perpetual_loops WHERE id='control-loop'",&[]).unwrap().rows,vec![vec![Some("paused".into()),Some("8".into()),Some("123".into()),Some("true".into())]]);
    probe.batch("CREATE FUNCTION reject_control_update() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='control-loop' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_control_update AFTER UPDATE ON perpetual_loops DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_control_update();").unwrap();
    let failed=put(path,r#"{"status":"running"}"#);
    assert_eq!(failed.status,503);
    assert!(String::from_utf8(failed.body).unwrap().contains("loop_update_outcome_unknown"));
    assert_eq!(probe.query("SELECT status FROM perpetual_loops WHERE id='control-loop'",&[]).unwrap().rows,vec![vec![Some("paused".into())]]);
    probe.batch("DROP TRIGGER reject_control_update ON perpetual_loops; DROP FUNCTION reject_control_update();").unwrap();
    assert_eq!(put(path,r#"{"status":"running"}"#).status,200);
    assert_eq!(put(path,r#"{"status":"stopped"}"#).status,200);
    assert_eq!(probe.query("SELECT status FROM perpetual_loops WHERE id='control-foreign'",&[]).unwrap().rows,vec![vec![Some("running".into())]]);
    probe.batch("UPDATE perpetual_loops SET persona_slug='control-test',created_at='2020-01-01',status='stopped' WHERE id IN ('control-loop','control-foreign'); INSERT INTO perpetual_loops(id,tenant_id,persona_slug,status,created_at) VALUES ('control-second','t1','control-test','stopped','2020-01-01'); INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,input_state,output_state) VALUES ('control-iteration-one','control-loop',1,'{}','{}'),('control-iteration-two','control-loop',2,'[]','[]'),('control-private','control-foreign',1,'{}','{}');").unwrap();
    let collection="/v1/proactive/loops";
    assert_eq!(anonymous.get_json(collection).unwrap().status,401);
    assert_eq!(client.post_json(collection,b"{}").unwrap().status,422);
    let page=client.get_json("/v1/proactive/loops?persona_slug=control%2Dtest&status=stopped&limit=1").unwrap();
    assert_eq!(page.status,200);
    let text=String::from_utf8(page.body).unwrap();
    assert!(text.contains("control-loop"));
    assert!(!text.contains("control-second"));
    assert!(!text.contains("control-foreign"));
    assert!(!text.contains("iterations_today_reset_at"));
    let page=client.get_json("/v1/proactive/loops?persona_slug=control-test&status=stopped&limit=1&offset=1").unwrap();
    assert_eq!(page.status,200);
    assert!(String::from_utf8(page.body).unwrap().contains("control-second"));
    for query in ["limit=201","offset=-1","limit=1&limit=2","tenant_id=t2","persona_slug=%00"] {
        assert_eq!(client.get_json(&format!("{collection}?{query}")).unwrap().status,422);
    }
    let history="/v1/proactive/loops/control-loop/iterations";
    let page=client.get_json(&format!("{history}?limit=1")).unwrap();
    assert_eq!(page.status,200);
    let text=String::from_utf8(page.body).unwrap();
    assert!(text.contains("control-iteration-two"));
    assert!(text.contains(r#""input_state":{}"#));
    assert!(!text.contains("control-iteration-one"));
    let page=client.get_json(&format!("{history}?limit=1&offset=1")).unwrap();
    assert_eq!(page.status,200);
    assert!(String::from_utf8(page.body).unwrap().contains("control-iteration-one"));
    assert_eq!(client.get_json("/v1/proactive/loops/control-foreign/iterations").unwrap().status,404);
    assert_eq!(client.get_json("/v1/proactive/loops/absent-loop/iterations").unwrap().status,404);
    assert_eq!(client.get_json(&format!("{history}?status=running")).unwrap().status,422);
    probe.batch("INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,output_state) SELECT 'control-large-'||n,'control-loop',n,jsonb_build_object('payload',repeat('x',600000)) FROM generate_series(3,4) n;").unwrap();
    assert_eq!(client.get_json(&format!("{history}?limit=2")).unwrap().status,413);
    assert_eq!(client.get_json(&format!("{history}?limit=1")).unwrap().status,200);
    exercise_loop_crud(db,address);
    exercise_decision_history(db,address);
    exercise_proactive_status(db,address);
    exercise_health_crud(db,address);
    exercise_rule_reads(db,address);
    exercise_rule_mutations(db,address);
    exercise_workspace_details(db,address);
    exercise_workspace_registration(db,address);
    exercise_workspace_requests(db,address);
    exercise_profile_reads(db,address);
    exercise_agent_definition_reads(db,address);
    exercise_profile_writes(db,address);
    exercise_profile_assignment(db,address);

}

fn exercise_loop_crud(db: &Database,address:std::net::SocketAddr) {
    use codetether_api::{http::client::{LocalClient,read_response},json::{self,Value}};
    use std::io::{Write,BufReader};
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let mut probe=db.connect();
    probe.batch("INSERT INTO worker_profiles(slug,name,tenant_id,is_builtin) VALUES ('create-loop-profile','Create','t1',false),('create-loop-foreign','Foreign','t2',false),('create-loop-shared','Shared',NULL,true);").unwrap();
    let path="/v1/proactive/loops";
    for body in [r#"{"persona_slug":"create-loop-profile"}"#,r#"{"persona_slug":"create-loop-profile","workspace_id":"w1","tenant_id":"t2"}"#,r#"{"persona_slug":"create-loop-profile","workspace_id":"w1","codebase_id":"w2"}"#,r#"{"persona_slug":"create-loop-profile","workspace_id":"w1","state":null}"#] {
        assert_eq!(client.post_json(path,body.as_bytes()).unwrap().status,422);
    }
    for body in [r#"{"persona_slug":"create-loop-profile","workspace_id":"w2"}"#,r#"{"persona_slug":"create-loop-foreign","workspace_id":"w1"}"#,r#"{"persona_slug":"absent-profile","workspace_id":"w1"}"#] {
        assert_eq!(client.post_json(path,body.as_bytes()).unwrap().status,403);
    }
    let body=br#"{"persona_slug":"create-loop-profile","codebase_id":"w1"}"#;
    probe.batch("CREATE FUNCTION reject_loop_create() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.persona_slug='create-loop-profile' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_loop_create AFTER INSERT ON perpetual_loops DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_loop_create();").unwrap();
    let failed=client.post_json(path,body).unwrap();
    assert_eq!(failed.status,503);
    let Value::Object(failed)=json::parse(std::str::from_utf8(&failed.body).unwrap()).unwrap() else {panic!("unknown result");};
    assert!(matches!(&failed["loop_id"],Value::String(_)));
    assert_eq!(probe.query("SELECT count(*)::text FROM perpetual_loops WHERE persona_slug='create-loop-profile'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_loop_create ON perpetual_loops; DROP FUNCTION reject_loop_create();").unwrap();
    let created=client.post_json(path,body).unwrap();
    assert_eq!(created.status,201);
    let Value::Object(created)=json::parse(std::str::from_utf8(&created.body).unwrap()).unwrap() else {panic!("created");};
    let Value::String(id)=&created["id"] else {panic!("id");};
    assert_eq!(created["tenant_id"],Value::String("t1".into()));
    assert_eq!(created["codebase_id"],Value::String("w1".into()));
    assert_eq!(created["iteration_interval_seconds"],300_i64.into());
    assert!(matches!(&created["user_id"],Value::String(_)));
    let delete=|path:&str| {
        let mut socket=std::net::TcpStream::connect(address).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(socket,"DELETE {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer synthetic-test-credential\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        read_response(&mut BufReader::new(socket)).unwrap()
    };
    let detail=format!("{path}/{id}");
    probe.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('crud-preserved-task','t1','Task','Prompt','completed');").unwrap();
    probe.query("INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,task_id) VALUES ('crud-iteration',$1,1,'crud-preserved-task')",&[Some(id)]).unwrap();
    probe.batch("CREATE FUNCTION reject_loop_delete() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF OLD.persona_slug='create-loop-profile' THEN RAISE EXCEPTION 'test'; END IF; RETURN OLD; END $$; CREATE CONSTRAINT TRIGGER reject_loop_delete AFTER DELETE ON perpetual_loops DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_loop_delete();").unwrap();
    assert_eq!(delete(&detail).status,503);
    assert_eq!(probe.query("SELECT count(*)::text FROM perpetual_loop_iterations WHERE id='crud-iteration'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    probe.batch("DROP TRIGGER reject_loop_delete ON perpetual_loops; DROP FUNCTION reject_loop_delete();").unwrap();
    assert_eq!(delete(&detail).status,204);
    assert_eq!(client.get_json(&detail).unwrap().status,404);
    assert_eq!(delete(&detail).status,404);
    assert_eq!(probe.query("SELECT count(*)::text FROM perpetual_loop_iterations WHERE id='crud-iteration'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT status FROM tasks WHERE id='crud-preserved-task'",&[]).unwrap().rows,vec![vec![Some("completed".into())]]);
    assert_eq!(delete("/v1/proactive/loops/control-foreign").status,404);
    let shared=client.post_json(path,br#"{"persona_slug":"create-loop-shared","workspace_id":"w1"}"#).unwrap();
    assert_eq!(shared.status,201);
}

fn exercise_decision_history(db:&Database,address:std::net::SocketAddr) {
    use codetether_api::{http::client::LocalClient,json::{self,Value}};
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let anonymous=LocalClient::new(address,Duration::from_secs(5)).unwrap();
    let path="/v1/proactive/decisions";
    assert_eq!(anonymous.get_json(path).unwrap().status,401);
    assert_eq!(client.post_json(path,b"{}").unwrap().status,405);
    let mut probe=db.connect();
    probe.batch("INSERT INTO autonomous_decisions(id,tenant_id,source,decision_type,outcome,created_at) VALUES ('audit-query-a-foreign','t2','perpetual_loop','query-test','success','2099-01-01'),('audit-query-b','t1','perpetual_loop','query-test','success','2099-01-01'),('audit-query-c','t1','perpetual_loop','query-test','pending','2099-01-01');").unwrap();
    let base="/v1/proactive/decisions?source=perpetual%5Floop&decision_type=query-test";
    let ids=|url:&str| {
        let response=client.get_json(url).unwrap();
        assert_eq!(response.status,200);
        let Value::Array(rows)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else {panic!("array");};
        rows.into_iter().map(|row| {
            let Value::Object(row)=row else {panic!("row");};
            let Value::String(id)=&row["id"] else {panic!("id");};
            id.clone()
        }).collect::<Vec<_>>()
    };
    assert_eq!(ids(base),vec!["audit-query-b","audit-query-c"]);
    assert_eq!(ids(&format!("{base}&limit=1")),vec!["audit-query-b"]);
    assert_eq!(ids(&format!("{base}&limit=1&offset=1")),vec!["audit-query-c"]);
    assert_eq!(ids(&format!("{base}&outcome=pending")),vec!["audit-query-c"]);
    assert!(ids("/v1/proactive/decisions?decision_type=%27%20OR%201%3D1").is_empty());
    for query in ["limit=0","limit=201","offset=-1","limit=1&limit=2","tenant_id=t2","source=%00"] {
        assert_eq!(client.get_json(&format!("{path}?{query}")).unwrap().status,422);
    }
    probe.batch("INSERT INTO autonomous_decisions(id,tenant_id,source,decision_type,outcome,created_at) VALUES ('marketing-a','t1','marketing_automation','test','success','2099-01-01'),('marketing-b','t1','marketing_orchestrator','test','pending','2099-01-01'),('marketing-c','t1','marketing_loop','test','success','2099-01-01'),('marketing-foreign','t2','marketing_loop','test','success','2099-01-02');").unwrap();
    let marketing="/v1/proactive/marketing/decisions";
    assert_eq!(ids(marketing),vec!["marketing-a","marketing-b","marketing-c"]);
    assert_eq!(ids(&format!("{marketing}?limit=1&offset=1")),vec!["marketing-b"]);
    assert_eq!(anonymous.get_json(marketing).unwrap().status,401);
    assert_eq!(client.post_json(marketing,b"{}").unwrap().status,405);
    for query in ["tenant_id=t2","source=perpetual_loop","source=","outcome=success","limit=0","offset=-1","limit=1&limit=2"] {
        assert_eq!(client.get_json(&format!("{marketing}?{query}")).unwrap().status,422);
    }
    probe.batch("DELETE FROM autonomous_decisions WHERE id IN ('marketing-a','marketing-b','marketing-c','marketing-foreign');").unwrap();
    probe.batch("UPDATE autonomous_decisions SET decision_data=jsonb_build_object('payload',repeat('x',600000)) WHERE id IN ('audit-query-b','audit-query-c');").unwrap();
    assert_eq!(client.get_json(base).unwrap().status,413);
    assert_eq!(client.get_json(&format!("{base}&limit=1")).unwrap().status,200);
}

fn exercise_proactive_status(db:&Database,address:std::net::SocketAddr) {
    use codetether_api::{http::client::LocalClient,json::{self,Value}};
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let path="/v1/proactive/status";
    assert_eq!(LocalClient::new(address,Duration::from_secs(5)).unwrap().get_json(path).unwrap().status,401);
    assert_eq!(client.post_json(path,b"{}").unwrap().status,405);
    assert_eq!(client.get_json(&format!("{path}?tenant_id=t2")).unwrap().status,422);
    let counts=|| {
        let response=client.get_json(path).unwrap();
        assert_eq!(response.status,200);
        let Value::Object(data)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else {panic!("object");};
        for name in ["rule_engine","health_monitor","perpetual_loops"] {
            let Value::Object(service)=&data[name]else{panic!("service")};
            assert_eq!(service["running"],Value::Bool(false));
        }
        let Value::Object(marketing)=&data["marketing_automation"]else{panic!("marketing")};
        assert_eq!(marketing["available"],Value::Bool(false));
        let Value::Object(counts)=data["counts"].clone() else {panic!("counts");};
        counts
    };
    let before=counts();
    let mut probe=db.connect();
    probe.batch("INSERT INTO agent_rules(id,tenant_id,name,trigger_type) VALUES ('status-foreign','t2','foreign','event'); INSERT INTO health_checks(id,tenant_id,name,check_type,last_status) VALUES ('status-foreign','t2','foreign','http','failed'); INSERT INTO agent_rule_runs(id,rule_id,tenant_id,status) VALUES ('status-foreign','status-foreign','t2','task_created'),('status-mismatched','status-foreign','t1','task_created'); INSERT INTO autonomous_decisions(id,tenant_id,source,decision_type) VALUES ('status-foreign','t2','perpetual_loop','test');").unwrap();
    assert_eq!(counts(),before,"foreign rows and mismatched parents must not alter any count");
    probe.batch("INSERT INTO agent_rules(id,tenant_id,name,trigger_type) VALUES ('status-own','t1','own','event'); INSERT INTO agent_rule_runs(id,rule_id,tenant_id,status,started_at) VALUES ('status-old','status-own','t1','task_created','2000-01-01'),('status-now','status-own','t1','task_created',CURRENT_TIMESTAMP);").unwrap();
    let after=counts();
    for key in ["active_rules","rule_triggers_today"] {
        let old=json::encode(&before[key]).parse::<u64>().unwrap();
        assert_eq!(json::encode(&after[key]).parse::<u64>().unwrap(),old+1);
    }
    for key in ["active_health_checks","failed_health_checks","running_loops","loop_iterations_today","marketing_decisions_today"] {
        assert_eq!(after[key],before[key]);
    }
}

fn exercise_health_crud(db:&Database,address:std::net::SocketAddr) {
    use codetether_api::{http::client::{LocalClient,read_response},json::{self,Value}};
    use std::io::{Write,BufReader};
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let path="/v1/proactive/health-checks";
    let send=|method:&str,path:&str,body:&str| {
        let mut socket=std::net::TcpStream::connect(address).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(socket,"{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer synthetic-test-credential\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        read_response(&mut BufReader::new(socket)).unwrap()
    };
    let object=|bytes:&[u8]|{
        let Value::Object(row)=json::parse(std::str::from_utf8(bytes).unwrap()).unwrap() else {panic!("object");};
        row
    };
    assert_eq!(LocalClient::new(address,Duration::from_secs(5)).unwrap().get_json(path).unwrap().status,401);
    assert_eq!(send("DELETE",path,"").status,405);
    for body in [
        r#"{}"#, r#"{"name":"probe","check_type":"invalid"}"#,
        r#"{"name":"probe","check_type":"http","tenant_id":"t2"}"#,
        r#"{"name":"probe","check_type":"http","user_id":"spoof"}"#,
        r#"{"name":"probe","check_type":"http","interval_seconds":9}"#,
        r#"{"name":"probe","check_type":"http","interval_seconds":2147483648}"#,
        r#"{"name":"probe","check_type":"http","enabled":"true"}"#,
        r#"{"name":"probe","check_type":"http","check_config":null}"#,
    ] {assert_eq!(client.post_json(path,body.as_bytes()).unwrap().status,422,"{body}");}
    let body=br#"{"name":"native-health","check_type":"http","check_config":{"url":"https://example.test/status"}}"#;
    let mut probe=db.connect();
    probe.batch("CREATE FUNCTION reject_health_create() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.name='native-health' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_health_create AFTER INSERT ON health_checks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_health_create();").unwrap();
    let rejected=client.post_json(path,body).unwrap();
    assert_eq!(rejected.status,503);
    assert!(matches!(object(&rejected.body)["health_check_id"],Value::String(_)));
    assert_eq!(probe.query("SELECT count(*)::text FROM health_checks WHERE name='native-health'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_health_create ON health_checks; DROP FUNCTION reject_health_create();").unwrap();
    let created=client.post_json(path,body).unwrap();
    assert_eq!(created.status,201);
    let created=object(&created.body);
    let Value::String(id)=&created["id"] else {panic!("id");};
    assert_eq!(created["tenant_id"],Value::String("t1".into()));
    assert!(matches!(created["user_id"],Value::String(_)));
    assert_eq!(created["interval_seconds"],300_i64.into());
    assert_eq!(created["enabled"],Value::Bool(true));
    assert_eq!(created["last_status"],Value::String("unknown".into()));
    assert_eq!(created["next_check_at"],created["created_at"]);
    let detail=format!("{path}/{id}");
    probe.query("UPDATE health_checks SET last_status='failed',consecutive_failures=7,last_result='{\"reason\":\"fixture\"}'::jsonb WHERE id=$1",&[Some(id)]).unwrap();
    assert_eq!(send("PUT",&detail,r#"{"check_type":"metric"}"#).status,422);
    assert_eq!(send("PUT",&detail,r#"{"last_status":"healthy"}"#).status,422);
    assert_eq!(send("PUT",&detail,r#"{}"#).status,422);
    let updated=send("PUT",&detail,r#"{"enabled":false,"interval_seconds":60,"description":"edited"}"#);
    assert_eq!(updated.status,200);
    let updated=object(&updated.body);
    assert_eq!(updated["enabled"],Value::Bool(false));
    assert_eq!(updated["interval_seconds"],60_i64.into());
    assert_eq!(updated["last_status"],Value::String("failed".into()));
    assert_eq!(updated["consecutive_failures"],7_i64.into());
    assert_eq!(updated["next_check_at"],created["next_check_at"]);
    probe.batch("INSERT INTO health_checks(id,tenant_id,name,check_type,last_status,created_at) VALUES ('health-a-foreign','t2','foreign','metric','degraded','2099-01-01'),('health-b-own','t1','own','metric','degraded','2099-01-01'),('health-c-own','t1','own2','metric','degraded','2099-01-01');").unwrap();
    let foreign=format!("{path}/health-a-foreign");
    assert_eq!(client.get_json(&foreign).unwrap().status,404);
    assert_eq!(send("PUT",&foreign,r#"{"name":"changed"}"#).status,404);
    assert_eq!(send("DELETE",&foreign,"").status,404);
    let listed=client.get_json(&format!("{path}?check_type=metric&last_status=degraded&limit=1&offset=1")).unwrap();
    assert_eq!(listed.status,200);
    let Value::Array(listed)=json::parse(std::str::from_utf8(&listed.body).unwrap()).unwrap() else {panic!("array");};
    assert_eq!(listed.len(),1);
    let Value::Object(row)=&listed[0] else {panic!("row");};
    assert_eq!(row["id"],Value::String("health-c-own".into()));
    for q in ["tenant_id=t2","limit=0","limit=201","offset=-1","limit=1&limit=2","last_status=oops","check_type=%00"] {
        assert_eq!(client.get_json(&format!("{path}?{q}")).unwrap().status,422);
    }
    probe.batch("CREATE FUNCTION reject_health_change() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF OLD.name='native-health' THEN RAISE EXCEPTION 'test'; END IF; RETURN OLD; END $$; CREATE CONSTRAINT TRIGGER reject_health_change AFTER UPDATE OR DELETE ON health_checks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_health_change();").unwrap();
    assert_eq!(send("PUT",&detail,r#"{"name":"lost"}"#).status,503);
    assert_eq!(send("DELETE",&detail,"").status,503);
    assert_eq!(object(&client.get_json(&detail).unwrap().body)["name"],Value::String("native-health".into()));
    probe.batch("DROP TRIGGER reject_health_change ON health_checks; DROP FUNCTION reject_health_change();").unwrap();
    assert_eq!(send("DELETE",&detail,"").status,204);
    assert_eq!(send("DELETE",&detail,"").status,404);
    assert_eq!(client.get_json(&detail).unwrap().status,404);
    probe.batch("UPDATE health_checks SET last_result=jsonb_build_object('large',repeat('x',600000)) WHERE id IN ('health-b-own','health-c-own');").unwrap();
    assert_eq!(client.get_json(&format!("{path}?check_type=metric&last_status=degraded")).unwrap().status,413);
    assert_eq!(client.get_json(&format!("{path}?check_type=metric&last_status=degraded&limit=1")).unwrap().status,200);
}

fn exercise_health_queue(db:&Database) {
    use codetether_api::{json::{Object,Value},postgres::{usage::Config,health_queue::{sweep,Event,Report},execution_claim::Error},timestamp::Timestamp};
    let config=Config{password: db.password(), endpoint: db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    let now=Timestamp::from_value(&Value::String("2026-01-03T00:00:00Z".into())).unwrap();
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO tenants(id,realm_name) VALUES ('queue-health','queue-health');
        INSERT INTO tasks(id,tenant_id,title,prompt,status,started_at) VALUES
        ('hq-pending','queue-health','pending','test','pending',NULL),
        ('hq-stuck','queue-health','stuck','test','running','2026-01-02 23:54:59Z'),
        ('hq-boundary','queue-health','boundary','test','running','2026-01-02 23:55:00Z'),
        ('hq-future','queue-health','future','test','running','2026-01-03 00:01:00Z'),
        ('hq-no-start','queue-health','no-start','test','running',NULL),
        ('hq-foreign-pending','t2','pending','test','pending',NULL);
        INSERT INTO health_checks(id,tenant_id,name,check_type,check_config,consecutive_failures,interval_seconds) VALUES
        ('hq-a-healthy','queue-health','healthy','task_queue','{"max_pending":1,"max_stuck":1}',8,30),
        ('hq-b-degraded','queue-health','degraded','task_queue','{"max_pending":0,"max_stuck":1}',2,30),
        ('hq-c-failed','queue-health','failed','task_queue','{"max_pending":0,"max_stuck":0}',4,30),
        ('hq-d-invalid','queue-health','invalid','task_queue','{"max_pending":-1}',0,30),
        ('hq-foreign','t2','foreign','task_queue','{}',0,30),
        ('hq-other-type','queue-health','http','http','{}',0,30),
        ('hq-disabled','queue-health','disabled','task_queue','{}',0,30),
        ('hq-later','queue-health','later','task_queue','{}',0,30);
        UPDATE health_checks SET enabled=false WHERE id='hq-disabled';
        UPDATE health_checks SET next_check_at='2026-01-03 00:00:01Z' WHERE id='hq-later';"#).unwrap();
    let events=std::cell::RefCell::new(Vec::<Event>::new());
    let publish=|event:&Event| {
        let Value::Object(data)=&event.data else{panic!("object");};
        assert_eq!(data["tenant_id"],Value::String("queue-health".into()));
        let Value::String(id)=&data["health_check_id"] else{panic!("id");};
        let mut check=db.connect();
        assert_eq!(check.query("SELECT last_status FROM health_checks WHERE id=$1",&[Some(id)]).unwrap().rows,
            vec![vec![Some(match &data["status"]{Value::String(s)=>s.clone(),_=>panic!("status")})]]);
        events.borrow_mut().push(event.clone());
        Err::<(),()>(())
    };
    probe.batch("CREATE FUNCTION reject_queue_health() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='hq-a-healthy' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_queue_health AFTER UPDATE ON health_checks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_queue_health();").unwrap();
    assert_eq!(sweep(&config,"queue-health",&now,100,publish),Err(Error::OutcomeUnknown));
    assert!(events.borrow().is_empty());
    assert_eq!(probe.query("SELECT count(*)::text FROM health_checks WHERE tenant_id='queue-health' AND last_checked_at IS NOT NULL",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_queue_health ON health_checks; DROP FUNCTION reject_queue_health();").unwrap();
    // A locked due row is skipped without blocking the rest of the batch.
    let mut locked=db.connect();
    locked.batch("BEGIN; SELECT id FROM health_checks WHERE id='hq-a-healthy' FOR UPDATE;").unwrap();
    assert_eq!(sweep(&config,"queue-health",&now,1,publish).unwrap(),Report{degraded:1,publication_failed:1,..Default::default()});
    locked.batch("ROLLBACK;").unwrap();
    assert_eq!(sweep(&config,"queue-health",&now,100,publish).unwrap(),Report{healthy:1,failed:2,publication_failed:3,..Default::default()});
    assert_eq!(sweep(&config,"queue-health",&now,100,publish).unwrap(),Report::default());
    assert_eq!(events.borrow().len(),4);
    let stored=probe.query("SELECT id,last_status,consecutive_failures::text,(next_check_at='2026-01-03 00:00:30Z'::timestamptz)::text FROM health_checks WHERE id IN ('hq-a-healthy','hq-b-degraded','hq-c-failed','hq-d-invalid') ORDER BY id",&[]).unwrap().rows;
    assert_eq!(stored,vec![
        vec![Some("hq-a-healthy".into()),Some("healthy".into()),Some("0".into()),Some("true".into())],
        vec![Some("hq-b-degraded".into()),Some("degraded".into()),Some("3".into()),Some("true".into())],
        vec![Some("hq-c-failed".into()),Some("failed".into()),Some("5".into()),Some("true".into())],
        vec![Some("hq-d-invalid".into()),Some("failed".into()),Some("1".into()),Some("true".into())],
    ]);
    assert_eq!(probe.query("SELECT count(*)::text FROM health_checks WHERE id IN ('hq-foreign','hq-disabled','hq-later','hq-other-type') AND last_checked_at IS NOT NULL",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    for event in events.borrow().iter() {
        let Value::Object(data)=&event.data else{unreachable!()};
        if data["status"]!=Value::String("failed".into()) {
            assert_eq!(data["result"],Value::Object(Object::from([("pending_tasks".into(),1_i64.into()),("stuck_tasks".into(),1_i64.into())])));
        }
    }
    assert!(matches!(sweep(&config,"",&now,100,publish),Err(Error::Invalid)));
    assert!(matches!(sweep(&config,"queue-health",&now,0,publish),Err(Error::Invalid)));
    probe.batch("DELETE FROM tasks WHERE id LIKE 'hq-%'; DELETE FROM health_checks WHERE id LIKE 'hq-%'; DELETE FROM tenants WHERE id='queue-health';").unwrap();
}

fn exercise_runtime_health<A>(db:&Database,runtime:&mut codetether_api::postgres::conversation_runtime::Runtime<A>,identity:&impl codetether_api::policy::access::IdentityVerifier){
    use codetether_api::{json::{Object,Value},policy::access::IdentityVerifier,postgres::{execution_claim::Error,health_queue::Event},protocol::rpc::tasks::AccessError};
    struct Verified(Object);
    impl IdentityVerifier for Verified{fn verify(&self)->Result<Object,AccessError>{Ok(self.0.clone())}}
    let mut claims=identity.verify().unwrap();
    claims.insert("tenant_id".into(),Value::String("runtime-health".into()));
    let verified=Verified(claims.clone());
    claims.insert("roles".into(),Value::Array(vec![Value::String("viewer".into())]));
    let denied=Verified(claims);
    let discard=|_:&Event|Ok::<(),()>(());
    assert!(matches!(runtime.start_health_worker(&denied,Duration::from_millis(20),10,discard),Err(Error::Forbidden)));
    assert!(matches!(runtime.start_health_worker(&verified,Duration::ZERO,10,discard),Err(Error::Invalid)));
    let mut probe=db.connect();
    probe.batch("INSERT INTO tenants(id,realm_name) VALUES ('runtime-health','runtime-health'); INSERT INTO health_checks(id,tenant_id,name,check_type) VALUES ('runtime-health-check','runtime-health','test','task_queue'),('runtime-health-foreign','t2','foreign','task_queue');").unwrap();
    let calls=std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count=calls.clone();
    runtime.start_health_worker(&verified,Duration::from_secs(3600),10,move |event:&Event|{
        assert_eq!(event.kind,"health.check.passed");
        count.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
        Err::<(),()>(())
    }).unwrap();
    assert!(matches!(runtime.start_health_worker(&verified,Duration::from_millis(20),10,discard),Err(Error::Conflict)));
    let deadline=std::time::Instant::now()+Duration::from_secs(10);
    loop {
        if runtime.loops.health_status("runtime-health").unwrap().unwrap().healthy==1{break;}
        assert!(std::time::Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let start=std::time::Instant::now();
    let status=runtime.loops.stop_health("runtime-health").unwrap().unwrap();
    assert!(start.elapsed()<Duration::from_secs(2));
    assert_eq!(status.healthy,1);
    assert_eq!(status.publication_failed,1);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),1);
    assert!(runtime.loops.stop_health("runtime-health").unwrap().is_none());
    assert_eq!(probe.query("SELECT last_checked_at::text FROM health_checks WHERE id='runtime-health-foreign'",&[]).unwrap().rows,vec![vec![None]]);
    // A failed COMMIT must halt polling and publish no event.
    probe.batch("UPDATE health_checks SET next_check_at=NULL WHERE id='runtime-health-check'; CREATE FUNCTION reject_runtime_health() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='runtime-health-check' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_runtime_health AFTER UPDATE ON health_checks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_runtime_health();").unwrap();
    let count=calls.clone();
    runtime.start_health_worker(&verified,Duration::from_millis(20),10,move |_:&Event|{
        count.fetch_add(1,std::sync::atomic::Ordering::SeqCst);Ok::<(),()>(())
    }).unwrap();
    let deadline=std::time::Instant::now()+Duration::from_secs(10);
    loop{
        if runtime.loops.health_status("runtime-health").unwrap().unwrap().halted_unknown_commit{break;}
        assert!(std::time::Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    runtime.loops.shutdown().unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),1);
    assert!(runtime.loops.health_status("runtime-health").unwrap().is_none());
    probe.batch("DROP TRIGGER reject_runtime_health ON health_checks; DROP FUNCTION reject_runtime_health(); DELETE FROM health_checks WHERE id IN ('runtime-health-check','runtime-health-foreign'); DELETE FROM tenants WHERE id='runtime-health';").unwrap();
}

fn exercise_rule_dispatch(db:&Database,workspace:&codetether_api::conversations::access::WorkspaceBinding,read_only:&codetether_api::conversations::access::WorkspaceBinding,now:&codetether_api::timestamp::Timestamp){
    exercise_cronjob_dispatch(db,workspace,read_only,now);
    use codetether_api::{execution::AgentTask,json::{self},postgres::{usage::Config,rule_dispatch::{dispatch,Request,Trigger},execution_claim::Error},routing};
    let config=Config{password: db.password(), endpoint: db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action) VALUES
        ('native-rule-event','t1','event','event','{"event_type":"task.updated","filter":{"status":["failed","cancelled"],"scope":"build"}}','{"codebase_id":"create-workspace","prompt":"Investigate failure","metadata":{"user_id":"forged","tenant_id":"t2","rule_id":"forged"}}'),
        ('native-rule-foreign','t2','foreign','event','{"event_type":"task.updated"}','{"codebase_id":"create-workspace","prompt":"Foreign"}'),
        ('native-rule-health','t1','health','threshold','{"health_check_id":"native-rule-check","condition":"status != ''healthy''","consecutive":3}','{"codebase_id":"create-workspace","prompt":"Check health"}');
        INSERT INTO health_checks(id,tenant_id,name,check_type,last_status,last_checked_at,last_result,consecutive_failures) VALUES
        ('native-rule-check','t1','check','task_queue','failed',NOW(),'{"stuck_tasks":2}',2),
        ('native-rule-foreign-check','t2','foreign','task_queue','failed',NOW(),'{}',4);"#).unwrap();
    let data=json::parse(r#"{"status":"failed","scope":"build"}"#).unwrap();
    let other=json::parse(r#"{"status":"completed","scope":"build"}"#).unwrap();
    let calls=std::cell::Cell::new(0);
    let publish=|task:&AgentTask|{
        let mut conn=db.connect();
        assert_eq!(conn.query("SELECT status FROM tasks WHERE id=$1",&[Some(task.id())]).unwrap().rows,vec![vec![Some("pending".into())]]);
        assert_eq!(conn.query("SELECT outcome FROM autonomous_decisions WHERE task_id=$1 AND source='rule_engine'",&[Some(task.id())]).unwrap().rows,vec![vec![Some("pending".into())]]);
        calls.set(calls.get()+1);
        Err::<(),()>(())
    };
    let run=|rule,task,trigger|dispatch(&config,&routing::Config::default(),Request{workspace,rule_id:rule,run_id:&format!("{task}-run"),task_id:task,now,trigger},&publish);
    assert!(matches!(dispatch(&config,&routing::Config::default(),Request{workspace:read_only,rule_id:"native-rule-event",run_id:"read-only-run",task_id:"read-only-task",now,trigger:Trigger::Event{tenant:"t1",kind:"task.updated",data:&data}},&publish),Err(Error::Forbidden)));
    assert!(matches!(run("native-rule-event","wrong-tenant",Trigger::Event{tenant:"t2",kind:"task.updated",data:&data}),Err(Error::Forbidden)));
    assert!(matches!(run("native-rule-foreign","foreign-rule",Trigger::Event{tenant:"t1",kind:"task.updated",data:&data}),Err(Error::Forbidden)));
    assert!(run("native-rule-event","no-match",Trigger::Event{tenant:"t1",kind:"task.updated",data:&other}).unwrap().is_none());
    assert!(run("native-rule-event","wrong-event",Trigger::Event{tenant:"t1",kind:"other",data:&data}).unwrap().is_none());
    probe.batch("CREATE FUNCTION reject_rule_audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.source='rule_engine' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_rule_audit AFTER INSERT ON autonomous_decisions DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_rule_audit();").unwrap();
    assert!(matches!(run("native-rule-event","rollback-rule-task",Trigger::Event{tenant:"t1",kind:"task.updated",data:&data}),Err(Error::OutcomeUnknown)));
    assert_eq!(calls.get(),0);
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE id='rollback-rule-task'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM agent_rule_runs WHERE rule_id='native-rule-event'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_rule_audit ON autonomous_decisions; DROP FUNCTION reject_rule_audit();").unwrap();
    let created=run("native-rule-event","event-rule-task",Trigger::Event{tenant:"t1",kind:"task.updated",data:&data}).unwrap().unwrap();
    assert_eq!(created.publication,Err(()));
    assert_eq!(calls.get(),1);
    assert_eq!(probe.query("SELECT metadata->>'tenant_id',metadata->>'rule_id',metadata->>'user_id',metadata->>'rule_run_id' FROM tasks WHERE id='event-rule-task'",&[]).unwrap().rows,vec![vec![Some("t1".into()),Some("native-rule-event".into()),None,Some("event-rule-task-run".into())]]);
    assert!(run("native-rule-event","cooldown-rule-task",Trigger::Event{tenant:"t1",kind:"task.updated",data:&data}).unwrap().is_none());
    assert_eq!(probe.query("SELECT status,task_id FROM agent_rule_runs WHERE id='cooldown-rule-task-run'",&[]).unwrap().rows,vec![vec![Some("cooldown_skipped".into()),None]]);
    probe.query("UPDATE agent_rules SET last_triggered_at=$1::timestamptz-interval '300 seconds' WHERE id='native-rule-event'",&[Some(&now.isoformat())]).unwrap();
    assert!(run("native-rule-event","boundary-rule-task",Trigger::Event{tenant:"t1",kind:"task.updated",data:&data}).unwrap().is_some());
    assert!(run("native-rule-health","insufficient-health",Trigger::Health{check_id:"native-rule-check"}).unwrap().is_none());
    probe.batch("UPDATE health_checks SET consecutive_failures=3 WHERE id='native-rule-check';").unwrap();
    assert!(run("native-rule-health","health-rule-task",Trigger::Health{check_id:"native-rule-check"}).unwrap().is_some());
    probe.batch(r#"UPDATE agent_rules SET trigger_config='{"health_check_id":"native-rule-foreign-check","condition":"status == ''failed''"}',last_triggered_at=NULL WHERE id='native-rule-health';"#).unwrap();
    assert!(matches!(run("native-rule-health","foreign-health-task",Trigger::Health{check_id:"native-rule-foreign-check"}),Err(Error::Forbidden)));
    probe.batch(r#"UPDATE agent_rules SET trigger_config='{"health_check_id":"native-rule-check","condition":"run arbitrary code"}' WHERE id='native-rule-health';"#).unwrap();
    assert!(matches!(run("native-rule-health","invalid-health-condition",Trigger::Health{check_id:"native-rule-check"}),Err(Error::Invalid)));
    probe.batch(r#"UPDATE agent_rules SET trigger_config='{"health_check_id":"native-rule-check","condition":"absent != ''anything''"}' WHERE id='native-rule-health';"#).unwrap();
    assert!(run("native-rule-health","missing-field-condition",Trigger::Health{check_id:"native-rule-check"}).unwrap().is_none());
    probe.batch(r#"UPDATE agent_rules SET trigger_config='{"health_check_id":"native-rule-check","condition":"stuck_tasks == ''2''"}' WHERE id='native-rule-health';"#).unwrap();
    assert!(run("native-rule-health","result-field-condition",Trigger::Health{check_id:"native-rule-check"}).unwrap().is_some());
    probe.batch(r#"UPDATE agent_rules SET enabled=false WHERE id='native-rule-event';"#).unwrap();
    assert!(run("native-rule-event","disabled-rule",Trigger::Event{tenant:"t1",kind:"task.updated",data:&data}).unwrap().is_none());
    probe.batch(r#"INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action) VALUES
        ('native-rule-race','t1','race','event','{"event_type":"race"}','{"codebase_id":"create-workspace","prompt":"Race"}');"#).unwrap();
    let race=|id:&str|{
        dispatch(&config,&routing::Config::default(),Request{
            workspace,rule_id:"native-rule-race",run_id:&format!("{id}-run"),task_id:id,now,
            trigger:Trigger::Event{tenant:"t1",kind:"race",data:&data},
        },&|_:&AgentTask|Ok::<(),()>(())).unwrap().is_some()
    };
    let created=std::thread::scope(|scope|{
        let a=scope.spawn(||race("rule-race-a"));
        let b=scope.spawn(||race("rule-race-b"));
        usize::from(a.join().unwrap())+usize::from(b.join().unwrap())
    });
    assert_eq!(created,1);
    assert_eq!(probe.query("SELECT status,count(*)::text FROM agent_rule_runs WHERE rule_id='native-rule-race' GROUP BY status ORDER BY status",&[]).unwrap().rows,
        vec![vec![Some("cooldown_skipped".into()),Some("1".into())],vec![Some("task_created".into()),Some("1".into())]]);
    assert_eq!(calls.get(),4);
    let payload=probe.query("SELECT trigger_payload->>'check_status',trigger_payload->'check_result'->>'stuck_tasks' FROM agent_rule_runs WHERE id='health-rule-task-run'",&[]).unwrap().rows;
    assert_eq!(payload,vec![vec![Some("failed".into()),Some("2".into())]]);
    assert_eq!(probe.query("SELECT trigger_count::text FROM agent_rules WHERE id='native-rule-event'",&[]).unwrap().rows,vec![vec![Some("2".into())]]);
    exercise_rule_event_receipts(db,workspace,read_only,now);
    exercise_cron_rules(db,workspace,now);
}

fn exercise_rule_scan(db:&Database,workspace:&codetether_api::conversations::access::WorkspaceBinding,read_only:&codetether_api::conversations::access::WorkspaceBinding,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{execution::AgentTask,json::{self},postgres::{usage::Config,rule_scan::{evaluate,Evaluation},rule_dispatch::Trigger,execution_claim::Error},routing};
    let config=Config{password: db.password(), endpoint: db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action) VALUES
        ('scan-a-invalid','t1','invalid','event','{"event_type":"scan","filter":"invalid"}','{"codebase_id":"create-workspace","prompt":"invalid"}'),
        ('scan-b-valid','t1','valid','event','{"event_type":"scan"}','{"codebase_id":"create-workspace","prompt":"valid"}'),
        ('scan-c-foreign','t2','foreign','event','{"event_type":"scan"}','{"codebase_id":"create-workspace","prompt":"foreign"}'),
        ('scan-d-workspace','t1','workspace','event','{"event_type":"scan"}','{"codebase_id":"different-workspace","prompt":"workspace"}'),
        ('scan-e-disabled','t1','disabled','event','{"event_type":"scan"}','{"codebase_id":"create-workspace","prompt":"disabled"}'),
        ('scan-health','t1','health','threshold','{"health_check_id":"native-rule-check","condition":"status == ''failed''"}','{"codebase_id":"create-workspace","prompt":"health"}');
        UPDATE agent_rules SET enabled=false WHERE id='scan-e-disabled';"#).unwrap();
    let data=json::parse("{}").unwrap();
    let calls=std::cell::Cell::new(0);
    let publish=|_:&AgentTask|{calls.set(calls.get()+1);Err::<(),()>(())};
    let page=|after,limit,trigger|evaluate(&config,&routing::Config::default(),Evaluation{workspace,after,limit,now,trigger},&publish);
    let event=Trigger::Event{tenant:"t1",kind:"scan",data:&data};
    assert!(matches!(evaluate(&config,&routing::Config::default(),Evaluation{workspace:read_only,after:None,limit:1,now,trigger:event},&publish),Err(Error::Forbidden)));
    assert!(matches!(page(None,0,event),Err(Error::Invalid)));
    assert!(matches!(page(None,1,Trigger::Event{tenant:"t2",kind:"scan",data:&data}),Err(Error::Forbidden)));
    let first=page(None,1,event).unwrap();
    assert_eq!(first.failed_rules,vec!["scan-a-invalid"]);
    assert_eq!(first.dispatched,0);
    assert_eq!(first.next_cursor.as_deref(),Some("scan-a-invalid"));
    let second=page(first.next_cursor.as_deref(),1,event).unwrap();
    assert_eq!(second.dispatched,1);
    assert_eq!(second.publication_failed,1);
    assert!(second.next_cursor.is_none());
    assert_eq!(calls.get(),1);
    assert_eq!(page(Some("scan-a-invalid"),1,event).unwrap().skipped,1);
    assert!(matches!(page(None,10,Trigger::Health{check_id:"native-rule-foreign-check"}),Err(Error::Forbidden)));
    let health=page(None,10,Trigger::Health{check_id:"native-rule-check"}).unwrap();
    assert_eq!(health.dispatched,1);
    assert_eq!(health.skipped,1); // the previously dispatched native-rule-health is cooling down
    assert_eq!(calls.get(),2);
    probe.batch(r#"INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action) VALUES
        ('scan-uncertain-a','t1','uncertain','event','{"event_type":"uncertain"}','{"codebase_id":"create-workspace","prompt":"uncertain"}'),
        ('scan-uncertain-b','t1','unprocessed','event','{"event_type":"uncertain"}','{"codebase_id":"create-workspace","prompt":"unprocessed"}');
        CREATE FUNCTION reject_scan_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='scan-uncertain-a' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$;
        CREATE CONSTRAINT TRIGGER reject_scan_commit AFTER UPDATE ON agent_rules DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_scan_commit();"#).unwrap();
    let unknown=page(None,10,Trigger::Event{tenant:"t1",kind:"uncertain",data:&data}).unwrap();
    let attempt=unknown.uncertain.unwrap();
    assert_eq!(attempt.rule_id,"scan-uncertain-a");
    assert!(unknown.next_cursor.is_none());
    assert_eq!(unknown.dispatched,0);
    assert_eq!(calls.get(),2);
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE id=$1",&[Some(&attempt.task_id)]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT trigger_count::text FROM agent_rules WHERE id='scan-uncertain-b'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_scan_commit ON agent_rules; DROP FUNCTION reject_scan_commit();").unwrap();
    // Stored ownership/path still bounds a previously authorized grant.
    probe.query("UPDATE workspaces SET path=path||'/changed' WHERE id=$1",&[Some(workspace.id())]).unwrap();
    assert!(matches!(page(None,10,event),Err(Error::Forbidden)));
    probe.query("UPDATE workspaces SET path=$2 WHERE id=$1",&[Some(workspace.id()),Some(workspace.path())]).unwrap();
}

fn exercise_runtime_rules<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,identity:&impl codetether_api::policy::access::IdentityVerifier,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{Object,Value},policy::access::IdentityVerifier,postgres::{execution_claim::Error,rule_runtime::Page,rule_dispatch::Trigger},protocol::rpc::tasks::AccessError,workers::Registration};
    struct Verified(Object);
    impl IdentityVerifier for Verified{fn verify(&self)->Result<Object,AccessError>{Ok(self.0.clone())}}
    let mut claims=identity.verify().unwrap();
    claims.insert("roles".into(),Value::Array(vec![Value::String("viewer".into())]));
    let denied=Verified(claims);
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO workers(worker_id,name,tenant_id,status) VALUES ('runtime-rule-worker','runtime-rule-profile','t1','active');
        INSERT INTO workspaces(id,name,path,tenant_id,worker_id) VALUES ('runtime-rule-workspace','Rule','/runtime-rule','t1','runtime-rule-worker');
        INSERT INTO worker_profiles(slug,name,tenant_id,is_builtin,allowed_tools) VALUES ('runtime-rule-profile','Rule profile','t1',false,'["read"]');
        INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action) VALUES
        ('runtime-rule-a','t1','First','event','{"event_type":"runtime.test"}','{"codebase_id":"runtime-rule-workspace","prompt":"Investigate","agent_type":"explore","worker_personality":"runtime-rule-profile"}'),
        ('runtime-rule-b','t1','Second','event','{"event_type":"runtime.test"}','{"codebase_id":"runtime-rule-workspace","prompt":"Investigate second","agent_type":"explore","worker_personality":"runtime-rule-profile"}');"#).unwrap();
    let (_,stream)=runtime.workers.connect(Registration{
        tenant:"t1".into(),id:"runtime-rule-worker".into(),agent_name:"runtime-rule-profile".into(),
        codebases:vec!["runtime-rule-workspace".into()],capabilities:vec![],
    },now,None).unwrap();
    let data=Value::Object(Object::new());
    let page=|after|Page{trigger:Trigger::Event{tenant:"t1",kind:"runtime.test",data:&data},after,limit:1,now};
    assert!(matches!(runtime.evaluate_rule_page(&denied,"runtime-rule-workspace",page(None)),Err(Error::Forbidden)));
    assert!(matches!(runtime.evaluate_rule_page(identity,"w2",page(None)),Err(Error::Forbidden)));
    assert!(matches!(runtime.evaluate_rule_page(identity,"runtime-rule-workspace",Page{trigger:Trigger::Event{tenant:"t2",kind:"runtime.test",data:&data},after:None,limit:1,now}),Err(Error::Forbidden)));
    let result=runtime.evaluate_rule_page(identity,"runtime-rule-workspace",page(None)).unwrap();
    assert_eq!(result.evaluation.dispatched,1);
    assert_eq!(result.evaluation.publication_failed,1);
    assert_eq!(result.workers_notified,1);
    assert_eq!(result.notification_failed,0);
    assert_eq!(result.evaluation.next_cursor.as_deref(),Some("runtime-rule-a"));
    let stream=stream.with_deadline(std::time::SystemTime::now()+Duration::from_millis(200)).unwrap();
    let delivered=receive_submission_stream(stream);
    assert!(delivered.contains("event: task_available"));
    assert!(delivered.contains("persona_scoping"));
    assert!(delivered.contains("read"));
    assert!(matches!(runtime.evaluate_rule_page(&denied,"runtime-rule-workspace",page(result.evaluation.next_cursor.as_deref())),Err(Error::Forbidden)));
    assert_eq!(probe.query("SELECT trigger_count::text FROM agent_rules WHERE id='runtime-rule-b'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    // A profile becoming foreign denies worker delivery while generic events
    // and the already committed task remain independently observable.
    probe.batch("UPDATE worker_profiles SET tenant_id='t2',system_prompt='PRIVATE-RULE-PROMPT' WHERE slug='runtime-rule-profile';").unwrap();
    let result=runtime.evaluate_rule_page(identity,"runtime-rule-workspace",page(Some("runtime-rule-a"))).unwrap();
    assert_eq!(result.evaluation.dispatched,1);
    assert_eq!(result.evaluation.publication_failed,1);
    assert_eq!(result.notification_failed,1);
    assert_eq!(result.workers_notified,0);
    assert!(result.evaluation.next_cursor.is_none());
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE workspace_id='runtime-rule-workspace' AND prompt LIKE '%PRIVATE-RULE-PROMPT%'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    runtime.workers.remove("t1","runtime-rule-worker").unwrap();
    probe.batch("DELETE FROM autonomous_decisions WHERE decision_data->>'rule_id' IN ('runtime-rule-a','runtime-rule-b'); DELETE FROM agent_rules WHERE id IN ('runtime-rule-a','runtime-rule-b'); DELETE FROM tasks WHERE workspace_id='runtime-rule-workspace'; DELETE FROM workspaces WHERE id='runtime-rule-workspace'; DELETE FROM workers WHERE worker_id='runtime-rule-worker'; DELETE FROM worker_profiles WHERE slug='runtime-rule-profile';").unwrap();
}

fn exercise_health_rules<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,identity:&impl codetether_api::policy::access::IdentityVerifier,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{Object,Value},policy::access::IdentityVerifier,postgres::{health_rules::Sweep,health_queue::Event,rule_runtime::Page,rule_dispatch::Trigger,execution_claim::Error},protocol::rpc::tasks::AccessError};
    struct Verified(Object);
    impl IdentityVerifier for Verified{fn verify(&self)->Result<Object,AccessError>{Ok(self.0.clone())}}
    let mut claims=identity.verify().unwrap();
    claims.insert("tenant_id".into(),Value::String("health-rules".into()));
    let verified=Verified(claims.clone());
    claims.insert("roles".into(),Value::Array(vec![Value::String("viewer".into())]));
    let denied=Verified(claims);
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO tenants(id,realm_name) VALUES ('health-rules','health-rules');
        INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('health-rules-workspace','Health rules','/health-rules','health-rules');
        INSERT INTO health_checks(id,tenant_id,name,check_type,check_config) VALUES ('health-rules-check','health-rules','Queue','task_queue','{"max_pending":0}');
        INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('health-rules-pending','health-rules','Pending','Pending','pending');
        INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action) VALUES
        ('health-rules-a','health-rules','a','threshold','{"health_check_id":"health-rules-check","condition":"status == ''degraded''"}','{"codebase_id":"health-rules-workspace","prompt":"Investigate"}'),
        ('health-rules-b','health-rules','b','threshold','{"health_check_id":"health-rules-check","condition":"status == ''degraded''"}','{"codebase_id":"health-rules-workspace","prompt":"Investigate second"}');"#).unwrap();
    let workspaces=vec!["health-rules-workspace".into()];
    let args=||Sweep{workspaces:&workspaces,check_limit:10,rule_page_size:1,rule_page_budget:1,now};
    let calls=std::cell::Cell::new(0);
    let publish=|event:&Event|{
        assert_eq!(event.kind,"health.check.degraded");
        assert_eq!(db.connect().query("SELECT last_status FROM health_checks WHERE id='health-rules-check'",&[]).unwrap().rows,vec![vec![Some("degraded".into())]]);
        calls.set(calls.get()+1);
        Err::<(),()>(())
    };
    assert!(matches!(runtime.sweep_health_rules(&denied,args(),publish),Err(Error::Forbidden)));
    let bad_scope=vec!["health-rules-workspace".into(),"w2".into()];
    assert!(matches!(runtime.sweep_health_rules(&verified,Sweep{workspaces:&bad_scope,..args()},publish),Err(Error::Forbidden)));
    assert_eq!(probe.query("SELECT last_checked_at::text FROM health_checks WHERE id='health-rules-check'",&[]).unwrap().rows,vec![vec![None]]);
    let report=runtime.sweep_health_rules(&verified,args(),publish).unwrap();
    assert_eq!(report.health.degraded,1);
    assert_eq!(report.health.publication_failed,1);
    assert_eq!(report.evaluated.len(),1);
    assert_eq!(report.evaluated[0].result.as_ref().unwrap().evaluation.dispatched,1);
    assert_eq!(report.pending.len(),1);
    let next=&report.pending[0];
    assert_eq!(next.after.as_deref(),Some("health-rules-a"));
    let continued=runtime.evaluate_rule_page(&verified,&next.workspace,Page{
        trigger:Trigger::Health{check_id:&next.health_check_id},after:next.after.as_deref(),limit:1,now,
    }).unwrap();
    assert_eq!(continued.evaluation.dispatched,1);
    assert!(continued.evaluation.next_cursor.is_none());
    assert_eq!(calls.get(),1);
    let none=runtime.sweep_health_rules(&verified,args(),publish).unwrap();
    assert!(none.evaluated.is_empty());
    assert!(none.pending.is_empty());
    assert_eq!(calls.get(),1);
    probe.batch("UPDATE health_checks SET next_check_at=NULL WHERE id='health-rules-check'; UPDATE agent_rules SET last_triggered_at=NULL WHERE tenant_id='health-rules'; CREATE FUNCTION reject_health_rule() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='health-rules-a' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_health_rule AFTER UPDATE ON agent_rules DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_health_rule();").unwrap();
    let stopped=runtime.sweep_health_rules(&verified,Sweep{rule_page_budget:10,..args()},publish).unwrap();
    assert_eq!(stopped.health.degraded,1);
    assert_eq!(stopped.evaluated.len(),1);
    let uncertain=stopped.evaluated[0].result.as_ref().unwrap().evaluation.uncertain.as_ref().unwrap();
    assert_eq!(uncertain.rule_id,"health-rules-a");
    assert_eq!(stopped.pending.len(),1);
    assert!(stopped.pending[0].after.is_none());
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE id=$1",&[Some(&uncertain.task_id)]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT trigger_count::text FROM agent_rules WHERE id='health-rules-b'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    probe.batch("DROP TRIGGER reject_health_rule ON agent_rules; DROP FUNCTION reject_health_rule(); DELETE FROM autonomous_decisions WHERE tenant_id='health-rules'; DELETE FROM agent_rules WHERE tenant_id='health-rules'; DELETE FROM health_checks WHERE tenant_id='health-rules'; DELETE FROM tasks WHERE tenant_id='health-rules'; DELETE FROM workspaces WHERE tenant_id='health-rules'; DELETE FROM tenants WHERE id='health-rules';").unwrap();
}

fn exercise_health_scheduler<A>(db:&Database,runtime:&mut codetether_api::postgres::conversation_runtime::Runtime<A>,identity:&impl codetether_api::policy::access::IdentityVerifier){
    use codetether_api::{json::{Object,Value},policy::access::IdentityVerifier,postgres::{health_rule_worker::Options,health_queue::Event,execution_claim::Error},protocol::rpc::tasks::AccessError};
    use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
    struct Live{claims:Object,revoked:AtomicBool}
    impl IdentityVerifier for Live{
        fn verify(&self)->Result<Object,AccessError>{
            let mut claims=self.claims.clone();
            if self.revoked.load(Ordering::SeqCst){claims.insert("roles".into(),Value::Array(vec![Value::String("viewer".into())]));}
            Ok(claims)
        }
    }
    let mut claims=identity.verify().unwrap();
    claims.insert("tenant_id".into(),Value::String("health-scheduler".into()));
    let live=Arc::new(Live{claims,revoked:AtomicBool::new(false)});
    let options=||Options{workspaces:vec!["health-scheduler-workspace".into()],interval:Duration::from_millis(20),check_limit:10,page_size:1,page_budget:1};
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO tenants(id,realm_name) VALUES ('health-scheduler','health-scheduler');
        INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('health-scheduler-workspace','Scheduler','/health-scheduler','health-scheduler');
        INSERT INTO health_checks(id,tenant_id,name,check_type,check_config) VALUES ('health-scheduler-check','health-scheduler','Queue','task_queue','{"max_pending":0}');
        INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('health-scheduler-pending','health-scheduler','Pending','Pending','pending');
        INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action)
        SELECT 'health-scheduler-'||n,'health-scheduler','Rule','threshold','{"health_check_id":"health-scheduler-check","condition":"status == ''degraded''"}'::jsonb,'{"codebase_id":"health-scheduler-workspace","prompt":"Investigate"}'::jsonb FROM generate_series(1,3) n;"#).unwrap();
    let discard=|_:&Event|Ok::<(),()>(());
    live.revoked.store(true,Ordering::SeqCst);
    assert!(matches!(runtime.start_health_rule_worker(live.clone(),options(),discard),Err(Error::Forbidden)));
    live.revoked.store(false,Ordering::SeqCst);
    runtime.start_health_rule_worker(live.clone(),options(),|_:&Event|Err::<(),()>(())).unwrap();
    assert!(matches!(runtime.start_health_rule_worker(live.clone(),options(),discard),Err(Error::Conflict)));
    assert!(matches!(runtime.start_health_worker(live.as_ref(),Duration::from_millis(20),10,discard),Err(Error::Conflict)));
    let deadline=std::time::Instant::now()+Duration::from_secs(10);
    loop{
        let status=runtime.loops.health_rule_status("health-scheduler").unwrap().unwrap();
        assert!(status.halted.is_none(),"unexpected halt: {:?}",status.halted);
        if status.dispatched==3{break;}
        assert!(std::time::Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let status=runtime.loops.stop_health_rules("health-scheduler").unwrap().unwrap();
    assert_eq!(status.checks,1);
    assert_eq!(status.dispatched,3);
    assert!(status.ticks>=3);
    assert!(status.pending.is_empty());
    assert_eq!(status.publication_failed,4);
    // Revocation after the health commit, before rule evaluation, retains work.
    probe.batch("UPDATE health_checks SET next_check_at=NULL WHERE tenant_id='health-scheduler'; UPDATE agent_rules SET last_triggered_at=NULL WHERE tenant_id='health-scheduler';").unwrap();
    let revoke=live.clone();
    runtime.start_health_rule_worker(live.clone(),options(),move|_:&Event|{
        revoke.revoked.store(true,Ordering::SeqCst);Ok::<(),()>(())
    }).unwrap();
    let deadline=std::time::Instant::now()+Duration::from_secs(10);
    loop{
        if runtime.loops.health_rule_status("health-scheduler").unwrap().unwrap().halted.is_some(){break;}
        assert!(std::time::Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let status=runtime.loops.stop_health_rules("health-scheduler").unwrap().unwrap();
    assert_eq!(status.halted,Some(Error::Forbidden));
    assert_eq!(status.dispatched,0);
    assert_eq!(status.pending.len(),1);
    live.revoked.store(false,Ordering::SeqCst);
    // An uncertain rule commit halts and retains its stable attempt IDs.
    probe.batch("UPDATE health_checks SET next_check_at=NULL WHERE tenant_id='health-scheduler'; CREATE FUNCTION reject_scheduler_rule() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='health-scheduler-1' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_scheduler_rule AFTER UPDATE ON agent_rules DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_scheduler_rule();").unwrap();
    runtime.start_health_rule_worker(live.clone(),options(),discard).unwrap();
    let deadline=std::time::Instant::now()+Duration::from_secs(10);
    loop{
        if runtime.loops.health_rule_status("health-scheduler").unwrap().unwrap().halted.is_some(){break;}
        assert!(std::time::Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let status=runtime.loops.stop_health_rules("health-scheduler").unwrap().unwrap();
    assert_eq!(status.halted,Some(Error::OutcomeUnknown));
    assert_eq!(status.uncertain.as_ref().unwrap().rule_id,"health-scheduler-1");
    assert_eq!(status.pending.len(),1);
    probe.batch("DROP TRIGGER reject_scheduler_rule ON agent_rules; DROP FUNCTION reject_scheduler_rule();").unwrap();
    // Even an hour-long wait is interruptible by runtime shutdown.
    runtime.start_health_rule_worker(live,Options{interval:Duration::from_secs(3600),..options()},discard).unwrap();
    let deadline=std::time::Instant::now()+Duration::from_secs(10);
    while runtime.loops.health_rule_status("health-scheduler").unwrap().unwrap().ticks==0{
        assert!(std::time::Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let start=std::time::Instant::now();
    runtime.loops.shutdown().unwrap();
    assert!(start.elapsed()<Duration::from_secs(2));
    assert!(runtime.loops.health_rule_status("health-scheduler").unwrap().is_none());
    probe.batch("DELETE FROM autonomous_decisions WHERE tenant_id='health-scheduler'; DELETE FROM agent_rules WHERE tenant_id='health-scheduler'; DELETE FROM health_checks WHERE tenant_id='health-scheduler'; DELETE FROM tasks WHERE tenant_id='health-scheduler'; DELETE FROM workspaces WHERE tenant_id='health-scheduler'; DELETE FROM tenants WHERE id='health-scheduler';").unwrap();
}

fn exercise_rule_reads(db:&Database,address:std::net::SocketAddr){
    use codetether_api::{http::client::LocalClient,json::{self,Value}};
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let path="/v1/proactive/rules";
    assert_eq!(LocalClient::new(address,Duration::from_secs(5)).unwrap().get_json(path).unwrap().status,401);
    assert_eq!(client.post_json(path,b"{}").unwrap().status,422);
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO agent_rules(id,tenant_id,name,trigger_type,enabled,created_at) VALUES
        ('read-a-foreign','t2','foreign','cron',false,'2099-01-01'),
        ('read-b-own','t1','first','cron',false,'2099-01-01'),
        ('read-c-own','t1','second','cron',false,'2099-01-01');
        INSERT INTO agent_rule_runs(id,rule_id,tenant_id,status,started_at,trigger_payload) VALUES
        ('read-a-mismatched','read-b-own','t2','task_created','2099-01-01','{"secret":true}'),
        ('read-b-run','read-b-own','t1','task_created','2099-01-01','{"trigger":"cron"}'),
        ('read-c-run','read-b-own','t1','task_created','2099-01-01','{"trigger":"cron"}'),
        ('read-d-run','read-b-own','t1','failed','2099-01-01','{}'),
        ('read-foreign-parent','read-a-foreign','t1','task_created','2099-01-01','{}');"#).unwrap();
    let ids=|url:&str|{
        let response=client.get_json(url).unwrap();
        assert_eq!(response.status,200,"{url}");
        let Value::Array(rows)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else{panic!("array");};
        rows.into_iter().map(|row|{
            let Value::Object(row)=row else{panic!("row");};
            let Value::String(id)=&row["id"] else{panic!("id");};
            id.clone()
        }).collect::<Vec<_>>()
    };
    let filtered=format!("{path}?trigger_type=cron&enabled=false&limit=2");
    assert_eq!(ids(&filtered),vec!["read-b-own","read-c-own"]);
    assert_eq!(ids(&format!("{filtered}&offset=1")),vec!["read-c-own"]);
    let response=client.get_json(&format!("{path}/read-b-own")).unwrap();
    assert_eq!(response.status,200);
    let Value::Object(rule)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else{panic!("rule");};
    assert_eq!(rule["tenant_id"],Value::String("t1".into()));
    assert_eq!(rule["enabled"],Value::Bool(false));
    for suffix in ["/read-a-foreign","/read-a-foreign/runs","/missing","/missing/runs"]{
        assert_eq!(client.get_json(&format!("{path}{suffix}")).unwrap().status,404);
    }
    let runs=format!("{path}/read-b-own/runs?status=task_created");
    assert_eq!(ids(&runs),vec!["read-b-run","read-c-run"]);
    assert_eq!(ids(&format!("{runs}&limit=1&offset=1")),vec!["read-c-run"]);
    for query in ["limit=0","limit=201","offset=-1","enabled=yes","limit=1&limit=2","tenant_id=t2","trigger_type=%00","status=failed"]{
        assert_eq!(client.get_json(&format!("{path}?{query}")).unwrap().status,422);
    }
    assert_eq!(client.get_json(&format!("{path}/read-b-own?limit=1")).unwrap().status,422);
    assert_eq!(client.get_json(&format!("{runs}&enabled=false")).unwrap().status,422);
    assert_eq!(client.get_json(&format!("{path}/read-b-own/runs?status=unknown")).unwrap().status,422);
    probe.batch("UPDATE agent_rules SET action=jsonb_build_object('payload',repeat('x',600000)) WHERE id IN ('read-b-own','read-c-own'); UPDATE agent_rule_runs SET trigger_payload=jsonb_build_object('payload',repeat('x',600000)) WHERE id IN ('read-b-run','read-c-run');").unwrap();
    assert_eq!(client.get_json(&filtered).unwrap().status,413);
    assert_eq!(client.get_json(&format!("{path}?trigger_type=cron&enabled=false&limit=1")).unwrap().status,200);
    assert_eq!(client.get_json(&runs).unwrap().status,413);
    assert_eq!(client.get_json(&format!("{runs}&limit=1")).unwrap().status,200);
}

fn exercise_rule_mutations(db:&Database,address:std::net::SocketAddr){
    use codetether_api::{http::client::{LocalClient,read_response},json::{self,Value}};
    use std::io::{Write,BufReader};
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let send=|method:&str,path:&str,body:&str|{
        let mut stream=std::net::TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(stream,"{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer synthetic-test-credential\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        read_response(&mut BufReader::new(stream)).unwrap()
    };
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_count,last_triggered_at,next_run_at) VALUES
        ('edit-rule','t1','Before','cron',7,'2026-01-01','2026-01-02'),
        ('edit-foreign','t2','Foreign','event',0,NULL,NULL),
        ('edit-threshold','t1','Threshold','threshold',0,NULL,NULL);
        INSERT INTO health_checks(id,tenant_id,name,check_type) VALUES ('edit-check','t1','Own','task_queue'),('edit-check-foreign','t2','Foreign','task_queue');
        INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('edit-task','t1','Keep','Keep','pending');
        INSERT INTO agent_rule_runs(id,rule_id,tenant_id,task_id,status) VALUES ('edit-run','edit-rule','t1','edit-task','task_created');
        INSERT INTO autonomous_decisions(id,tenant_id,source,decision_type,task_id) VALUES ('edit-decision','t1','rule_engine','trigger_rule','edit-task');"#).unwrap();
    let path="/v1/proactive/rules/edit-rule";
    for body in [r#"{}"#,r#"{"enabled":"false"}"#,r#"{"cooldown_seconds":-1}"#,r#"{"trigger_count":0}"#,r#"{"tenant_id":"t2"}"#,r#"{"name":""}"#,r#"{"trigger_type":"event"}"#,r#"{"action":null}"#]{
        assert_eq!(send("PUT",path,body).status,422,"{body}");
    }
    assert_eq!(send("PUT",path,r#"{"action":{"prompt":"No workspace"}}"#).status,422);
    assert_eq!(send("PUT",path,r#"{"action":{"codebase_id":"w2","prompt":"Foreign"}}"#).status,403);
    assert_eq!(send("PUT","/v1/proactive/rules/edit-foreign",r#"{"name":"Bad"}"#).status,404);
    assert_eq!(send("DELETE","/v1/proactive/rules/edit-foreign","").status,404);
    assert_eq!(send("PUT","/v1/proactive/rules/edit-threshold",r#"{"trigger_config":{"health_check_id":"edit-check-foreign"}}"#).status,403);
    assert_eq!(send("PUT","/v1/proactive/rules/edit-threshold",r#"{"trigger_config":{"health_check_id":"edit-check","condition":"status != 'healthy'"}}"#).status,200);
    let updated=send("PUT",path,r#"{"name":"After","description":"Edited","enabled":false,"cooldown_seconds":60,"trigger_config":{"cron_expression":"*/10 * * * *"},"action":{"codebase_id":"w1","prompt":"Authorized"}}"#);
    assert_eq!(updated.status,200);
    let Value::Object(updated)=json::parse(std::str::from_utf8(&updated.body).unwrap()).unwrap() else{panic!("rule");};
    assert_eq!(updated["enabled"],Value::Bool(false));
    assert_eq!(updated["trigger_count"],7_i64.into());
    assert_eq!(probe.query("SELECT (last_triggered_at='2026-01-01'::timestamptz)::text,(next_run_at='2026-01-03T00:10:00Z'::timestamptz)::text FROM agent_rules WHERE id='edit-rule'",&[]).unwrap().rows,vec![vec![Some("true".into()),Some("true".into())]]);
    for body in [
        r#"{"trigger_config":{}}"#,
        r#"{"trigger_config":{"cron_expression":"not cron"}}"#,
        r#"{"trigger_config":{"cron_expression":"0 0 30 feb *"}}"#,
        r#"{"trigger_config":{"cron_expression":"* * * * *","timezone":"Missing/Zone"}}"#,
        r#"{"trigger_config":{"cron_expression":"* * * * *","timezone":"../etc/passwd"}}"#,
        r#"{"trigger_config":{"cron_expression":"* * * * *","timezone":null}}"#,
        r#"{"trigger_config":{"cron_expression":"* * * * *","typo":true}}"#,
    ] {
        assert_eq!(send("PUT",path,body).status,422,"{body}");
    }
    assert_eq!(probe.query("SELECT (next_run_at='2026-01-03T00:10:00Z'::timestamptz)::text,trigger_config->>'cron_expression' FROM agent_rules WHERE id='edit-rule'",&[]).unwrap().rows,vec![vec![Some("true".into()),Some("*/10 * * * *".into())]]);
    assert_eq!(send("PUT",path,r#"{"trigger_config":{"cron_expression":"0 0 * * *","timezone":"Asia/Kathmandu"}}"#).status,200);
    assert_eq!(probe.query("SELECT (next_run_at='2026-01-03T18:15:00Z'::timestamptz)::text FROM agent_rules WHERE id='edit-rule'",&[]).unwrap().rows,vec![vec![Some("true".into())]]);
    probe.batch("UPDATE agent_rules SET next_run_at='2026-01-01' WHERE id='edit-rule';").unwrap();
    assert_eq!(send("PUT",path,r#"{"enabled":true}"#).status,200);
    assert_eq!(probe.query("SELECT enabled::text,(next_run_at='2026-01-03T18:15:00Z'::timestamptz)::text FROM agent_rules WHERE id='edit-rule'",&[]).unwrap().rows,vec![vec![Some("true".into()),Some("true".into())]]);
    assert_eq!(send("PUT",path,r#"{"description":"Metadata only"}"#).status,200);
    assert_eq!(probe.query("SELECT (next_run_at='2026-01-03T18:15:00Z'::timestamptz)::text FROM agent_rules WHERE id='edit-rule'",&[]).unwrap().rows,vec![vec![Some("true".into())]]);
    probe.batch("CREATE FUNCTION reject_rule_edit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF OLD.id='edit-rule' THEN RAISE EXCEPTION 'test'; END IF; RETURN OLD; END $$; CREATE CONSTRAINT TRIGGER reject_rule_edit AFTER UPDATE OR DELETE ON agent_rules DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_rule_edit();").unwrap();
    let failed=send("PUT",path,r#"{"name":"Lost","trigger_config":{"cron_expression":"* * * * *"}}"#);
    assert_eq!(failed.status,503);
    let Value::Object(failed)=json::parse(std::str::from_utf8(&failed.body).unwrap()).unwrap() else{panic!("error");};
    assert_eq!(failed["rule_id"],Value::String("edit-rule".into()));
    assert_eq!(send("DELETE",path,"").status,503);
    assert_eq!(probe.query("SELECT name FROM agent_rules WHERE id='edit-rule'",&[]).unwrap().rows,vec![vec![Some("After".into())]]);
    assert_eq!(probe.query("SELECT (next_run_at='2026-01-03T18:15:00Z'::timestamptz)::text,trigger_config->>'timezone' FROM agent_rules WHERE id='edit-rule'",&[]).unwrap().rows,vec![vec![Some("true".into()),Some("Asia/Kathmandu".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM agent_rule_runs WHERE id='edit-run'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    probe.batch("DROP TRIGGER reject_rule_edit ON agent_rules; DROP FUNCTION reject_rule_edit();").unwrap();
    assert_eq!(send("DELETE",path,"").status,204);
    assert_eq!(send("DELETE",path,"").status,404);
    assert_eq!(client.get_json(path).unwrap().status,404);
    assert_eq!(probe.query("SELECT count(*)::text FROM agent_rule_runs WHERE id='edit-run'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT status FROM tasks WHERE id='edit-task'",&[]).unwrap().rows,vec![vec![Some("pending".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM autonomous_decisions WHERE id='edit-decision'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    exercise_rule_creation(db,address);
}

fn exercise_cron_rules(db:&Database,workspace:&codetether_api::conversations::access::WorkspaceBinding,now:&codetether_api::timestamp::Timestamp) {
    use codetether_api::{execution::AgentTask,postgres::{usage::Config,rule_dispatch::{dispatch,Request,Trigger},rule_scan::{evaluate,Evaluation},execution_claim::Error},routing};
    let config=Config{password: db.password(), endpoint: db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action,cooldown_seconds) VALUES
        ('cron-test-main','t1','Cron','cron','{"cron_expression":"* * * * *"}','{"codebase_id":"create-workspace","prompt":"Cron work"}',0);
        CREATE FUNCTION reject_cron_audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.source='rule_engine' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$;
        CREATE CONSTRAINT TRIGGER reject_cron_audit AFTER INSERT ON autonomous_decisions DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_cron_audit();"#).unwrap();
    let calls=std::sync::atomic::AtomicUsize::new(0);
    let publish=|task:&AgentTask| {
        let mut conn=db.connect();
        assert_eq!(conn.query("SELECT (r.next_run_at>$1::timestamptz)::text FROM agent_rules r JOIN agent_rule_runs run ON run.rule_id=r.id WHERE run.task_id=$2",&[Some(&now.isoformat()),Some(task.id())]).unwrap().rows,vec![vec![Some("true".into())]]);
        calls.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
        Ok::<(),()>(())
    };
    let run=|task:&str| dispatch(&config,&routing::Config::default(),Request{workspace,rule_id:"cron-test-main",run_id:&format!("{task}-run"),task_id:task,now,trigger:Trigger::Cron},&publish);
    assert!(matches!(run("cron-test-rollback"),Err(Error::OutcomeUnknown)));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),0);
    assert_eq!(probe.query("SELECT (next_run_at IS NULL)::text,trigger_count::text FROM agent_rules WHERE id='cron-test-main'",&[]).unwrap().rows,vec![vec![Some("true".into()),Some("0".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE id='cron-test-rollback'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_cron_audit ON autonomous_decisions; DROP FUNCTION reject_cron_audit();").unwrap();
    let count=std::thread::scope(|scope| {
        let a=scope.spawn(||run("cron-test-race-a").unwrap().is_some());
        let b=scope.spawn(||run("cron-test-race-b").unwrap().is_some());
        usize::from(a.join().unwrap())+usize::from(b.join().unwrap())
    });
    assert_eq!(count,1);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),1);
    assert!(run("cron-test-not-due").unwrap().is_none());
    assert_eq!(probe.query("SELECT (next_run_at=$1::timestamptz+interval '1 minute')::text,trigger_count::text FROM agent_rules WHERE id='cron-test-main'",&[Some(&now.isoformat())]).unwrap().rows,vec![vec![Some("true".into()),Some("1".into())]]);
    probe.query("UPDATE agent_rules SET next_run_at=$1::timestamptz,cooldown_seconds=300 WHERE id='cron-test-main'",&[Some(&now.isoformat())]).unwrap();
    assert!(run("cron-test-cooldown").unwrap().is_none());
    assert_eq!(probe.query("SELECT status FROM agent_rule_runs WHERE id='cron-test-cooldown-run'",&[]).unwrap().rows,vec![vec![Some("cooldown_skipped".into())]]);
    assert_eq!(probe.query("SELECT (next_run_at>$1::timestamptz)::text FROM agent_rules WHERE id='cron-test-main'",&[Some(&now.isoformat())]).unwrap().rows,vec![vec![Some("true".into())]]);
    probe.batch(r#"INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action,cooldown_seconds,next_run_at) VALUES
        ('cron-test-a-invalid','t1','Invalid','cron','{"cron_expression":"bad"}','{"codebase_id":"create-workspace","prompt":"Invalid"}',0,NULL),
        ('cron-test-b-valid','t1','Valid','cron','{"cron_expression":"0 0 * * *","timezone":"Asia/Kathmandu"}','{"codebase_id":"create-workspace","prompt":"Valid"}',0,NULL),
        ('cron-test-c-foreign','t2','Foreign','cron','{"cron_expression":"* * * * *"}','{"codebase_id":"create-workspace","prompt":"Foreign"}',0,NULL);"#).unwrap();
    let report=evaluate(&config,&routing::Config::default(),Evaluation{workspace,trigger:Trigger::Cron,after:None,limit:100,now},&publish).unwrap();
    assert_eq!(report.dispatched,1);
    assert_eq!(report.failed_rules,vec!["cron-test-a-invalid"]);
    assert!(report.uncertain.is_none());
    assert_eq!(probe.query("SELECT (next_run_at='2026-01-03T18:15:00Z'::timestamptz)::text FROM agent_rules WHERE id='cron-test-b-valid'",&[]).unwrap().rows,vec![vec![Some("true".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM agent_rule_runs WHERE rule_id IN ('cron-test-a-invalid','cron-test-c-foreign')",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),2);
    probe.batch("DELETE FROM autonomous_decisions WHERE task_id IN (SELECT id FROM tasks WHERE metadata->>'rule_id' LIKE 'cron-test-%'); DELETE FROM agent_rules WHERE id LIKE 'cron-test-%'; DELETE FROM tasks WHERE metadata->>'rule_id' LIKE 'cron-test-%';").unwrap();
}

fn exercise_cron_worker<A>(db:&Database,runtime:&mut codetether_api::postgres::conversation_runtime::Runtime<A>,identity:&impl codetether_api::policy::access::IdentityVerifier) {
    use codetether_api::{json::{Object,Value},policy::access::IdentityVerifier,postgres::{cron_worker::{Options,Status},execution_claim::Error},protocol::rpc::tasks::AccessError};
    use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
    struct Live { claims:Object, revoked:AtomicBool }
    impl IdentityVerifier for Live {
        fn verify(&self)->Result<Object,AccessError>{
            let mut claims=self.claims.clone();
            if self.revoked.load(Ordering::SeqCst) { claims.insert("roles".into(),Value::Array(vec![Value::String("viewer".into())])); }
            Ok(claims)
        }
    }
    let mut claims=identity.verify().unwrap();
    claims.insert("tenant_id".into(),Value::String("cron-worker".into()));
    let live=Arc::new(Live{claims,revoked:AtomicBool::new(false)});
    let workspace="cron-worker-space";
    let options=||Options{interval:Duration::from_millis(20),page_size:1};
    let wait=|runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,check:&dyn Fn(&Status)->bool| {
        let deadline=std::time::Instant::now()+Duration::from_secs(10);
        loop {
            let status=runtime.loops.cron_status(workspace).unwrap().unwrap();
            if check(&status) { return status; }
            assert!(std::time::Instant::now()<deadline,"cron status: {status:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO tenants(id,realm_name) VALUES ('cron-worker','cron-worker');
        INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('cron-worker-space','Cron','/cron-worker','cron-worker');
        INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action,cooldown_seconds)
        SELECT 'cron-worker-'||n,'cron-worker','Rule','cron','{"cron_expression":"0 0 1 1 *"}'::jsonb,'{"codebase_id":"cron-worker-space","prompt":"Run"}'::jsonb,0 FROM generate_series(1,3) n;"#).unwrap();
    assert!(matches!(runtime.start_cron_worker(live.clone(),workspace,Options{page_size:0,..options()}),Err(Error::Invalid)));
    live.revoked.store(true,Ordering::SeqCst);
    assert!(matches!(runtime.start_cron_worker(live.clone(),workspace,options()),Err(Error::Forbidden)));
    live.revoked.store(false,Ordering::SeqCst);
    assert!(matches!(runtime.start_cron_worker(live.clone(),"w2",options()),Err(Error::Forbidden)));
    runtime.start_cron_worker(live.clone(),workspace,options()).unwrap();
    assert!(matches!(runtime.start_cron_worker(live.clone(),workspace,options()),Err(Error::Conflict)));
    let status=wait(runtime,&|s|s.dispatched==3 || s.halted.is_some());
    assert!(status.halted.is_none(),"{status:?}");
    let health=runtime.loops.proactive_health("cron-worker",&[workspace.into()]);
    let Value::Object(rule_health)=&health["rule_engine"]else{panic!()};
    assert_eq!(rule_health["running"],Value::Bool(true));
    let foreign_health=runtime.loops.proactive_health("t2",&[]);
    let Value::Object(rule_health)=&foreign_health["rule_engine"]else{panic!()};
    assert_eq!(rule_health["running"],Value::Bool(false));
    let status=runtime.loops.stop_cron(workspace).unwrap().unwrap();
    assert_eq!(status.dispatched,3);
    assert!(status.ticks>=3);
    assert_eq!(status.publication_failed,3);
    assert!(status.cursor.is_none());
    assert_eq!(probe.query("SELECT count(*)::text FROM agent_rule_runs WHERE tenant_id='cron-worker'",&[]).unwrap().rows,vec![vec![Some("3".into())]]);
    // Live authorization is rechecked even when no rules are due.
    runtime.start_cron_worker(live.clone(),workspace,options()).unwrap();
    wait(runtime,&|s|s.ticks>=1);
    live.revoked.store(true,Ordering::SeqCst);
    let status=wait(runtime,&|s|s.halted.is_some());
    assert_eq!(status.halted,Some(Error::Forbidden));
    assert_eq!(status.dispatched,0);
    runtime.loops.stop_cron(workspace).unwrap();
    live.revoked.store(false,Ordering::SeqCst);
    // A failed deferred commit retains the exact rule/task/run IDs and stops.
    probe.batch("UPDATE agent_rules SET next_run_at=NULL WHERE tenant_id='cron-worker'; CREATE FUNCTION reject_cron_worker() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='cron-worker-1' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_cron_worker AFTER UPDATE ON agent_rules DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_cron_worker();").unwrap();
    runtime.start_cron_worker(live.clone(),workspace,options()).unwrap();
    let status=wait(runtime,&|s|s.halted.is_some());
    assert_eq!(status.halted,Some(Error::OutcomeUnknown));
    assert_eq!(status.dispatched,0);
    let attempt=status.uncertain.unwrap();
    assert_eq!(attempt.rule_id,"cron-worker-1");
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE id=$1",&[Some(&attempt.task_id)]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM agent_rule_runs WHERE id=$1",&[Some(&attempt.run_id)]).unwrap().rows,vec![vec![Some("0".into())]]);
    runtime.loops.stop_cron(workspace).unwrap();
    probe.batch("DROP TRIGGER reject_cron_worker ON agent_rules; DROP FUNCTION reject_cron_worker(); UPDATE agent_rules SET next_run_at=NOW()+interval '1 year' WHERE tenant_id='cron-worker';").unwrap();
    runtime.start_cron_worker(live,workspace,Options{interval:Duration::from_secs(3600),..options()}).unwrap();
    wait(runtime,&|s|s.ticks>=1);
    let start=std::time::Instant::now();
    runtime.loops.shutdown().unwrap();
    assert!(start.elapsed()<Duration::from_secs(2));
    assert!(runtime.loops.cron_status(workspace).unwrap().is_none());
    probe.batch("DELETE FROM autonomous_decisions WHERE tenant_id='cron-worker'; DELETE FROM agent_rules WHERE tenant_id='cron-worker'; DELETE FROM tasks WHERE tenant_id='cron-worker'; DELETE FROM workspaces WHERE tenant_id='cron-worker'; DELETE FROM tenants WHERE id='cron-worker';").unwrap();
}

fn exercise_rule_creation(db:&Database,address:std::net::SocketAddr) {
    use codetether_api::{http::client::LocalClient,json::{self,Value}};
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let path="/v1/proactive/rules";
    let base=r#"{"name":"Created event","trigger_type":"event","trigger_config":{"event_type":"created.test"},"action":{"codebase_id":"w1","prompt":"Respond"}}"#;
    assert_eq!(LocalClient::new(address,Duration::from_secs(5)).unwrap().post_json(path,base.as_bytes()).unwrap().status,401);
    for body in [
        base.replace(r#""trigger_type":"event""#,r#""trigger_type":"unknown""#),
        base.replace(r#""event_type":"created.test""#,r#""event_type":"""#),
        base.replace(r#""event_type":"created.test""#,r#""event_type":"created.test","filter":"invalid""#),
        base.replace(r#""event_type":"created.test""#,r#""event_type":"created.test","typo":true"#),
        base.replace(r#""name":"Created event""#,r#""name":"Created event","tenant_id":"t2""#),
        base.replace(r#""name":"Created event""#,r#""name":"Created event","user_id":"forged""#),
        base.replace(r#""name":"Created event""#,r#""name":"Created event","id":"supplied""#),
        base.replace(r#""name":"Created event""#,r#""name":"Created event","enabled":null"#),
        r#"{"name":"Missing fields","trigger_type":"event"}"#.into(),
    ] {
        assert_eq!(client.post_json(path,body.as_bytes()).unwrap().status,422,"{body}");
    }
    assert_eq!(client.post_json(path,base.replace(r#""w1""#,r#""w2""#).as_bytes()).unwrap().status,403);
    assert_eq!(client.post_json(&format!("{path}?tenant_id=t2"),base.as_bytes()).unwrap().status,422);
    let response=client.post_json(path,base.as_bytes()).unwrap();
    assert_eq!(response.status,201);
    let Value::Object(event)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else {panic!("event");};
    assert_eq!(event["tenant_id"],Value::String("t1".into()));
    assert!(matches!(&event["user_id"],Value::String(id) if !id.is_empty()));
    assert_eq!(event["enabled"],Value::Bool(true));
    assert_eq!(event["cooldown_seconds"],300_i64.into());
    assert_eq!(event["trigger_count"],0_i64.into());
    assert_eq!(event["next_run_at"],Value::Null);
    let Value::String(id)=&event["id"] else {panic!("id");};
    assert_eq!(client.get_json(&format!("{path}/{id}")).unwrap().status,200);
    let cron=r#"{"name":"Created cron","trigger_type":"cron","trigger_config":{"cron_expression":"0 0 * * *","timezone":"Asia/Kathmandu"},"action":{"codebase_id":"w1","prompt":"Daily"},"enabled":false,"cooldown_seconds":0}"#;
    assert_eq!(client.post_json(path,cron.replace("0 0 * * *","invalid").as_bytes()).unwrap().status,422);
    assert_eq!(client.post_json(path,cron.replace("Asia/Kathmandu","Missing/Zone").as_bytes()).unwrap().status,422);
    let response=client.post_json(path,cron.as_bytes()).unwrap();
    assert_eq!(response.status,201);
    let Value::Object(cron)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else {panic!("cron");};
    let Value::String(cron_id)=&cron["id"] else {panic!("id");};
    let mut probe=db.connect();
    assert_eq!(probe.query("SELECT (next_run_at='2026-01-03T18:15:00Z'::timestamptz)::text,enabled::text,cooldown_seconds::text FROM agent_rules WHERE id=$1",&[Some(cron_id)]).unwrap().rows,vec![vec![Some("true".into()),Some("false".into()),Some("0".into())]]);
    let threshold=r#"{"name":"Created threshold","trigger_type":"threshold","trigger_config":{"health_check_id":"edit-check","condition":"status != 'healthy'","consecutive":2},"action":{"codebase_id":"w1","prompt":"Inspect"}}"#;
    assert_eq!(client.post_json(path,threshold.as_bytes()).unwrap().status,201);
    assert_eq!(client.post_json(path,threshold.replace("edit-check","edit-check-foreign").as_bytes()).unwrap().status,403);
    assert_eq!(client.post_json(path,threshold.replace("status != 'healthy'","execute arbitrary expression").as_bytes()).unwrap().status,422);
    assert_eq!(client.post_json(path,threshold.replace(r#""consecutive":2"#,r#""consecutive":0"#).as_bytes()).unwrap().status,422);
    probe.batch("CREATE FUNCTION reject_rule_creation() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.name='Rollback creation' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_rule_creation AFTER INSERT ON agent_rules DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_rule_creation();").unwrap();
    let failed=client.post_json(path,base.replace("Created event","Rollback creation").as_bytes()).unwrap();
    assert_eq!(failed.status,503);
    let Value::Object(failed)=json::parse(std::str::from_utf8(&failed.body).unwrap()).unwrap() else {panic!("error");};
    let Value::String(failed_id)=&failed["rule_id"] else {panic!("id");};
    assert_eq!(probe.query("SELECT count(*)::text FROM agent_rules WHERE id=$1",&[Some(failed_id)]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_rule_creation ON agent_rules; DROP FUNCTION reject_rule_creation(); DELETE FROM agent_rules WHERE name IN ('Created event','Created cron','Created threshold') AND tenant_id='t1';").unwrap();
}

fn exercise_health_metrics(db:&Database) {
    use codetether_api::{json::Value,postgres::{usage::Config,health_queue::{sweep,Event,Report},execution_claim::Error},timestamp::Timestamp};
    let config=Config{password: db.password(), endpoint: db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    let now=Timestamp::from_value(&Value::String("2026-01-03T00:00:00Z".into())).unwrap();
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO tenants(id,realm_name) VALUES ('health-metric','health-metric'),('health-no-samples','health-no-samples');
        INSERT INTO tasks(id,tenant_id,title,prompt,status,started_at) VALUES
        ('hm-pending','health-metric','Pending','test','pending',NULL),
        ('hm-stuck','health-metric','Stuck','test','running','2026-01-02T23:54:59Z'),
        ('hm-boundary','health-metric','Running','test','running','2026-01-02T23:55:00Z'),
        ('hm-done','health-metric','Done','test','completed',NULL),
        ('hm-error','health-metric','Error','test','failed',NULL),
        ('hm-cancelled','health-metric','Cancelled','test','cancelled',NULL),
        ('hm-foreign','t2','Foreign error','test','failed',NULL);
        INSERT INTO health_checks(id,tenant_id,name,check_type,check_config,consecutive_failures) VALUES
        ('hm-a','health-metric','Pending','metric','{"metric_name":"pending_tasks","threshold_max":1}',2),
        ('hm-b','health-metric','Stuck','metric','{"metric_name":"stuck_tasks","threshold_max":0}',2),
        ('hm-c','health-metric','Rate','metric','{"metric_name":"error_rate","threshold_max":0.5}',2),
        ('hm-d','health-metric','Rate min','metric','{"metric_name":"error_rate","threshold_min":0.6}',2),
        ('hm-e','health-metric','Unknown','metric','{"metric_name":"made_up"}',2),
        ('hm-f','health-metric','Bad bound','metric','{"metric_name":"pending_tasks","threshold_max":"0"}',2),
        ('hm-g','health-metric','Inverted','metric','{"metric_name":"pending_tasks","threshold_min":2,"threshold_max":1}',2),
        ('hm-no-samples','health-no-samples','No samples','metric','{"metric_name":"error_rate","threshold_max":1}',2),
        ('hm-foreign-check','t2','Foreign','metric','{"metric_name":"pending_tasks"}',2);"#).unwrap();
    let events=std::cell::Cell::new(0);
    let publish=|event:&Event| {
        let Value::Object(data)=&event.data else {panic!("event");};
        let Value::String(id)=&data["health_check_id"] else {panic!("id");};
        let mut conn=db.connect();
        assert_eq!(conn.query("SELECT (last_checked_at IS NOT NULL)::text FROM health_checks WHERE id=$1",&[Some(id)]).unwrap().rows,vec![vec![Some("true".into())]]);
        events.set(events.get()+1);
        Ok::<(),()>(())
    };
    probe.batch("CREATE FUNCTION reject_metric() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='hm-a' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_metric AFTER UPDATE ON health_checks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_metric();").unwrap();
    assert_eq!(sweep(&config,"health-metric",&now,100,publish),Err(Error::OutcomeUnknown));
    assert_eq!(events.get(),0);
    assert_eq!(probe.query("SELECT count(*)::text FROM health_checks WHERE tenant_id='health-metric' AND last_checked_at IS NOT NULL",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_metric ON health_checks; DROP FUNCTION reject_metric();").unwrap();
    assert_eq!(sweep(&config,"health-metric",&now,100,publish).unwrap(),Report{healthy:2,degraded:2,failed:3,publication_failed:0});
    assert_eq!(events.get(),7);
    assert_eq!(probe.query("SELECT id,last_status,last_result->>'value',consecutive_failures::text FROM health_checks WHERE id IN ('hm-a','hm-b','hm-c','hm-d') ORDER BY id",&[]).unwrap().rows,vec![
        vec![Some("hm-a".into()),Some("healthy".into()),Some("1".into()),Some("0".into())],
        vec![Some("hm-b".into()),Some("degraded".into()),Some("1".into()),Some("3".into())],
        vec![Some("hm-c".into()),Some("healthy".into()),Some("0.5".into()),Some("0".into())],
        vec![Some("hm-d".into()),Some("degraded".into()),Some("0.5".into()),Some("3".into())],
    ]);
    assert_eq!(sweep(&config,"health-metric",&now,100,publish).unwrap(),Report::default());
    assert_eq!(sweep(&config,"health-no-samples",&now,100,publish).unwrap().failed,1);
    assert_eq!(probe.query("SELECT last_result->>'error' FROM health_checks WHERE id='hm-no-samples'",&[]).unwrap().rows,vec![vec![Some("No terminal task samples".into())]]);
    assert_eq!(probe.query("SELECT (last_checked_at IS NULL)::text FROM health_checks WHERE id='hm-foreign-check'",&[]).unwrap().rows,vec![vec![Some("true".into())]]);
    probe.batch("DELETE FROM health_checks WHERE id LIKE 'hm-%'; DELETE FROM tasks WHERE id LIKE 'hm-%'; DELETE FROM tenants WHERE id IN ('health-metric','health-no-samples');").unwrap();
}

fn exercise_profile_reads(db:&Database,address:std::net::SocketAddr) {
    use codetether_api::{http::client::LocalClient,json::{self,Value}};
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let path="/v1/agent/worker-profiles";
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO worker_profiles(id,slug,name,tenant_id,is_builtin,default_capabilities,allowed_tools) VALUES
        ('catalog-own','catalog-own-slug','Catalog own','t1',false,'["read","edit"]','["read"]'),
        ('catalog-global','catalog-global-slug','000 Catalog builtin',NULL,true,'["read"]','[]'),
        ('catalog-foreign','catalog-foreign-slug','000 Foreign builtin','t2',true,'[]','[]'),
        ('catalog-orphan','catalog-orphan-slug','Orphan',NULL,false,'[]','[]');"#).unwrap();
    assert_eq!(LocalClient::new(address,Duration::from_secs(5)).unwrap().get_json(path).unwrap().status,401);
    assert_eq!(client.post_json(path,b"{}").unwrap().status,422);
    for query in ["tenant_id=t2","user_id=other","limit=0","limit=201","offset=-1","offset=2147483648","builtin_only=yes","builtin_only=true&builtin_only=false"] {
        assert_eq!(client.get_json(&format!("{path}?{query}")).unwrap().status,422,"{query}");
    }
    let fetch=|path:&str| {
        let response=client.get_json(path).unwrap();
        assert_eq!(response.status,200);
        json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    };
    let Value::Array(profiles)=fetch(path) else {panic!("profiles");};
    let ids:Vec<_>=profiles.iter().map(|p| { let Value::Object(p)=p else {panic!("row");}; p["id"].clone() }).collect();
    assert!(ids.contains(&Value::String("catalog-own".into())));
    assert!(ids.contains(&Value::String("catalog-global".into())));
    assert!(!ids.contains(&Value::String("catalog-foreign".into())));
    assert!(!ids.contains(&Value::String("catalog-orphan".into())));
    let Value::Array(builtin)=fetch(&format!("{path}?builtin_only=true")) else {panic!("builtin");};
    assert!(builtin.iter().all(|p|matches!(p,Value::Object(p) if p["is_builtin"]==Value::Bool(true) && p["id"]!=Value::String("catalog-foreign".into()))));
    let Value::Array(page)=fetch(&format!("{path}?limit=1")) else {panic!("page");};
    let Value::Object(first)=&page[0] else {panic!("row");};
    assert_eq!(first["id"],Value::String("catalog-global".into()));
    let Value::Array(next)=fetch(&format!("{path}?limit=1&offset=1")) else {panic!("page");};
    assert_ne!(page,next);
    let own=fetch(&format!("{path}/catalog-own"));
    assert_eq!(own,fetch(&format!("{path}/catalog-own-slug")));
    let Value::Object(own)=own else {panic!("own");};
    assert_eq!(own["default_capabilities"],json::parse(r#"["read","edit"]"#).unwrap());
    assert_eq!(own["allowed_tools"],json::parse(r#"["read"]"#).unwrap());
    for id in ["catalog-foreign","catalog-foreign-slug","catalog-orphan","missing"] {
        assert_eq!(client.get_json(&format!("{path}/{id}")).unwrap().status,404);
    }
    assert_eq!(client.get_json(&format!("{path}/catalog-own?limit=1")).unwrap().status,422);
    probe.batch("UPDATE worker_profiles SET system_prompt=repeat('x',1100000) WHERE id='catalog-own';").unwrap();
    assert_eq!(client.get_json(&format!("{path}/catalog-own")).unwrap().status,413);
    assert_eq!(client.get_json(path).unwrap().status,413);
    assert_eq!(client.get_json(&format!("{path}?builtin_only=true")).unwrap().status,200);
    probe.batch("UPDATE worker_profiles SET system_prompt=repeat('x',600000) WHERE id IN ('catalog-own','catalog-global');").unwrap();
    assert_eq!(client.get_json(&format!("{path}/catalog-own")).unwrap().status,200);
    assert_eq!(client.get_json(path).unwrap().status,413);
    assert_eq!(client.get_json(&format!("{path}?limit=1")).unwrap().status,200);
    probe.batch("DELETE FROM worker_profiles WHERE id LIKE 'catalog-%';").unwrap();
}

fn exercise_profile_writes(db:&Database,address:std::net::SocketAddr) {
    use codetether_api::{http::client::read_response,json::{self,Value}};
    use std::io::{Write,BufReader};
    let path="/v1/agent/worker-profiles";
    let send=|method:&str,path:&str,body:&str| {
        let mut socket=std::net::TcpStream::connect(address).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(socket,"{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer synthetic-test-credential\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        read_response(&mut BufReader::new(socket)).unwrap()
    };
    for body in [r#"{}"#,r#"{"slug":"test"}"#,r#"{"slug":"Bad Slug","name":"Test"}"#,
        r#"{"slug":"test","name":"Test","tenant_id":"t2"}"#,r#"{"slug":"test","name":"Test","is_builtin":true}"#,
        r#"{"slug":"test","name":"Test","default_capabilities":[1]}"#,r#"{"slug":"test","name":"Test","default_model_tier":"unknown"}"#] {
        assert_eq!(send("POST",path,body).status,422,"{body}");
    }
    let body=r#"{"slug":"write-custom","name":"Custom","default_model_ref":"provider:model","allowed_tools":["read"],"allowed_paths":["/test"],"allowed_namespaces":["dev"]}"#;
    let created=send("POST",path,body);
    assert_eq!(created.status,201);
    let Value::Object(created)=json::parse(std::str::from_utf8(&created.body).unwrap()).unwrap() else {panic!("profile");};
    let Value::String(id)=&created["id"] else {panic!("id");};
    let detail=format!("{path}/{id}");
    assert_eq!(created["tenant_id"],Value::String("t1".into()));
    assert!(matches!(&created["user_id"],Value::String(s) if !s.is_empty()));
    assert_eq!(created["is_builtin"],Value::Bool(false));
    assert_eq!(created["default_capabilities"],Value::Array(vec![]));
    assert_eq!(send("POST",path,body).status,409);
    let mut probe=db.connect();
    probe.batch("INSERT INTO worker_profiles(id,slug,name,tenant_id,is_builtin) VALUES ('write-builtin','write-builtin','Builtin',NULL,true),('write-foreign','write-foreign','Foreign','t2',false);").unwrap();
    for protected in ["write-builtin","write-foreign","missing"] {
        assert_eq!(send("PATCH",&format!("{path}/{protected}"),r#"{"name":"Changed"}"#).status,404);
        assert_eq!(send("DELETE",&format!("{path}/{protected}"),"").status,404);
    }
    assert_eq!(send("PATCH",&detail,r#"{"slug":"write-builtin"}"#).status,409);
    assert_eq!(send("PATCH",&detail,r#"{"is_builtin":true}"#).status,422);
    assert_eq!(send("PATCH",&detail,r#"{}"#).status,422);
    assert_eq!(send("PATCH",&detail,r#"{"allowed_tools":"*"}"#).status,422);
    let patched=send("PATCH",&detail,r##"{"slug":"write-renamed","name":"Renamed","description":"Description","system_prompt":"Instructions","default_capabilities":["build"],"default_model_tier":"heavy","default_model_ref":null,"allowed_tools":[],"allowed_paths":null,"allowed_namespaces":["test"],"default_agent_type":"plan","icon":"X","color":"#123456"}"##);
    assert_eq!(patched.status,200);
    let Value::Object(patched)=json::parse(std::str::from_utf8(&patched.body).unwrap()).unwrap() else {panic!("profile");};
    assert_eq!(patched["name"],Value::String("Renamed".into()));
    assert_eq!(patched["default_model_ref"],Value::Null);
    assert_eq!(patched["allowed_paths"],Value::Null);
    assert_eq!(patched["allowed_tools"],Value::Array(vec![]));
    assert_eq!(send("GET",&format!("{path}/write-renamed"),"").status,200);
    probe.query("UPDATE worker_profiles SET system_prompt=repeat('x',1100000) WHERE id=$1",&[Some(id)]).unwrap();
    assert_eq!(send("PATCH",&detail,r#"{"name":"Oversized rollback"}"#).status,413);
    assert_eq!(probe.query("SELECT name FROM worker_profiles WHERE id=$1",&[Some(id)]).unwrap().rows,vec![vec![Some("Renamed".into())]]);
    probe.query("UPDATE worker_profiles SET system_prompt='Reset' WHERE id=$1",&[Some(id)]).unwrap();
    probe.batch("CREATE FUNCTION reject_profile_write() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test'; END $$; CREATE CONSTRAINT TRIGGER reject_profile_write AFTER INSERT OR UPDATE OR DELETE ON worker_profiles DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_profile_write();").unwrap();
    let failed=send("PATCH",&detail,r#"{"name":"Rollback"}"#);
    assert_eq!(failed.status,503);
    let Value::Object(failed)=json::parse(std::str::from_utf8(&failed.body).unwrap()).unwrap() else {panic!("error");};
    assert_eq!(failed["profile_id"],Value::String(id.clone()));
    assert_eq!(send("DELETE",&detail,"").status,503);
    let failed=send("POST",path,r#"{"slug":"write-rollback","name":"Rollback"}"#);
    assert_eq!(failed.status,503);
    assert_eq!(probe.query("SELECT name FROM worker_profiles WHERE id=$1",&[Some(id)]).unwrap().rows,vec![vec![Some("Renamed".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM worker_profiles WHERE slug='write-rollback'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_profile_write ON worker_profiles; DROP FUNCTION reject_profile_write();").unwrap();
    probe.query("UPDATE worker_profiles SET system_prompt=repeat('x',1100000) WHERE id=$1",&[Some(id)]).unwrap();
    assert_eq!(send("DELETE",&detail,"").status,200);
    assert_eq!(send("GET",&detail,"").status,404);
    assert_eq!(send("DELETE",&detail,"").status,404);
    probe.batch("DELETE FROM worker_profiles WHERE id IN ('write-builtin','write-foreign');").unwrap();
}

fn exercise_profile_assignment(db:&Database,address:std::net::SocketAddr) {
    use codetether_api::{http::client::{LocalClient,read_response},json::{self,Value}};
    use std::io::{Write,BufReader};
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let path="/v1/agent/workers/assign-worker/profile";
    let mut probe=db.connect();
    probe.batch("INSERT INTO workers(worker_id,name,tenant_id) VALUES ('assign-worker','Own','t1'),('assign-foreign-worker','Foreign','t2'); INSERT INTO worker_profiles(id,slug,name,tenant_id,is_builtin) VALUES ('assign-own','assign-own','Own','t1',false),('assign-builtin','assign-builtin','Builtin',NULL,true),('assign-foreign','assign-foreign','Foreign','t2',true),('assign-orphan','assign-orphan','Orphan',NULL,false);").unwrap();
    assert_eq!(LocalClient::new(address,Duration::from_secs(5)).unwrap().post_json(path,br#"{"profile_id":"assign-own"}"#).unwrap().status,401);
    assert_eq!(client.get_json(path).unwrap().status,405);
    for body in [r#"{}"#,r#"{"profile_id":""}"#,r#"{"profile_id":1}"#,r#"{"profile_id":"assign-own","tenant_id":"t2"}"#] {
        assert_eq!(client.post_json(path,body.as_bytes()).unwrap().status,422);
    }
    assert_eq!(client.post_json(&format!("{path}?tenant_id=t2"),br#"{"profile_id":null}"#).unwrap().status,422);
    for profile in ["assign-foreign","assign-orphan","missing"] {
        assert_eq!(client.post_json(path,format!(r#"{{"profile_id":"{profile}"}}"#).as_bytes()).unwrap().status,404);
    }
    for worker in ["assign-foreign-worker","missing"] {
        assert_eq!(client.post_json(&format!("/v1/agent/workers/{worker}/profile"),br#"{"profile_id":"assign-own"}"#).unwrap().status,404);
        assert_eq!(client.post_json(&format!("/v1/agent/workers/{worker}/profile"),br#"{"profile_id":null}"#).unwrap().status,404);
    }
    let assigned=client.post_json(path,br#"{"profile_id":"assign-own"}"#).unwrap();
    assert_eq!(assigned.status,200);
    let Value::Object(assigned)=json::parse(std::str::from_utf8(&assigned.body).unwrap()).unwrap() else {panic!("assignment");};
    assert_eq!(assigned["worker_id"],Value::String("assign-worker".into()));
    assert_eq!(assigned["profile_id"],Value::String("assign-own".into()));
    assert_eq!(probe.query("SELECT profile_id FROM workers WHERE worker_id='assign-worker'",&[]).unwrap().rows,vec![vec![Some("assign-own".into())]]);
    assert_eq!(client.post_json(path,br#"{"profile_id":"assign-builtin"}"#).unwrap().status,200);
    probe.batch("CREATE FUNCTION reject_assignment() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.worker_id='assign-worker' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_assignment AFTER UPDATE ON workers DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_assignment();").unwrap();
    let failed=client.post_json(path,br#"{"profile_id":"assign-own"}"#).unwrap();
    assert_eq!(failed.status,503);
    let Value::Object(failed)=json::parse(std::str::from_utf8(&failed.body).unwrap()).unwrap() else {panic!("error");};
    assert_eq!(failed["worker_id"],Value::String("assign-worker".into()));
    assert_eq!(failed["profile_id"],Value::String("assign-own".into()));
    assert_eq!(client.post_json(path,br#"{"profile_id":null}"#).unwrap().status,503);
    assert_eq!(probe.query("SELECT profile_id FROM workers WHERE worker_id='assign-worker'",&[]).unwrap().rows,vec![vec![Some("assign-builtin".into())]]);
    probe.batch("DROP TRIGGER reject_assignment ON workers; DROP FUNCTION reject_assignment();").unwrap();
    for _ in 0..2 { assert_eq!(client.post_json(path,br#"{"profile_id":null}"#).unwrap().status,200); }
    assert_eq!(probe.query("SELECT profile_id FROM workers WHERE worker_id='assign-worker'",&[]).unwrap().rows,vec![vec![None]]);
    // Deleting a custom profile clears durable worker references.
    assert_eq!(client.post_json(path,br#"{"profile_id":"assign-own"}"#).unwrap().status,200);
    let mut socket=std::net::TcpStream::connect(address).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(socket,"DELETE /v1/agent/worker-profiles/assign-own HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer synthetic-test-credential\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    assert_eq!(read_response(&mut BufReader::new(socket)).unwrap().status,200);
    assert_eq!(probe.query("SELECT profile_id FROM workers WHERE worker_id='assign-worker'",&[]).unwrap().rows,vec![vec![None]]);
    assert_eq!(probe.query("SELECT profile_id FROM workers WHERE worker_id='assign-foreign-worker'",&[]).unwrap().rows,vec![vec![None]]);
    probe.batch("DELETE FROM workers WHERE worker_id IN ('assign-worker','assign-foreign-worker'); DELETE FROM worker_profiles WHERE id IN ('assign-builtin','assign-foreign','assign-orphan');").unwrap();
}

fn exercise_agent_definition_reads(db: &Database, address: std::net::SocketAddr) {
    use codetether_api::{http::client::LocalClient, json::{self, Value}};
    let client = LocalClient::new(address, Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let path = "/v1/agent/agents";
    let mut probe = db.connect();
    probe.batch("INSERT INTO workers(worker_id,name,tenant_id) VALUES ('defs-own','Own','t1'),('defs-foreign','Foreign','t2');
      INSERT INTO agent_definitions(id,name,tenant_id,worker_id,native,hidden) VALUES
      ('defs-a','A','t1','defs-own',false,false),
      ('defs-b','B','t1','defs-own',true,false),
      ('defs-c','C','t1','defs-own',false,true),
      ('defs-d','D','t2','defs-foreign',false,false),
      ('defs-e','E','t1','defs-foreign',false,false);").unwrap();
    assert_eq!(LocalClient::new(address, Duration::from_secs(5)).unwrap().get_json(path).unwrap().status, 401);
    let ids = |target: &str| {
        let response = client.get_json(target).unwrap();
        assert_eq!(response.status, 200, "{target}");
        let Value::Array(values) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else { panic!("array"); };
        values.into_iter().map(|v| { let Value::Object(o) = v else { panic!("object"); }; o["id"].clone() }).collect::<Vec<_>>()
    };
    let custom = ids("/v1/agent/agents?worker_id=defs-own&include_builtins=false");
    assert_eq!(custom, vec![Value::String("defs-a".into())]);
    assert_eq!(ids("/v1/agent/workers/defs-own/agents"), vec![Value::String("defs-a".into()), Value::String("defs-b".into())]);
    let all = ids("/v1/agent/agents?worker_id=defs-own");
    assert_eq!(all.len(), 7);
    assert_eq!(ids("/v1/agent/agents?worker_id=defs-own&offset=5&limit=2"), all[5..].to_vec());
    assert!(ids("/v1/agent/agents?worker_id=defs-own&offset=7").is_empty());
    for id in ["defs-a", "defs-b", "defs-c", "builtin-build"] {
        assert_eq!(client.get_json(&format!("{path}/{id}")).unwrap().status, 200);
    }
    for id in ["defs-d", "defs-e", "missing"] {
        assert_eq!(client.get_json(&format!("{path}/{id}")).unwrap().status, 404);
    }
    for worker in ["defs-foreign", "missing"] {
        assert_eq!(client.get_json(&format!("{path}?worker_id={worker}")).unwrap().status, 404);
        assert_eq!(client.get_json(&format!("/v1/agent/workers/{worker}/agents")).unwrap().status, 404);
    }
    for query in ["tenant_id=t2", "limit=0", "limit=201", "offset=-1", "include_builtins=yes", "limit=1&limit=2"] {
        assert_eq!(client.get_json(&format!("{path}?{query}")).unwrap().status, 422);
    }
    assert_eq!(client.get_json(&format!("{path}/defs-a?limit=1")).unwrap().status, 422);
    assert_eq!(client.post_json(path,b"{}").unwrap().status,405);
    probe.batch("UPDATE agent_definitions SET system_prompt=repeat('x',1100000) WHERE id='defs-a';").unwrap();
    assert_eq!(client.get_json(&format!("{path}/defs-a")).unwrap().status, 413);
    assert_eq!(client.get_json("/v1/agent/workers/defs-own/agents").unwrap().status, 413);
    assert_eq!(client.get_json(&format!("{path}?limit=1")).unwrap().status, 200);
    probe.batch("UPDATE agent_definitions SET system_prompt=repeat('x',600000) WHERE id IN ('defs-a','defs-b');").unwrap();
    assert_eq!(client.get_json("/v1/agent/workers/defs-own/agents").unwrap().status, 413);
    assert_eq!(client.get_json("/v1/agent/workers/defs-own/agents?limit=1").unwrap().status, 200);

    use std::io::{Write,BufReader};
    let send=|method:&str,path:&str,body:&str| {
        let mut socket=std::net::TcpStream::connect(address).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(socket,"{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer synthetic-test-credential\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        codetether_api::http::client::read_response(&mut BufReader::new(socket)).unwrap()
    };
    let collection="/v1/agent/workers/defs-own/agents";
    for body in [r#"{}"#,r#"{"name":""}"#,r#"{"name":"New","native":true}"#,r#"{"name":"New","tenant_id":"t2"}"#,
        r#"{"name":"New","mode":"invalid"}"#,r#"{"name":"New","temperature":3}"#,r#"{"name":"New","top_p":1.1}"#,
        r#"{"name":"New","max_steps":1.5}"#,r#"{"name":"New","hidden":null}"#] {
        assert_eq!(send("POST",collection,body).status,422,"{body}");
    }
    assert_eq!(send("POST","/v1/agent/workers/defs-foreign/agents",r#"{"name":"New"}"#).status,404);
    let created=send("POST",collection,r#"{"name":"New","temperature":0.7,"top_p":0.9,"max_steps":20,"model":"test","hidden":true}"#);
    assert_eq!(created.status,201);
    let Value::Object(created)=json::parse(std::str::from_utf8(&created.body).unwrap()).unwrap() else {panic!("created");};
    let Value::Object(agent)=&created["agent"] else {panic!("agent");};
    let Value::String(id)=&agent["id"] else {panic!("id");};
    assert_eq!(agent["tenant_id"],Value::String("t1".into()));
    assert_eq!(agent["worker_id"],Value::String("defs-own".into()));
    assert_eq!(agent["native"],Value::Bool(false));
    assert_eq!(agent["mode"],Value::String("primary".into()));
    let detail=format!("{collection}/{id}");
    assert_eq!(send("POST",collection,r#"{"name":"New"}"#).status,409);
    assert_eq!(send("PUT",&detail,r#"{"name":"A"}"#).status,409);
    let updated=send("PUT",&detail,r#"{"model":null,"temperature":null,"max_steps":null,"hidden":false,"mode":"subagent"}"#);
    assert_eq!(updated.status,200);
    let Value::Object(updated)=json::parse(std::str::from_utf8(&updated.body).unwrap()).unwrap() else {panic!("updated");};
    let Value::Object(agent)=&updated["agent"] else {panic!("agent");};
    assert_eq!(agent["model"],Value::Null);
    assert_eq!(agent["temperature"],Value::Null);
    assert_eq!(agent["max_steps"],Value::Null);
    assert_eq!(agent["hidden"],Value::Bool(false));
    for blocked in ["defs-b","defs-d","defs-e","missing"] {
        assert_eq!(send("PUT",&format!("{collection}/{blocked}"),r#"{"name":"Changed"}"#).status,404);
        assert_eq!(send("DELETE",&format!("{collection}/{blocked}"),"").status,404);
    }
    assert_eq!(send("PUT",&format!("/v1/agent/workers/defs-foreign/agents/{id}"),r#"{"name":"Changed"}"#).status,404);
    assert_eq!(send("PUT",&format!("{detail}?tenant_id=t2"),r#"{"name":"Changed"}"#).status,422);
    assert_eq!(send("PUT",&format!("{collection}/defs-a"),r#"{"name":"Oversized"}"#).status,200);
    probe.batch("UPDATE agent_definitions SET system_prompt=repeat('x',1100000) WHERE id='defs-a';").unwrap();
    assert_eq!(send("PUT",&format!("{collection}/defs-a"),r#"{"name":"Rollback"}"#).status,413);
    assert_eq!(probe.query("SELECT name FROM agent_definitions WHERE id='defs-a'",&[]).unwrap().rows,vec![vec![Some("Oversized".into())]]);
    probe.batch("CREATE FUNCTION reject_definition_write() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test'; END $$; CREATE CONSTRAINT TRIGGER reject_definition_write AFTER INSERT OR UPDATE OR DELETE ON agent_definitions DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_definition_write();").unwrap();
    let failed=send("PUT",&detail,r#"{"name":"Rollback"}"#);
    assert_eq!(failed.status,503);
    let Value::Object(failed)=json::parse(std::str::from_utf8(&failed.body).unwrap()).unwrap() else {panic!("error");};
    assert_eq!(failed["agent_definition_id"],Value::String(id.clone()));
    assert_eq!(send("DELETE",&detail,"").status,503);
    assert_eq!(send("POST",collection,r#"{"name":"Rollback new"}"#).status,503);
    assert_eq!(probe.query("SELECT name FROM agent_definitions WHERE id=$1",&[Some(id)]).unwrap().rows,vec![vec![Some("New".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM agent_definitions WHERE name='Rollback new'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_definition_write ON agent_definitions; DROP FUNCTION reject_definition_write();").unwrap();
    assert_eq!(send("DELETE",&detail,"").status,200);
    assert_eq!(client.get_json(&format!("{path}/{id}")).unwrap().status,404);
    assert_eq!(send("DELETE",&detail,"").status,404);
    probe.batch("DELETE FROM agent_definitions WHERE id LIKE 'defs-%'; DELETE FROM workers WHERE worker_id LIKE 'defs-%';").unwrap();
}


fn exercise_workspace_details(db: &Database, address: std::net::SocketAddr) {
    use codetether_api::{http::client::LocalClient,json::{self,Value}};
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let mut probe=db.connect();
    probe.batch("INSERT INTO workers(worker_id,name,tenant_id) VALUES ('detail-other-worker','Other','t2');
        INSERT INTO workspaces(id,name,path,tenant_id,git_url,git_branch,worker_id) VALUES
        ('detail-own','Owned','/owned','t1','https://example.test/project.git','dev',NULL),
        ('detail-foreign','Foreign','/foreign','t2',NULL,NULL,NULL),
        ('detail-conflict','Conflict','/conflict','t1',NULL,NULL,'detail-other-worker');").unwrap();
    let alias=client.get_json("/v1/agent/workspaces?include_duplicates=true").unwrap();
    let listing=client.get_json("/v1/agent/workspaces/list?include_duplicates=true").unwrap();
    assert_eq!(alias.status,200);
    assert_eq!(alias.body,listing.body);
    let Value::Array(catalog)=json::parse(std::str::from_utf8(&alias.body).unwrap()).unwrap() else {panic!("catalog");};
    assert!(catalog.iter().any(|v|matches!(v,Value::Object(row) if row["id"]==Value::String("detail-own".into()) && row["git_branch"]==Value::String("dev".into()))));
    assert!(!catalog.iter().any(|v|matches!(v,Value::Object(row) if row["id"]==Value::String("detail-foreign".into()))));
    assert_eq!(LocalClient::new(address,Duration::from_secs(5)).unwrap().get_json("/v1/agent/workspaces").unwrap().status,401);
    let path="/v1/agent/workspaces/detail-own";
    assert_eq!(LocalClient::new(address,Duration::from_secs(5)).unwrap().get_json(path).unwrap().status,401);
    let response=client.get_json(path).unwrap();
    assert_eq!(response.status,200);
    let Value::Object(row)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else {panic!("workspace");};
    assert_eq!(row["id"],Value::String("detail-own".into()));
    assert_eq!(row["git_branch"],Value::String("dev".into()));
    assert_eq!(row["git_url"],Value::String("https://example.test/project.git".into()));
    for id in ["detail-foreign","detail-conflict","missing"] {
        assert_eq!(client.get_json(&format!("/v1/agent/workspaces/{id}")).unwrap().status,404);
    }
    assert_eq!(client.get_json("/v1/agent/workspaces/detail%2down").unwrap().status,200);
    assert_eq!(client.get_json(&format!("{path}?include_runtime_status=false")).unwrap().status,200);
    assert_eq!(client.get_json(&format!("{path}?include_runtime_status=true")).unwrap().status,200);
    probe.batch(r#"UPDATE workspaces SET agent_config='{"workspace_runtime":"vm","vm_name":"test-vm"}' WHERE id='detail-own';"#).unwrap();
    assert_eq!(client.get_json(&format!("{path}?include_runtime_status=true")).unwrap().status,503);
    assert_eq!(client.get_json(path).unwrap().status,200);
    for query in ["tenant_id=t2","include_runtime_status=yes","include_runtime_status=true&include_runtime_status=false"] {
        assert_eq!(client.get_json(&format!("{path}?{query}")).unwrap().status,422);
    }
    assert_eq!(client.post_json(path,b"{}").unwrap().status,405);
    probe.batch("UPDATE workspaces SET description=repeat('x',1100000) WHERE id='detail-own';").unwrap();
    assert_eq!(client.get_json(path).unwrap().status,413);
    probe.batch("DELETE FROM workspaces WHERE id IN ('detail-own','detail-foreign','detail-conflict'); DELETE FROM workers WHERE worker_id='detail-other-worker';").unwrap();
}


#[test]
fn tcp_transport_rejects_remote_addresses_and_password_challenges() {
    use std::net::TcpListener;
    for address in ["192.0.2.1:5432","0.0.0.0:5432","[::]:5432","127.0.0.1:0"] {
        assert!(matches!(Session::connect_tcp(address.parse().unwrap(),"u","d",Duration::from_secs(1)),Err(Error::InvalidInput)));
    }
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();
    let address=listener.local_addr().unwrap();
    let worker=std::thread::spawn(move || {
        let (mut socket,_)=listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut size=[0;4];
        socket.read_exact(&mut size).unwrap();
        let mut startup=vec![0;u32::from_be_bytes(size) as usize-4];
        socket.read_exact(&mut startup).unwrap();
        assert_eq!(&startup[..4],&196610_u32.to_be_bytes());
        socket.write_all(&[b'R',0,0,0,8,0,0,0,3]).unwrap();
        let mut byte=[0];
        assert_eq!(socket.read(&mut byte).unwrap(),0);
    });
    assert!(matches!(Session::connect_tcp(address,"u","d",Duration::from_secs(2)),Err(Error::UnsupportedAuth)));
    worker.join().unwrap();
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; isolated loopback TCP database"]
fn tcp_transport_runs_real_queries_and_executable_migrations() {
    let db=Database::start_transport(true);
    let port=Command::new("docker").args(["port",&db.id,"5432/tcp"]).output().unwrap();
    assert!(port.status.success());
    let address=String::from_utf8(port.stdout).unwrap().trim().parse().unwrap();
    let mut session=Session::connect_tcp(address,"postgres","postgres",Duration::from_secs(5)).unwrap();
    assert_eq!(session.protocol_minor(),0);
    let result=session.query("SELECT $1::text, $2::text",&[Some("bound ' value 世界"),None]).unwrap();
    assert_eq!(result.rows,vec![vec![Some("bound ' value 世界".into()),None]]);
    assert_eq!(session.query("BEGIN",&[]).unwrap().transaction,Transaction::InTransaction);
    session.query("CREATE TABLE tcp_rollback(id int)",&[]).unwrap();
    session.query("ROLLBACK",&[]).unwrap();
    assert_eq!(session.query("SELECT to_regclass('tcp_rollback')::text",&[]).unwrap().rows,vec![vec![None]]);
    let run=|| Command::new(env!("CARGO_BIN_EXE_codetether-api"))
        .args(["--postgres-address",&address.to_string(),"--postgres-user","postgres","--postgres-database","postgres","--migrate-only"]).output().unwrap();
    let migrated=run();
    assert!(migrated.status.success(),"{}",String::from_utf8_lossy(&migrated.stderr));
    assert!(session.query("SELECT id FROM workspaces LIMIT 1",&[]).is_ok());
    let repeated=run();
    assert!(repeated.status.success(),"{}",String::from_utf8_lossy(&repeated.stderr));
    assert!(String::from_utf8_lossy(&repeated.stderr).contains("0 applied"));
    assert!(matches!(session.query("SELECT no_such_tcp_column",&[]),Err(Error::Server(_))));
    assert!(matches!(session.query("SELECT 1",&[]),Err(Error::Closed)));
}


fn exercise_workspace_registration(db:&Database,address:std::net::SocketAddr) {
    use codetether_api::{http::client::LocalClient,json::{self,Value}};
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let path="/v1/agent/workspaces";
    let mut probe=db.connect();
    let original=probe.query("SELECT advertised_workspaces::text FROM workers WHERE worker_id='worker-two'",&[]).unwrap().rows[0][0].clone();
    probe.batch("INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('register-foreign','Foreign','/remote','t2');").unwrap();
    assert_eq!(LocalClient::new(address,Duration::from_secs(5)).unwrap().post_json(path,b"{}").unwrap().status,401);
    assert_eq!(client.get_json(path).unwrap().status,200);
    for body in [r#"{}"#,r#"{"worker_id":"worker-two","name":"Test"}"#,
        r#"{"worker_id":"worker-two","name":"Test","path":"/remote","tenant_id":"t2"}"#,
        r#"{"worker_id":"worker-two","name":"Test","path":"/remote","runtime":"vm"}"#,
        r#"{"worker_id":"worker-two","name":"Test","path":"/remote","git_token":"secret"}"#] {
        assert_eq!(client.post_json(path,body.as_bytes()).unwrap().status,422,"{body}");
    }
    assert_eq!(client.post_json(path,br#"{"worker_id":"someone-else","name":"Test","path":"/remote"}"#).unwrap().status,403);
    let body=br#"{"workspace_id":"register-own","worker_id":"worker-two","name":"Test","path":"/remote","git_url":"https://example.test/repo.git","git_branch":"dev","agent_config":{"model":"example"}}"#;
    let created=client.post_json(path,body).unwrap();
    assert_eq!(created.status,200);
    let Value::Object(created)=json::parse(std::str::from_utf8(&created.body).unwrap()).unwrap() else {panic!("response");};
    let Value::Object(workspace)=&created["workspace"] else {panic!("workspace");};
    assert_eq!(workspace["tenant_id"],Value::String("t1".into()));
    assert_eq!(workspace["worker_id"],Value::String("worker-two".into()));
    assert_eq!(workspace["git_branch"],Value::String("dev".into()));
    assert_eq!(client.post_json(path,body).unwrap().status,200);
    assert_eq!(probe.query("SELECT count(*)::text FROM workers,jsonb_array_elements_text(advertised_workspaces) item WHERE worker_id='worker-two' AND item='register-own'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    assert_eq!(client.post_json(path,br#"{"workspace_id":"register-own","worker_id":"worker-two","name":"Updated","path":"/remote"}"#).unwrap().status,200);
    assert_eq!(probe.query("SELECT name,git_branch FROM workspaces WHERE id='register-own'",&[]).unwrap().rows,vec![vec![Some("Updated".into()),Some("dev".into())]]);
    assert_eq!(client.post_json(path,br#"{"workspace_id":"register-own","worker_id":"worker-two","name":"Moved","path":"/other"}"#).unwrap().status,409);
    assert_eq!(client.post_json(path,br#"{"workspace_id":"register-foreign","worker_id":"worker-two","name":"Stolen","path":"/remote"}"#).unwrap().status,409);
    probe.batch("CREATE FUNCTION reject_workspace_registration() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='register-rollback' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_workspace_registration AFTER INSERT ON workspaces DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_workspace_registration();").unwrap();
    let failed=client.post_json(path,br#"{"workspace_id":"register-rollback","worker_id":"worker-two","name":"Rollback","path":"/rollback"}"#).unwrap();
    assert_eq!(failed.status,503);
    assert!(String::from_utf8(failed.body).unwrap().contains("register-rollback"));
    assert_eq!(probe.query("SELECT count(*)::text FROM workspaces WHERE id='register-rollback'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT (advertised_workspaces ? 'register-rollback')::text FROM workers WHERE worker_id='worker-two'",&[]).unwrap().rows,vec![vec![Some("false".into())]]);
    probe.batch("DROP TRIGGER reject_workspace_registration ON workspaces; DROP FUNCTION reject_workspace_registration(); DELETE FROM workspaces WHERE id IN ('register-own','register-foreign');").unwrap();
    probe.query("UPDATE workers SET advertised_workspaces=$1::jsonb WHERE worker_id='worker-two'",&[original.as_deref()]).unwrap();
}


fn exercise_workspace_requests(db:&Database,address:std::net::SocketAddr){
    use codetether_api::{http::client::LocalClient,json::{self,Value}};
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer("synthetic-test-credential").unwrap();
    let mut probe=db.connect();
    let snapshot=probe.query("SELECT worker_id,status,last_seen::text FROM workers",&[]).unwrap().rows;
    probe.batch("UPDATE workers SET status='offline'; UPDATE workers SET status='active',last_seen='2026-01-03T00:00:00Z' WHERE worker_id='worker-two';").unwrap();
    let path="/v1/agent/workspaces";
    let created=client.post_json(path,br#"{"workspace_id":"request-own","name":"Requested","path":"/requested","agent_config":{"test":true}}"#).unwrap();
    assert_eq!(created.status,202,"{}",String::from_utf8_lossy(&created.body));
    let Value::Object(created)=json::parse(std::str::from_utf8(&created.body).unwrap()).unwrap() else {panic!("response");};
    let Value::String(task_id)=&created["task_id"] else {panic!("task");};
    assert_eq!(created["pending"],Value::Bool(true));
    assert_eq!(probe.query("SELECT tenant_id,worker_id,status FROM workspaces WHERE id='request-own'",&[]).unwrap().rows,vec![vec![Some("t1".into()),Some("worker-two".into()),Some("pending_registration".into())]]);
    assert_eq!(probe.query("SELECT agent_type,metadata->>'target_worker_id',metadata->>'path' FROM tasks WHERE id=$1",&[Some(task_id)]).unwrap().rows,vec![vec![Some("register_workspace".into()),Some("worker-two".into()),Some("/requested".into())]]);
    let pending=client.get_json("/v1/worker/tasks/pending").unwrap();
    assert_eq!(pending.status,200);
    assert!(String::from_utf8(pending.body).unwrap().contains(task_id));
    assert_eq!(client.post_json("/v1/agent/tasks",br#"{"workspace_id":"request-own","title":"Premature","prompt":"Run before validation"}"#).unwrap().status,404);
    assert_eq!(client.post_json(path,br#"{"workspace_id":"request-own","name":"Duplicate","path":"/requested"}"#).unwrap().status,409);
    let confirmed=client.post_json(path,br#"{"workspace_id":"request-own","worker_id":"worker-two","name":"Confirmed","path":"/requested"}"#).unwrap();
    assert_eq!(confirmed.status,200);
    assert_eq!(probe.query("SELECT status FROM workspaces WHERE id='request-own'",&[]).unwrap().rows,vec![vec![Some("active".into())]]);
    probe.batch("CREATE FUNCTION reject_workspace_request() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.workspace_id='request-rollback' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_workspace_request AFTER INSERT ON tasks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_workspace_request();").unwrap();
    let failed=client.post_json(path,br#"{"workspace_id":"request-rollback","name":"Rollback","path":"/rollback"}"#).unwrap();
    assert_eq!(failed.status,503);
    assert!(String::from_utf8(failed.body).unwrap().contains("registration_outcome_unknown"));
    assert_eq!(probe.query("SELECT count(*)::text FROM workspaces WHERE id='request-rollback'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE workspace_id='request-rollback'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    probe.batch("DROP TRIGGER reject_workspace_request ON tasks; DROP FUNCTION reject_workspace_request(); UPDATE workers SET status='offline';").unwrap();
    assert_eq!(client.post_json(path,br#"{"workspace_id":"request-no-worker","name":"No worker","path":"/none"}"#).unwrap().status,403);
    assert_eq!(probe.query("SELECT count(*)::text FROM workspaces WHERE id='request-no-worker'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    for row in snapshot {
        probe.query("UPDATE workers SET status=$2,last_seen=$3::timestamptz WHERE worker_id=$1",&[row[0].as_deref(),row[1].as_deref(),row[2].as_deref()]).unwrap();
    }
    probe.batch("DELETE FROM tasks WHERE workspace_id='request-own'; DELETE FROM workspaces WHERE id='request-own'; UPDATE workers SET advertised_workspaces=advertised_workspaces-'request-own' WHERE worker_id='worker-two';").unwrap();
}

#[test]
fn scram_password_connection_rejects_downgrades_and_invalid_settings() {
    use std::net::TcpListener;
    for address in ["192.0.2.1:5432", "127.0.0.1:0"] {
        assert!(matches!(Session::connect_tcp_password(address.parse().unwrap(), "u", "d", "password", Duration::from_secs(1)), Err(Error::InvalidInput)));
    }
    for password in ["", "pässword", "a\nb", "a\0b"] {
        assert!(matches!(Session::connect_tcp_password("127.0.0.1:1".parse().unwrap(), "u", "d", password, Duration::from_secs(1)), Err(Error::InvalidInput)));
    }
    // Explicit password authentication must not silently accept AuthenticationOk,
    // cleartext password, MD5, or a channel-binding-only offer on cleartext TCP.
    for body in [
        0i32.to_be_bytes().to_vec(),
        3i32.to_be_bytes().to_vec(),
        [5i32.to_be_bytes().as_slice(), b"salt"].concat(),
        [10i32.to_be_bytes().as_slice(), b"SCRAM-SHA-256-PLUS\0\0"].concat(),
        [10i32.to_be_bytes().as_slice(), b"SCRAM-SHA-256\0"].concat(),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut length = [0; 4];
            socket.read_exact(&mut length).unwrap();
            let mut startup = vec![0; u32::from_be_bytes(length) as usize - 4];
            socket.read_exact(&mut startup).unwrap();
            socket.write_all(b"R").unwrap();
            socket.write_all(&((body.len()+4) as u32).to_be_bytes()).unwrap();
            socket.write_all(&body).unwrap();
            assert_eq!(socket.read(&mut [0]).unwrap(), 0, "must not send password data");
        });
        assert!(Session::connect_tcp_password(address, "u", "d", "password", Duration::from_secs(2)).is_err());
        server.join().unwrap();
    }
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; isolated SCRAM database"]
fn scram_authenticates_real_postgres_over_unix_and_tcp() {
    let db = Database::start_transport(true);
    let mut admin = db.connect();
    admin.query("SET password_encryption = 'scram-sha-256'", &[]).unwrap();
    // This is a synthetic fixture password, never an application credential.
    admin.query("CREATE ROLE scram_test LOGIN PASSWORD 'synthetic =, SCRAM password'", &[]).unwrap();
    let changed = Command::new("docker").args([
        "exec", &db.id, "sh", "-c",
        "printf '%s\n' 'local all scram_test scram-sha-256' 'host all scram_test 0.0.0.0/0 scram-sha-256' 'host all scram_test ::0/0 scram-sha-256' 'local all all trust' 'host all all all trust' > /var/lib/postgresql/data/pg_hba.conf",
    ]).output().unwrap();
    assert!(changed.status.success());
    assert_eq!(admin.query("SELECT count(*)::text FROM pg_hba_file_rules WHERE error IS NOT NULL", &[]).unwrap().rows[0][0].as_deref(), Some("0"));
    admin.query("SELECT pg_reload_conf()", &[]).unwrap();
    let address = db.tcp.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    // Reload is asynchronous. Trust authentication fails the explicit SCRAM
    // connector, so only a verified SCRAM exchange can finish this wait.
    let mut tcp = loop {
        match Session::connect_tcp_password(address, "scram_test", "postgres", "synthetic =, SCRAM password", Duration::from_secs(2)) {
            Ok(session) => break session,
            Err(error) => {
                assert!(Instant::now()<deadline, "SCRAM startup failed: {error:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };
    assert_eq!(tcp.query("SELECT current_user::text, $1::text", &[Some("bound value")]).unwrap().rows,
        vec![vec![Some("scram_test".into()), Some("bound value".into())]]);
    let mut unix = Session::connect_password(&db.dir.join(".s.PGSQL.5432"), "scram_test", "postgres", "synthetic =, SCRAM password", Duration::from_secs(5)).unwrap();
    assert_eq!(unix.query("SELECT current_user::text", &[]).unwrap().rows[0][0].as_deref(), Some("scram_test"));
    assert!(matches!(Session::connect_tcp_password(address, "scram_test", "postgres", "wrong", Duration::from_secs(5)), Err(Error::Server(code)) if &code==b"28P01"));
    assert!(matches!(Session::connect_tcp(address, "scram_test", "postgres", Duration::from_secs(5)), Err(Error::UnsupportedAuth)));
    use codetether_api::postgres::usage::{Config, Endpoint, Password};
    for endpoint in [Endpoint::Tcp(address), Endpoint::Unix(db.dir.join(".s.PGSQL.5432"))] {
        let config = Config {
            endpoint, user: "scram_test".into(), database: "postgres".into(),
            password: Some(Password::new("synthetic =, SCRAM password".into()).unwrap()),
            timeout: Duration::from_secs(5),
        };
        let mut cloned = config.clone();
        assert_eq!(cloned.connect().unwrap().query("SELECT current_user::text", &[]).unwrap().rows[0][0].as_deref(), Some("scram_test"));
        cloned.password = Some(Password::new("wrong".into()).unwrap());
        assert!(matches!(cloned.connect(), Err(Error::Server(code)) if &code==b"28P01"));
        cloned.password = None;
        assert!(matches!(cloned.connect(), Err(Error::UnsupportedAuth)));
    }
    admin.query("ALTER ROLE scram_test SUPERUSER", &[]).unwrap();
    let migrate = |password: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codetether-api"));
        command.env("DATABASE_URL", "invalid-primary-url").env("A2A_DATABASE_URL", "invalid-secondary-url");
        command.args(["--postgres-address", &address.to_string(), "--postgres-user", "scram_test",
            "--postgres-database", "postgres", "--postgres-password-env", "CODETETHER_TEST_SCRAM_PASSWORD", "--migrate-only"]);
        if let Some(password) = password { command.env("CODETETHER_TEST_SCRAM_PASSWORD", password); }
        else { command.env_remove("CODETETHER_TEST_SCRAM_PASSWORD"); }
        command.output().unwrap()
    };
    for password in [None, Some("invalid-synthetic-password")] {
        let output = migrate(password);
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("invalid-synthetic-password"));
    }
    let first = migrate(Some("synthetic =, SCRAM password"));
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    assert!(tcp.query("SELECT id FROM workspaces LIMIT 1", &[]).is_ok());
    let second = migrate(Some("synthetic =, SCRAM password"));
    assert!(second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("0 applied"));
    let url = format!("postgresql://scram_test:synthetic%20%3D%2C%20SCRAM%20password@{address}/postgres?sslmode=disable");
    let socket_url = format!("postgresql://scram_test:synthetic%20%3D%2C%20SCRAM%20password@{}/postgres", db.dir.to_str().unwrap().replace('/', "%2F"));
    assert_eq!(Config::from_url(&url, Duration::from_secs(5)).unwrap().connect().unwrap()
        .query("SELECT current_user::text", &[]).unwrap().rows[0][0].as_deref(), Some("scram_test"));
    for (primary, secondary) in [(&url[..], "invalid-secondary-url"), ("", &url[..]), (&socket_url[..], "invalid-secondary-url")] {
        let output = Command::new(env!("CARGO_BIN_EXE_codetether-api"))
            .arg("--migrate-only").env("DATABASE_URL", primary).env("A2A_DATABASE_URL", secondary)
            .output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stderr).contains("0 applied"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("synthetic"));
    }
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; real signed Keycloak HTTP authentication"]
fn keycloak_http_authentication_uses_database_tenant_and_denies_worker_impersonation() {
    use codetether_api::{
        http::{Header,Request,ServerConfig,client::LocalClient},
        identity::keycloak_verify::TrustedIssuer,
        json::{self,Value},
        policy::{Opa,access::IdentityVerifier},
        postgres::{conversation_runtime::{Authenticate,Runtime},keycloak_auth::KeycloakAuthentication,usage},
        conversations::worker_sync,
        protocol::rpc::tasks::AccessError,
    };
    use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
    let db=Database::start_transport(true);
    let config=usage::Config {endpoint:db.endpoint(),password:None,user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    let migration=codetether_api::postgres::migrations::Database::from_config(&config).unwrap();
    codetether_api::migrations::run(migration,&codetether_api::migrations::bundled()).unwrap();
    let mut setup=db.connect();
    setup.query("INSERT INTO tenants(id,realm_name) VALUES ('verified-tenant','test'),('foreign','foreign')",&[]).unwrap();
    let Value::Object(fixture)=json::parse(include_str!("fixtures/keycloak-http.json")).unwrap() else {panic!();};
    let Value::Object(tokens)=&fixture["tokens"] else {panic!();};
    let token=|name:&str| {let Value::String(value)=&tokens[name] else {panic!();};value.as_str()};
    let issuer=||TrustedIssuer::new("https://keycloak.example/realms/test".into(),"test".into(),["test-api".into()].into(),json::encode(&fixture["jwks"]),4102444800).unwrap();
    let auth=KeycloakAuthentication::new(issuer(),config.clone());
    let request=|value:&str|Request {method:"GET".into(),target:"/v1/tenants/me".into(),headers:vec![
        Header{name:"authorization".into(),value:format!("bEaReR  {value}").into_bytes()},
        Header{name:"x-tenant-id".into(),value:b"foreign".to_vec()},
        Header{name:"x-worker-id".into(),value:b"forged-worker".to_vec()},
    ],trailers:vec![],body:br#"{"tenant_id":"foreign","roles":["admin"]}"#.to_vec()};
    let identity=auth.authenticate(&request(token("valid"))).unwrap();
    let context=identity.verify().unwrap();
    assert_eq!(context["tenant_id"],Value::String("verified-tenant".into()));
    assert_eq!(context["user_id"],Value::String("signed-user".into()));
    assert_eq!(context["auth_source"],Value::String("keycloak".into()));
    assert_eq!(context["roles"],Value::Array(vec![Value::String("viewer".into())]));
    assert!(!context.contains_key("spiffe_id"));
    assert!(!context.contains_key("api_key_scopes"));
    assert!(!context.contains_key("access_token"));
    assert!(matches!(worker_sync::IdentityVerifier::verify_worker(&identity),Err(worker_sync::Error::Forbidden)));
    let unavailable=KeycloakAuthentication::new(issuer(),usage::Config {endpoint:usage::Endpoint::Unix(db.dir.join("missing")),..config.clone()});
    for name in ["expired","bad_roles","bad_scope","bad_email"] {
        assert!(matches!(unavailable.authenticate(&request(token(name))),Err(AccessError::Unauthenticated)),"{name}");
    }
    assert!(matches!(unavailable.authenticate(&request(token("valid"))),Err(AccessError::Unavailable)));
    let mut duplicate=request(token("valid"));duplicate.headers.push(duplicate.headers[0].clone());
    assert!(matches!(unavailable.authenticate(&duplicate),Err(AccessError::Unauthenticated)));
    let runtime=Runtime {
        authentication:auth,database:config,opa:Opa::new("127.0.0.1:1".parse().unwrap()).unwrap(),roles:Default::default(),loops:Default::default(),
        tenant_billing:None,billing_portal:None,execution_publisher:Arc::new(|_:&codetether_api::execution::AgentTask|Err(())),mcp:None,
        workers:codetether_api::workers::ConnectedRegistry::new(3,8).unwrap(),routing:Default::default(),local_bearer:None,local_runtime:None,
    };
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address=listener.local_addr().unwrap();
    let stop=Arc::new(AtomicBool::new(false));let shutdown=stop.clone();
    let thread=std::thread::spawn(move||runtime.serve(listener,ServerConfig::default(),shutdown).unwrap());
    struct Server(Arc<AtomicBool>,Option<std::thread::JoinHandle<()>>);
    impl Drop for Server {fn drop(&mut self){self.0.store(true,Ordering::Release);let _=self.1.take().unwrap().join();}}
    let _server=Server(stop,Some(thread));
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap();
    assert_eq!(client.get_json("/v1/tenants/me").unwrap().status,401);
    assert_eq!(client.clone().with_bearer(token("expired")).unwrap().get_json("/v1/tenants/me").unwrap().status,401);
    let client=client.with_bearer(token("valid")).unwrap();
    let response=client.get_json("/v1/tenants/me").unwrap();
    assert_eq!(response.status,200);
    let Value::Object(tenant)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else {panic!();};
    assert_eq!(tenant["id"],Value::String("verified-tenant".into()));
    assert_eq!(client.post_json("/v1/worker/tasks/claim",br#"{"task_id":"forged"}"#).unwrap().status,403);
    assert_eq!(client.get_json("/v1/worker/tasks/stream").unwrap().status,403);
    // The executable must construct this same authenticated runtime, rather
    // than continuing to serve only the probe handler.
    {
        use std::io::BufRead;
        let mut command=Command::new(env!("CARGO_BIN_EXE_codetether-api"));
        configure_application(&mut command,&db.dir);
        command.args(["--listen","127.0.0.1:0"])
            .env("DATABASE_URL",format!("postgresql://postgres@{}/postgres",db.tcp.unwrap()))
            .stderr(Stdio::piped());
        struct Child(std::process::Child);
        impl Drop for Child {fn drop(&mut self){let _=self.0.kill();let _=self.0.wait();}}
        let mut child=Child(command.spawn().unwrap());
        let mut logs=std::io::BufReader::new(child.0.stderr.take().unwrap());
        let mut line=String::new();
        logs.read_line(&mut line).unwrap();
        assert!(line.starts_with("Database migrations complete:"),"{line}");
        line.clear();logs.read_line(&mut line).unwrap();
        let binary_address=line.strip_prefix("Rust API listening on http://").unwrap().split(';').next().unwrap().parse().unwrap();
        let binary_client=LocalClient::new(binary_address,Duration::from_secs(5)).unwrap();
        assert_eq!(binary_client.get_json("/v1/tenants/me").unwrap().status,401);
        let binary_client=binary_client.with_bearer(token("valid")).unwrap();
        assert_eq!(binary_client.get_json("/v1/tenants/me").unwrap().status,200);
        assert_eq!(binary_client.get_json("/v1/worker/tasks/stream").unwrap().status,403);
        assert_eq!(binary_client.get_json("/health/ready").unwrap().status,503);
        let keys = db.dir.join("application-jwks.json");
        let saved_keys = fs::read(&keys).unwrap();
        fs::remove_file(&keys).unwrap();
        assert_eq!(binary_client.get_json("/v1/tenants/me").unwrap().status,503);
        fs::write(&keys, "invalid JSON").unwrap();
        assert_eq!(binary_client.get_json("/v1/tenants/me").unwrap().status,503);
        let replacement = db.dir.join("replacement-jwks.json");
        fs::write(&replacement, saved_keys).unwrap();
        fs::rename(&replacement, &keys).unwrap();
        assert_eq!(binary_client.get_json("/v1/tenants/me").unwrap().status,200);
    }
    setup.query("UPDATE tenants SET realm_name='detached' WHERE id='verified-tenant'",&[]).unwrap();
    assert_eq!(client.get_json("/v1/tenants/me").unwrap().status,404);
    setup.query("UPDATE tenants SET realm_name='test' WHERE id='verified-tenant'",&[]).unwrap();
    assert_eq!(client.get_json("/v1/tenants/me").unwrap().status,200);
    setup.query("ALTER TABLE tenants RENAME TO unavailable_tenants",&[]).unwrap();
    assert_eq!(client.get_json("/v1/tenants/me").unwrap().status,503);
}

fn configure_application(command: &mut Command, directory: &std::path::Path) {
    command.env_remove("SPIFFE_BUNDLE_FILE");
    command.env_remove("CODETETHER_BILLING_WORKER_ENABLED").env_remove("CODETETHER_BILLING_SCALING_ENABLED");
    command.env_remove("CODETETHER_CRONJOB_WORKSPACES").env_remove("CODETETHER_CRON_RECONCILE_ENABLED");
    command.env_remove("CODETETHER_CRON_WORKSPACES").env_remove("CODETETHER_SERVICE_TOKEN_FILE");
    command.env_remove("CODETETHER_HEALTH_WORKSPACES");
    command.env_remove("CODETETHER_RECOVERY_ENABLED").env_remove("CODETETHER_LOOP_WORKSPACES");
    use codetether_api::json::{self,Value};
    let Value::Object(fixture)=json::parse(include_str!("fixtures/keycloak-http.json")).unwrap() else {panic!();};
    let keys=directory.join("application-jwks.json");
    fs::write(&keys,json::encode(&fixture["jwks"])).unwrap();
    command.env("KEYCLOAK_ISSUER","https://keycloak.example/realms/test")
        .env("KEYCLOAK_REALM","test").env("KEYCLOAK_AUDIENCE","test-api")
        .env("CODETETHER_JWKS_FILE",keys).env("CODETETHER_JWKS_VALID_UNTIL","4102444800")
        .env("CODETETHER_POLICY_DATA_FILE",PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies/data.json"))
        .env("OPA_ADDR","127.0.0.1:1");
}

#[test]
#[ignore = "requires Docker, local postgres:16-alpine image and OPA; executable cron startup"]
fn executable_cron_uses_live_signed_service_identity() {
    exercise_executable_service("cron");
}

#[test]
#[ignore = "requires Docker, local postgres:16-alpine image, Redis and OPA; executable health startup"]
fn executable_health_publishes_and_dispatches_under_live_identity() {
    exercise_executable_service("health");
}

#[test]
#[ignore = "requires Docker, local postgres:16-alpine image and OPA; executable recovery startup"]
fn executable_recovery_rechecks_live_identity_before_mutation() {
    exercise_executable_service("recovery");
}

#[test]
#[ignore = "requires Docker, local postgres:16-alpine image and OPA; executable loop startup"]
fn executable_loops_recheck_live_identity_before_dispatch() {
    exercise_executable_service("loops");
}

#[test]
#[ignore = "requires Docker, local postgres:16-alpine image and OPA; executable cronjob startup"]
fn executable_cronjobs_use_live_signed_service_identity() {
    exercise_executable_service("cronjobs");
}

#[test]
#[ignore = "requires Docker, local postgres:16-alpine image and OPA; executable cluster reconciliation"]
fn executable_cron_reconciliation_uses_live_identity() { exercise_executable_service("reconcile"); }

#[test]
#[ignore = "requires Docker, PostgreSQL and OPA"]
fn executable_funnel_snapshots_use_live_identity() { exercise_executable_service("funnel"); }

#[test]
#[ignore = "requires Docker, PostgreSQL and OPA"]
fn executable_billing_uses_live_identity() { exercise_executable_service("billing"); }

fn exercise_executable_service(mode: &str) {
    let billing=mode=="billing";
    let funnel=mode=="funnel";
    let reconcile=mode=="reconcile";
    let cronjobs=mode=="cronjobs";
    let health=mode=="health";
    let recovery=mode=="recovery";
    let loops=mode=="loops";
    use codetether_api::{
        identity::keycloak_verify::TrustedIssuer,
        json::{self, Object, Value},
        policy::{Opa, Rule, access::IdentityVerifier},
        postgres::{keycloak_auth::KeycloakAuthentication, keycloak_service::ServiceIdentity, usage},
    };
    use std::{io::BufRead, net::TcpListener, sync::{Arc, mpsc}};
    struct Process(std::process::Child);
    impl Drop for Process { fn drop(&mut self) { let _=self.0.kill(); let _=self.0.wait(); } }
    let db=Database::start_transport(true);
    let config=usage::Config { endpoint:db.endpoint(), password:None, user:"postgres".into(), database:"postgres".into(), timeout:Duration::from_secs(5) };
    codetether_api::migrations::run(codetether_api::postgres::migrations::Database::from_config(&config).unwrap(), &codetether_api::migrations::bundled()).unwrap();
    let mut setup=db.connect();
    setup.batch(r#"INSERT INTO tenants(id,realm_name) VALUES ('cron-tenant','test');
        INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('cron-space','Cron','/cron','cron-tenant');
        INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action,cooldown_seconds)
        VALUES ('cron-startup','cron-tenant','Startup','cron','{"cron_expression":"0 0 1 1 *"}','{"codebase_id":"cron-space","prompt":"Execute scheduled work"}',0);"#).unwrap();
    if billing {
        setup.batch(r#"INSERT INTO users(id,email,password_hash,tenant_id,status) VALUES ('startup-checkout','startup@example.invalid','unused','cron-tenant','active');
        INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ('evt_startup','checkout.session.completed','{"id":"evt_startup","type":"checkout.session.completed","data":{"object":{"mode":"subscription","client_reference_id":"startup-checkout","customer":"cus_startup","subscription":"sub_startup"}}}',now(),1700000000)"#).unwrap();
    }
    if health {
        setup.batch(r#"INSERT INTO health_checks(id,tenant_id,name,check_type,check_config)
            VALUES ('startup-check','cron-tenant','Queue','task_queue','{"max_pending":0}');
            INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('seed','cron-tenant','Pending','Pending','pending');
            INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action)
            VALUES ('health-startup','cron-tenant','Health startup','threshold','{"health_check_id":"startup-check","condition":"status == ''degraded''"}','{"codebase_id":"cron-space","prompt":"Investigate queue health"}');"#).unwrap();
    }
    if recovery {
        setup.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('expired-startup','cron-tenant','Expired','Expired','running'); INSERT INTO task_runs(id,task_id,tenant_id,status,started_at,task_timeout_seconds) VALUES ('expired-startup-run','expired-startup','cron-tenant','running','2000-01-01',60); INSERT INTO perpetual_loops(id,tenant_id,persona_slug,status,iterations_today_reset_at,cost_today_reset_at) VALUES ('recovery-loop','cron-tenant','test','budget_exhausted','2000-01-01','2000-01-01'); INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,started_at) VALUES ('recovery-orphan','recovery-loop',1,'2000-01-01');").unwrap();
    }
    let Value::Object(fixture)=json::parse(include_str!("fixtures/keycloak-cron.json")).unwrap() else {panic!()};
    let Value::Object(tokens)=&fixture["tokens"] else {panic!()};
    let token=|name:&str| { let Value::String(token)=&tokens[name] else {panic!()}; token.as_str() };
    if loops {
        setup.batch("INSERT INTO perpetual_loops(id,tenant_id,workspace_id,persona_slug,max_iterations_per_day) VALUES ('startup-loop','cron-tenant','cron-space','test',1);").unwrap();
    }
    if cronjobs || reconcile {
        setup.batch(r#"UPDATE tenants SET billing_model='subscription' WHERE id='cron-tenant';
            INSERT INTO cronjobs(id,tenant_id,name,cron_expression,task_template) VALUES
            ('99999999-9999-4999-8999-999999999999','cron-tenant','Startup','0 0 1 1 *','{"codebase_id":"cron-space","prompt":"Scheduled work"}');"#).unwrap();
    }
    let token_path=db.dir.join("service-token");
    let rotate=|name:&str| {
        let replacement=db.dir.join("service-token-new");
        fs::write(&replacement,format!("{}\n",token(name))).unwrap();
        fs::rename(replacement,&token_path).unwrap();
    };
    rotate("valid");
    let auth=Arc::new(KeycloakAuthentication::new(TrustedIssuer::new(
        "https://keycloak.example/realms/test".into(),"test".into(),["test-api".into()].into(),json::encode(&fixture["jwks"]),4102444800,
    ).unwrap(),config));
    let identity=ServiceIdentity::new(auth.clone(),token_path.clone()).unwrap();
    assert_eq!(identity.verify().unwrap()["tenant_id"],Value::String("cron-tenant".into()));
    rotate("viewer");
    assert_eq!(identity.verify().unwrap()["roles"],Value::Array(vec![Value::String("viewer".into())]));
    for name in ["foreign","expired"] { rotate(name); assert!(identity.verify().is_err()); }
    fs::write(&token_path,"x".repeat(65538)).unwrap();
    assert!(identity.verify().is_err());
    fs::remove_file(&token_path).unwrap();
    assert!(identity.verify().is_err());
    assert!(ServiceIdentity::new(auth,"relative-token".into()).is_err());
    rotate("valid");
    setup.query("UPDATE tenants SET realm_name='detached' WHERE id='cron-tenant'",&[]).unwrap();
    assert!(identity.verify().is_err());
    setup.query("UPDATE tenants SET realm_name='test' WHERE id='cron-tenant'",&[]).unwrap();
    assert!(identity.verify().is_ok());

    let listener=TcpListener::bind("127.0.0.1:0").unwrap();
    let address=listener.local_addr().unwrap(); drop(listener);
    let mut policy=Process(Command::new("opa").args(["run","--server","--addr",&address.to_string(),"--log-level","error"])
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies"))
        .stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let opa=Opa::new(address).unwrap();
    let deadline=Instant::now()+Duration::from_secs(5);
    while opa.evaluate(Rule::Access,&Object::new()).is_err() {
        assert!(policy.0.try_wait().unwrap().is_none()); assert!(Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut command=Command::new(env!("CARGO_BIN_EXE_codetether-api"));
    configure_application(&mut command,&db.dir);
    fs::write(db.dir.join("application-jwks.json"),json::encode(&fixture["jwks"])).unwrap();
    command.args(["--listen","127.0.0.1:0"])
        .env("DATABASE_URL",format!("postgresql://postgres@{}/postgres",db.tcp.unwrap()))
        .env("OPA_ADDR",address.to_string()).env("CODETETHER_CRON_WORKSPACES","cron-space")
        .env("CODETETHER_SERVICE_TOKEN_FILE",&token_path).stderr(Stdio::piped());
    if loops {
        command.env_remove("CODETETHER_CRON_WORKSPACES").env("CODETETHER_LOOP_WORKSPACES","cron-space");
    }
    if cronjobs {
        command.env_remove("CODETETHER_CRON_WORKSPACES").env("CODETETHER_CRONJOB_WORKSPACES","cron-space").env("CRON_DRIVER","app");
    }
    struct Gateway { stop:Arc<std::sync::atomic::AtomicBool>, thread:Option<std::thread::JoinHandle<()>> }
    impl Drop for Gateway {fn drop(&mut self){self.stop.store(true,std::sync::atomic::Ordering::SeqCst);if let Some(t)=self.thread.take(){t.join().unwrap();}}}
    let mut gateway=None;
    let writes=Arc::new(std::sync::atomic::AtomicUsize::new(0));
    if reconcile {
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();let gateway_address=listener.local_addr().unwrap();
        let stop=Arc::new(std::sync::atomic::AtomicBool::new(false));let shutdown=stop.clone();let count=writes.clone();
        let thread=std::thread::spawn(move || {
            codetether_api::http::serve(listener,Default::default(),shutdown,move |request| {
                assert_eq!(request.headers.iter().find(|h|h.name.eq_ignore_ascii_case("authorization")).map(|h|h.value.as_slice()),Some(b"Bearer synthetic-gateway".as_slice()));
                let status=match request.method.as_str(){
                    "GET" if request.path()=="/api/v1/namespaces/default"=>200,
                    "GET"=>404,
                    "POST"=>{assert_eq!(request.path(),"/apis/batch/v1/namespaces/default/cronjobs");count.fetch_add(1,std::sync::atomic::Ordering::SeqCst);201},
                    _=>panic!("unexpected gateway method"),
                };
                codetether_api::http::Response::json(status,&Value::Object(Object::new()))
            }).unwrap();
        });
        gateway=Some(Gateway{stop,thread:Some(thread)});
        command.env_remove("CODETETHER_CRON_WORKSPACES").env("CODETETHER_CRON_RECONCILE_ENABLED","true")
            .env("CRON_DRIVER","knative").env("KNATIVE_ENABLED","true")
            .env("CODETETHER_KUBE_GATEWAY_ADDR",gateway_address.to_string()).env("CODETETHER_KUBE_GATEWAY_NAMESPACES","default")
            .env("CODETETHER_KUBE_GATEWAY_TOKEN","synthetic-gateway").env("CRON_INTERNAL_TOKEN","synthetic-trigger")
            .env("CRON_TRIGGER_BASE_URL","http://127.0.0.1:8000");
    }
    if billing {
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();let gateway_address=listener.local_addr().unwrap();
        let stop=Arc::new(std::sync::atomic::AtomicBool::new(false));let shutdown=stop.clone();let count=writes.clone();
        let thread=std::thread::spawn(move||{
            codetether_api::http::serve(listener,Default::default(),shutdown,move|request|{
                assert_eq!(request.header_values("authorization").next(),Some(b"Bearer synthetic-gateway".as_slice()));
                if request.method=="POST" {
                    assert_eq!(request.path(),"/api/google/conversions");
                    let Value::Object(body)=json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()else{panic!()};
                    assert_eq!(body.get("email"),Some(&Value::String("startup@example.invalid".into())));
                    count.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
                    return codetether_api::http::Response::json(200,&json::parse(r#"{"success":true,"conversionsUploaded":1}"#).unwrap());
                }
                assert_eq!(request.method,"GET");assert_eq!(request.path(),"/v1/subscriptions/sub_startup");
                count.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
                codetether_api::http::Response::json(200,&json::parse(r#"{"id":"sub_startup","object":"subscription","customer":"cus_startup","status":"active","items":{"data":[{"price":{"id":"price_pro_monthly"},"current_period_start":100,"current_period_end":200}]}}"#).unwrap())
            }).unwrap();
        });
        gateway=Some(Gateway{stop,thread:Some(thread)});
        command.env_remove("CODETETHER_CRON_WORKSPACES").env("CODETETHER_BILLING_WORKER_ENABLED","true")
            .env("CODETETHER_STRIPE_GATEWAY_ADDR",gateway_address.to_string()).env("CODETETHER_STRIPE_GATEWAY_TOKEN","synthetic-gateway")
            .env("CODETETHER_MARKETING_GATEWAY_ADDR",gateway_address.to_string()).env("CODETETHER_MARKETING_GATEWAY_TOKEN","synthetic-gateway")
            .env("CODETETHER_BILLING_INTERVAL_SECONDS","3").env("CODETETHER_BILLING_INITIAL_DELAY_SECONDS","0");
    }
    if funnel {
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();let gateway_address=listener.local_addr().unwrap();
        let stop=Arc::new(std::sync::atomic::AtomicBool::new(false));let shutdown=stop.clone();let count=writes.clone();
        let thread=std::thread::spawn(move || {
            codetether_api::http::serve(listener,Default::default(),shutdown,move |request| {
                assert_eq!(request.method,"GET");assert_eq!(request.path(),"/api/optimization/report");
                assert_eq!(request.headers.iter().find(|h|h.name.eq_ignore_ascii_case("authorization")).map(|h|h.value.as_slice()),Some(b"Bearer synthetic-gateway".as_slice()));
                count.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
                codetether_api::http::Response::json(200,&json::parse(r#"{"funnelBrain":{"allVariants":[]},"adBrain":{"roas":2}}"#).unwrap())
            }).unwrap();
        });
        gateway=Some(Gateway{stop,thread:Some(thread)});
        command.env_remove("CODETETHER_CRON_WORKSPACES").env("CODETETHER_FUNNEL_SNAPSHOTS_ENABLED","true")
            .env("CODETETHER_MARKETING_GATEWAY_ADDR",gateway_address.to_string()).env("CODETETHER_MARKETING_GATEWAY_TOKEN","synthetic-gateway")
            .env("FUNNEL_PERSIST_INTERVAL_SECONDS","3").env("CODETETHER_FUNNEL_INITIAL_DELAY_SECONDS","0");
    }
    let mut redis_process=None;
    let mut subscription=None;
    if recovery {
        command.env_remove("CODETETHER_CRON_WORKSPACES").env("CODETETHER_RECOVERY_ENABLED","true");
    }
    if health {
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let address=listener.local_addr().unwrap(); drop(listener);
        let mut redis=Process(Command::new("redis-server").args([
            "--bind","127.0.0.1","--port",&address.port().to_string(),"--save","","--appendonly","no",
            "--requirepass","synthetic-health-secret",
        ]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
        let client=codetether_api::redis::Client::new(codetether_api::redis::Endpoint::Tcp(address)).unwrap()
            .credentials(None,"synthetic-health-secret".into());
        let deadline=Instant::now()+Duration::from_secs(5);
        while client.ping().is_err() {
            assert!(redis.0.try_wait().unwrap().is_none()); assert!(Instant::now()<deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        subscription=Some(codetether_api::broker::Broker::new(client).subscribe_all().unwrap());
        redis_process=Some(redis);
        command.env_remove("CODETETHER_CRON_WORKSPACES").env("CODETETHER_HEALTH_WORKSPACES","cron-space")
            .env("CODETETHER_REDIS_ADDR",address.to_string()).env_remove("REDIS_USERNAME")
            .env("REDIS_PASSWORD","synthetic-health-secret");
    }
    let mut server=Process(command.spawn().unwrap());
    let logs=server.0.stderr.take().unwrap();
    let (send,receive)=mpsc::channel();
    let reader=std::thread::spawn(move || {for line in std::io::BufReader::new(logs).lines() {if send.send(line.unwrap()).is_err(){break;}}});
    assert!(receive.recv_timeout(Duration::from_secs(10)).unwrap().starts_with("Database migrations complete:"));
    let started=receive.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(started.starts_with(if billing {"Started authorized billing inbox worker"} else if funnel {"Started authorized funnel snapshot poller"} else if reconcile {"Started authorized cron reconciliation poller"} else if health {"Started authorized health and rule poller"} else if recovery {"Started authorized tenant recovery poller"} else if loops {"Started 1 authorized loop"} else {"Started 1 authorized cron"}),"{started}");
    assert!(receive.recv_timeout(Duration::from_secs(10)).unwrap().starts_with("Rust API listening"));
    let deadline=Instant::now()+Duration::from_secs(10);
    loop {
        let rows=setup.query(if billing {"SELECT count(*)::text FROM stripe_webhook_inbox WHERE event_id='evt_startup' AND status='completed' AND EXISTS(SELECT 1 FROM conversion_events WHERE google_forwarded)"} else if funnel {"SELECT count(*)::text FROM funnel_state_snapshots"} else if reconcile {"SELECT count(*)::text FROM cronjobs WHERE tenant_id='cron-tenant' AND scheduler_last_synced_at IS NOT NULL"} else if recovery {"SELECT count(*)::text FROM tasks WHERE id='expired-startup' AND status='failed'"} else {"SELECT count(*)::text FROM tasks WHERE tenant_id='cron-tenant'"},&[]).unwrap().rows;
        if rows[0][0].as_deref()==Some(if health {"2"} else {"1"}) {break;}
        assert!(Instant::now()<deadline,"{rows:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    if recovery {
        assert_eq!(setup.query("SELECT (completed_at IS NOT NULL)::text FROM perpetual_loop_iterations WHERE id='recovery-orphan'",&[]).unwrap().rows[0][0].as_deref(),Some("true"));
        assert_eq!(setup.query("SELECT (iterations_today_reset_at > '2000-01-01')::text FROM perpetual_loops WHERE id='recovery-loop'",&[]).unwrap().rows[0][0].as_deref(),Some("true"));
    }
    if let Some(subscription)=&mut subscription {
        let event=subscription.receive(Duration::from_secs(5)).unwrap().unwrap();
        assert_eq!(event.kind,"health.check.degraded");
        let Value::Object(data)=event.data else {panic!()};
        assert_eq!(data["tenant_id"],Value::String("cron-tenant".into()));
        assert_eq!(data["health_check_id"],Value::String("startup-check".into()));
        assert_eq!(setup.query("SELECT last_status FROM health_checks WHERE id='startup-check'",&[]).unwrap().rows[0][0].as_deref(),Some("degraded"));
        assert_eq!(setup.query("SELECT count(*)::text FROM tasks WHERE metadata->>'rule_id'='health-startup'",&[]).unwrap().rows[0][0].as_deref(),Some("1"));
    }
    if loops {
        assert_eq!(setup.query("SELECT count(*)::text FROM perpetual_loop_iterations WHERE loop_id='startup-loop' AND task_id IS NOT NULL",&[]).unwrap().rows[0][0].as_deref(),Some("1"));
    }
    if cronjobs {
        assert_eq!(setup.query("SELECT count(*)::text FROM cronjob_runs WHERE tenant_id='cron-tenant'",&[]).unwrap().rows[0][0].as_deref(),Some("1"));
        setup.batch("UPDATE cronjobs SET next_run_at='2000-01-01' WHERE tenant_id='cron-tenant';").unwrap();
    }
    rotate("expired");
    if loops {
        setup.batch("INSERT INTO perpetual_loops(id,tenant_id,workspace_id,persona_slug,max_iterations_per_day) VALUES ('blocked-loop','cron-tenant','cron-space','test',1);").unwrap();
    }
    if recovery {
        setup.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('blocked-recovery','cron-tenant','Blocked','Blocked','running'); INSERT INTO task_runs(id,task_id,tenant_id,status,started_at,task_timeout_seconds) VALUES ('blocked-recovery-run','blocked-recovery','cron-tenant','running','2000-01-01',60);").unwrap();
    }
    assert_eq!(receive.recv_timeout(Duration::from_secs(40)).unwrap(),if billing {"Billing inbox worker halted: Forbidden"} else if funnel {"Funnel snapshot worker halted: Forbidden"} else if reconcile {"Cron reconciliation worker halted: Forbidden"} else if health {"Health background worker halted: Forbidden"} else if recovery {"Recovery background worker halted: authorization unavailable or denied"} else if loops {"Loop background worker halted: Forbidden"} else if cronjobs {"Cronjob background worker halted: Forbidden"} else {"Cron background worker halted: Forbidden"});
    assert_eq!(setup.query("SELECT count(*)::text FROM tasks WHERE tenant_id='cron-tenant'",&[]).unwrap().rows[0][0].as_deref(),Some(if reconcile || funnel || billing {"0"} else if health || recovery {"2"} else {"1"}));
    if recovery {
        assert_eq!(setup.query("SELECT status FROM tasks WHERE id='blocked-recovery'",&[]).unwrap().rows[0][0].as_deref(),Some("running"));
    }
    if loops {
        assert_eq!(setup.query("SELECT count(*)::text FROM perpetual_loop_iterations WHERE loop_id='blocked-loop'",&[]).unwrap().rows[0][0].as_deref(),Some("0"));
    }
    drop(server); reader.join().unwrap();
    // Invalid credentials fail startup rather than opening a listener.
    let output=command.output().unwrap();
    assert!(!output.status.success());
    let error=String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("background service credential verification failed"));
    assert!(!error.contains("Rust API listening"));
    assert!(!error.contains(token("expired")));
    rotate("viewer");
    let output=command.output().unwrap();
    assert!(!output.status.success());
    let error=String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(if billing {"background billing startup failed"} else if funnel {"background snapshot startup failed"} else if reconcile {"background cron reconciliation startup failed"} else if health {"background health startup failed"} else if recovery {"background recovery startup failed"} else if loops {"background loop startup failed"} else if cronjobs {"background cronjob startup failed"} else {"background cron startup failed"}));
    assert!(!error.contains("Rust API listening"));
    assert!(!error.contains(token("viewer")));
    if funnel {
        rotate("valid");
        for value in ["0","86401","invalid"] {
            let output=command.env("FUNNEL_PERSIST_INTERVAL_SECONDS",value).output().unwrap();
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("FUNNEL_PERSIST_INTERVAL_SECONDS"));
        }
        command.env("FUNNEL_PERSIST_INTERVAL_SECONDS","3").env("CODETETHER_MARKETING_GATEWAY_ADDR","192.0.2.1:8080");
        let output=command.output().unwrap();assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("marketing gateway must be loopback"));
    }
    if billing {
        assert_eq!(setup.query("SELECT tier_id,stripe_customer_id FROM users WHERE id='startup-checkout'",&[]).unwrap().rows[0],vec![Some("pro".into()),Some("cus_startup".into())]);
        rotate("valid");
        for (key,values,restore) in [("CODETETHER_BILLING_INTERVAL_SECONDS",["0","86401","invalid"],"3"),("CODETETHER_BILLING_BATCH_SIZE",["0","101","invalid"],"25")] {
            for value in values {let output=command.env(key,value).output().unwrap();assert!(!output.status.success());assert!(String::from_utf8_lossy(&output.stderr).contains(key));}
            command.env(key,restore);
        }
        let output=command.env("CODETETHER_STRIPE_GATEWAY_ADDR","192.0.2.1:8080").output().unwrap();
        assert!(!output.status.success());assert!(String::from_utf8_lossy(&output.stderr).contains("CODETETHER_STRIPE_GATEWAY_ADDR must be loopback"));
    }
    if reconcile || funnel || billing {assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst),if billing {2} else {1});}
    drop(gateway);
    drop(redis_process);
    if health {
        rotate("valid");
        let output=command.output().unwrap();
        assert!(!output.status.success());
        let error=String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("health event Redis connection failed"));
        assert!(!error.contains("Rust API listening"));
        assert!(!error.contains("synthetic-health-secret"));
    }
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; deferred commit failures"]
fn recovery_stops_after_each_uncertain_commit() {
    use codetether_api::postgres::{timeout_worker::Worker, usage};
    let db=Database::start();
    let config=usage::Config { endpoint:db.endpoint(), password:None, user:"postgres".into(), database:"postgres".into(), timeout:Duration::from_secs(5) };
    codetether_api::migrations::run(codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),&codetether_api::migrations::bundled()).unwrap();
    let mut setup=db.connect();
    for (phase, table, condition) in [
        ("daily_reset", "perpetual_loops", "NEW.iterations_today_reset_at IS DISTINCT FROM OLD.iterations_today_reset_at"),
        ("orphan_recovery", "perpetual_loop_iterations", "NEW.id='orphan'"),
        ("completion_reconciliation", "perpetual_loop_iterations", "NEW.id='feedback'"),
        ("execution_timeout", "tasks", "NEW.id='overdue' AND NEW.status='failed'"),
        ("timeout_feedback", "perpetual_loop_iterations", "NEW.id='feedback'"),
    ] {
        setup.batch(r#"INSERT INTO tenants(id,realm_name) VALUES ('uncertain','uncertain');
            INSERT INTO perpetual_loops(id,tenant_id,persona_slug,iterations_today_reset_at,cost_today_reset_at) VALUES ('loop','uncertain','test','2000-01-01','2000-01-01');
            INSERT INTO tasks(id,tenant_id,title,prompt,status,metadata) VALUES
              ('feedback-task','uncertain','Feedback','Feedback','completed','{"perpetual_loop_id":"loop"}'),
              ('zz-next-feedback','uncertain','Next','Next','completed','{"perpetual_loop_id":"loop"}'),
              ('overdue','uncertain','Overdue','Overdue','running','{}');
            INSERT INTO task_runs(id,task_id,tenant_id,status,started_at,task_timeout_seconds) VALUES ('overdue-run','overdue','uncertain','running','2000-01-01',60);
            INSERT INTO perpetual_loop_iterations(id,loop_id,iteration_number,started_at,task_id) VALUES
              ('orphan','loop',1,'2000-01-01',NULL), ('feedback','loop',2,'2000-01-01','feedback-task'),
              ('next-feedback','loop',3,'2000-01-01','zz-next-feedback');"#).unwrap();
        if phase=="timeout_feedback" {
            setup.batch("UPDATE tasks SET status='running' WHERE id='feedback-task'; INSERT INTO task_runs(id,task_id,tenant_id,status,started_at,task_timeout_seconds) VALUES ('feedback-run','feedback-task','uncertain','running','2000-01-01',60);").unwrap();
        }
        setup.batch(&format!("CREATE FUNCTION reject_phase() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF {condition} THEN RAISE EXCEPTION 'synthetic commit failure'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_phase AFTER UPDATE ON {table} DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_phase();")).unwrap();
        let mut worker=Worker::start(config.clone(),"uncertain".into(),Duration::from_millis(20),100,|_: &codetether_api::execution::AgentTask|Ok::<(),()>(())).unwrap();
        let deadline=Instant::now()+Duration::from_secs(10);
        while !worker.is_finished() {
            assert!(Instant::now()<deadline,"phase {phase}");
            std::thread::sleep(Duration::from_millis(10));
        }
        worker.shutdown().unwrap();
        let status=worker.status().unwrap();
        assert!(status.halted_unknown_commit,"phase {phase}: {status:?}");
        assert_eq!(status.uncertain_phase,Some(phase));
        assert_eq!(status.sweeps,1);
        let overdue=setup.query("SELECT status FROM tasks WHERE id='overdue'",&[]).unwrap();
        assert_eq!(overdue.rows[0][0].as_deref(),Some(if phase=="timeout_feedback" {"failed"} else {"running"}));
        let feedback=setup.query("SELECT (completed_at IS NULL)::text FROM perpetual_loop_iterations WHERE id='feedback'",&[]).unwrap();
        assert_eq!(feedback.rows[0][0].as_deref(),Some(if phase=="execution_timeout" {"false"} else {"true"}));
        let next=setup.query("SELECT (completed_at IS NULL)::text FROM perpetual_loop_iterations WHERE id='next-feedback'",&[]).unwrap();
        assert_eq!(next.rows[0][0].as_deref(),Some(if matches!(phase,"execution_timeout"|"timeout_feedback") {"false"} else {"true"}));
        let orphan=setup.query("SELECT (completed_at IS NULL)::text FROM perpetual_loop_iterations WHERE id='orphan'",&[]).unwrap();
        assert_eq!(orphan.rows[0][0].as_deref(),Some(if matches!(phase,"daily_reset"|"orphan_recovery") {"true"} else {"false"}));
        setup.batch(&format!("DROP TRIGGER reject_phase ON {table}; DROP FUNCTION reject_phase(); DELETE FROM perpetual_loop_iterations; DELETE FROM task_runs; DELETE FROM tasks; DELETE FROM perpetual_loops; DELETE FROM tenants;")).unwrap();
    }
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; signed workload HTTP authentication"]
fn executable_spiffe_resolves_durable_authority_and_worker_ownership() {
    use codetether_api::{
        conversations::worker_sync::IdentityVerifier as WorkerVerifier,
        http::{Header,Request,client::LocalClient},
        identity::spiffe::TrustedBundle,
        json::{self,Value},
        policy::access::IdentityVerifier,
        postgres::{conversation_runtime::Authenticate,spiffe_auth::SpiffeAuthentication,usage},
    };
    use std::io::BufRead;
    let db=Database::start_transport(true);
    let config=usage::Config{endpoint:db.endpoint(),password:None,user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    codetether_api::migrations::run(codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),&codetether_api::migrations::bundled()).unwrap();
    let Value::Object(fixture)=json::parse(include_str!("fixtures/spiffe-http.json")).unwrap() else {panic!()};
    let Value::String(subject)=&fixture["subject"] else {panic!()};
    let Value::Object(tokens)=&fixture["tokens"] else {panic!()};
    let token=|name:&str| {let Value::String(s)=&tokens[name] else {panic!()};s.as_str()};
    let request=|name:&str|Request {method:"GET".into(),target:"/v1/tenants/me".into(),headers:vec![Header{name:"authorization".into(),value:format!("Bearer {}",token(name)).into_bytes()},Header{name:"x-worker-id".into(),value:b"forged-worker".to_vec()}],trailers:vec![],body:vec![]};
    let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let deadline=(now+300) as i64;
    let auth=SpiffeAuthentication::new(TrustedBundle::new("example.org","a2a-server",None,&json::encode(&fixture["bundle"]),deadline).unwrap(),config);
    let mut setup=db.connect();
    setup.batch("INSERT INTO tenants(id,realm_name) VALUES ('bound-tenant','test'),('foreign','foreign');").unwrap();
    assert!(auth.authenticate(&request("valid")).is_err());
    setup.query("INSERT INTO agent_identity_bindings(provisioning_id,persona_id,spiffe_id,keycloak_subject,keycloak_realm,tenant_id,roles,groups,policy_binding_id,policy_revision,provenance_id) VALUES ('provision','persona',$1,'keycloak-sub','test','bound-tenant',ARRAY['viewer'],ARRAY[]::text[],'policy','rev','provenance')",&[Some(subject)]).unwrap();
    let identity=auth.authenticate(&request("valid")).unwrap();
    assert!(identity.verify_worker().is_err());
    setup.query("INSERT INTO workers(worker_id,name,tenant_id,status,spiffe_id) VALUES ('bound-worker','build','bound-tenant','active',$1),('foreign-worker','other','foreign','active',$1)",&[Some(subject)]).unwrap();
    let identity=auth.authenticate(&request("valid")).unwrap();
    assert_eq!(identity.verify_worker().unwrap().id,"bound-worker");
    assert_eq!(identity.verify_worker().unwrap().tenant,"bound-tenant");
    assert_eq!(identity.verify_worker_stream().unwrap().expires_at.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),deadline as u64);
    let context=identity.verify().unwrap();
    assert_eq!(context["tenant_id"],Value::String("bound-tenant".into()));
    assert_eq!(context["roles"],Value::Array(vec![Value::String("viewer".into())]));
    assert_eq!(context["keycloak_sub"],Value::String("keycloak-sub".into()));
    setup.query("INSERT INTO workers(worker_id,name,tenant_id,status,spiffe_id) VALUES ('ambiguous','duplicate','bound-tenant','active',$1)",&[Some(subject)]).unwrap();
    assert!(auth.authenticate(&request("valid")).is_err());
    setup.query("DELETE FROM workers WHERE worker_id='ambiguous'",&[]).unwrap();
    assert!(auth.authenticate(&request("expired")).is_err());
    let mut duplicate=request("valid"); duplicate.headers.push(duplicate.headers[0].clone());
    assert!(auth.authenticate(&duplicate).is_err());
    setup.batch("INSERT INTO workspaces(id,name,path,tenant_id,worker_id) VALUES ('bound-space','Space','/space','bound-tenant','bound-worker'); INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,status) VALUES ('bound-task','bound-tenant','bound-space','Task','Prompt','pending'),('foreign-task','foreign',NULL,'Task','Prompt','pending');").unwrap();
    let mut command=Command::new(env!("CARGO_BIN_EXE_codetether-api"));
    configure_application(&mut command,&db.dir);
    let bundle_path=db.dir.join("spiffe-bundle.json"); fs::write(&bundle_path,json::encode(&fixture["bundle"])).unwrap();
    command.args(["--listen","127.0.0.1:0"]).env("DATABASE_URL",format!("postgresql://postgres@{}/postgres",db.tcp.unwrap()))
        .env("SPIFFE_BUNDLE_FILE",&bundle_path).env("SPIFFE_BUNDLE_VALID_UNTIL",deadline.to_string())
        .env("SPIFFE_TRUST_DOMAIN","example.org").env("SPIFFE_AUDIENCE","a2a-server").env_remove("SPIFFE_ISSUER")
        .stderr(Stdio::piped());
    struct Process(std::process::Child);
    impl Drop for Process {fn drop(&mut self){let _=self.0.kill();let _=self.0.wait();}}
    let mut server=Process(command.spawn().unwrap());
    let mut logs=std::io::BufReader::new(server.0.stderr.take().unwrap());let mut line=String::new();
    logs.read_line(&mut line).unwrap();assert!(line.starts_with("Database migrations complete:"),"{line}");
    line.clear();logs.read_line(&mut line).unwrap();
    let address=line.strip_prefix("Rust API listening on http://").unwrap().split(';').next().unwrap().parse().unwrap();
    let client=LocalClient::new(address,Duration::from_secs(5)).unwrap().with_bearer(token("valid")).unwrap();
    assert_eq!(client.get_json("/v1/tenants/me").unwrap().status,200);
    // Replace the bundle atomically while this same executable stays running.
    let rotate=|contents:&str| {let next=db.dir.join("next-bundle.json");fs::write(&next,contents).unwrap();fs::rename(next,&bundle_path).unwrap();};
    let Value::Object(other)=json::parse(include_str!("fixtures/spiffe-rs256.json")).unwrap() else {panic!()};
    rotate(&json::encode(&other["bundle"]));
    assert_eq!(client.get_json("/v1/tenants/me").unwrap().status,401);
    rotate("{");
    assert_eq!(client.get_json("/v1/tenants/me").unwrap().status,503);
    fs::remove_file(&bundle_path).unwrap();
    assert_eq!(client.get_json("/v1/tenants/me").unwrap().status,503);
    rotate(&json::encode(&fixture["bundle"]));
    assert_eq!(client.get_json("/v1/tenants/me").unwrap().status,200);
    assert_eq!(client.post_json("/v1/worker/tasks/claim",br#"{"task_id":"bound-task","worker_id":"foreign-worker"}"#).unwrap().status,403);
    assert_eq!(client.post_json("/v1/worker/tasks/claim",br#"{"task_id":"foreign-task"}"#).unwrap().status,403);
    let claimed=client.post_json("/v1/worker/tasks/claim",br#"{"task_id":"bound-task"}"#).unwrap();
    assert_eq!(claimed.status,200,"{}",String::from_utf8_lossy(&claimed.body));
    assert_eq!(setup.query("SELECT worker_id FROM tasks WHERE id='bound-task'",&[]).unwrap().rows[0][0].as_deref(),Some("bound-worker"));
    let Value::Object(receipt) = json::parse(std::str::from_utf8(&claimed.body).unwrap()).unwrap() else { panic!("claim receipt") };
    let run = json::encode(&receipt["run_id"]);
    let output = format!(r#"{{"worker_id":"bound-worker","run_id":{run},"output":"live narration","event":{{"type":"tool.call"}}}}"#);
    let written = client.post_json("/v1/agent/tasks/bound-task/output",output.as_bytes()).unwrap();
    assert_eq!(written.status,200,"{}",String::from_utf8_lossy(&written.body));
    assert_eq!(setup.query("SELECT output,event->>'type' FROM task_output_chunks WHERE task_id='bound-task'",&[]).unwrap().rows,vec![vec![Some("live narration".into()),Some("tool.call".into())]]);

    let heartbeat = format!(r#"{{"task_id":"bound-task","run_id":{run},"checkpoint_seq":1,"checkpoint":{{"elapsed_secs":1}},"lease_extension_seconds":600}}"#);
    let renewed = client.post_json("/v1/worker/tasks/heartbeat-extended",heartbeat.as_bytes()).unwrap();
    assert_eq!(renewed.status,200,"{}",String::from_utf8_lossy(&renewed.body));
    assert_eq!(setup.query("SELECT checkpoint_seq::text FROM task_runs WHERE task_id='bound-task'",&[]).unwrap().rows[0][0].as_deref(),Some("1"));
    let release = format!(r#"{{"task_id":"bound-task","run_id":{run},"status":"completed","result":"done"}}"#);
    let released = client.post_json("/v1/worker/tasks/release",release.as_bytes()).unwrap();
    assert_eq!(released.status,200,"{}",String::from_utf8_lossy(&released.body));
    assert_eq!(setup.query("SELECT status FROM tasks WHERE id='bound-task'",&[]).unwrap().rows[0][0].as_deref(),Some("completed"));
    assert_eq!(client.post_json("/v1/agent/tasks/bound-task/output",output.as_bytes()).unwrap().status,409);

    setup.query("UPDATE workers SET status='inactive' WHERE worker_id='bound-worker'",&[]).unwrap();
    assert_eq!(client.post_json("/v1/worker/tasks/claim",br#"{"task_id":"bound-task"}"#).unwrap().status,403);
    setup.query("UPDATE tenants SET realm_name='moved' WHERE id='bound-tenant'",&[]).unwrap();
    assert_eq!(client.get_json("/v1/tenants/me").unwrap().status,403);
    setup.query("UPDATE tenants SET realm_name='test' WHERE id='bound-tenant'",&[]).unwrap();
    setup.query("ALTER TABLE agent_identity_bindings RENAME TO unavailable_bindings",&[]).unwrap();
    assert_eq!(client.get_json("/v1/tenants/me").unwrap().status,503);
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; isolated output storage"]
fn task_output_is_durable_serialized_and_run_fenced() {
    use codetether_api::{conversations::worker_sync::WorkerIdentity,json::{Object,Value},postgres::{usage,task_output::{self,Chunk},execution_claim},timestamp::Timestamp};
    let db=Database::start_transport(true);
    let config=usage::Config{endpoint:db.endpoint(),password:None,user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    codetether_api::migrations::run(codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),&codetether_api::migrations::bundled()).unwrap();
    let mut setup=db.connect();
    setup.batch("INSERT INTO tenants(id,realm_name) VALUES ('output-tenant','output'); INSERT INTO workers(worker_id,name,tenant_id,status) VALUES ('output-worker','Output','output-tenant','active'); INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES ('output-task','output-tenant','Output','Prompt','pending');").unwrap();
    let worker=WorkerIdentity{id:"output-worker".into(),tenant:"output-tenant".into()};
    let now=Timestamp::from_value(&Value::String("2026-01-03T00:00:00Z".into())).unwrap();
    let receipt=execution_claim::claim(&config,&worker,"output-task",600,&now).unwrap();
    let Value::String(run)=&receipt["run_id"] else {panic!()};
    let event=Object::from([("type".into(),Value::String("tool_call".into()))]);
    let append=|run:&str|task_output::append(&config,&worker,"output-task",Chunk{run,output:"hello\nworld",event:Some(&event)},&now);
    assert_eq!(append("stale-run"),Err(execution_claim::Error::Conflict));
    let first=append(run).unwrap();
    assert_eq!(first["cursor"],Value::from(1_i64));
    std::thread::scope(|scope| {
        let handles:Vec<_>=(0..8).map(|_|scope.spawn(||append(run))).collect();
        let mut cursors:Vec<_>=handles.into_iter().map(|h|h.join().unwrap().unwrap()["cursor"].clone()).map(|v|codetether_api::json::encode(&v)).collect();
        cursors.sort();assert_eq!(cursors,vec!["2","3","4","5","6","7","8","9"]);
    });
    assert!(task_output::read(&config,"foreign","output-task",0,|_|panic!("cross-tenant authorization" )).unwrap().is_none());
    assert_eq!(task_output::read(&config,&worker.tenant,"output-task",0,|_|Err(execution_claim::Error::Forbidden)),Err(execution_claim::Error::Forbidden));
    let page=task_output::read(&config,&worker.tenant,"output-task",1,|_|Ok(())).unwrap().unwrap();
    let Value::Array(outputs)=&page["outputs"] else {panic!()};
    assert_eq!(outputs.len(),8); assert_eq!(page["next_cursor"],Value::from(9_i64));
    let Value::Object(output)=&outputs[0] else {panic!()};assert_eq!(output["event"],Value::Object(event.clone()));
    setup.batch("CREATE FUNCTION reject_output() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test'; END $$; CREATE CONSTRAINT TRIGGER reject_output AFTER INSERT ON task_output_chunks DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_output();").unwrap();
    assert_eq!(append(run),Err(execution_claim::Error::OutcomeUnknown));
    setup.batch("DROP TRIGGER reject_output ON task_output_chunks; DROP FUNCTION reject_output();").unwrap();
    assert_eq!(append(run).unwrap()["cursor"],Value::from(10_i64));
    setup.batch("INSERT INTO task_output_chunks(task_id,cursor,worker_id,output,timestamp) SELECT 'output-task',n,'output-worker','page','timestamp' FROM generate_series(11,115) n;").unwrap();
    let page=task_output::read(&config,&worker.tenant,"output-task",0,|_|Ok(())).unwrap().unwrap();
    assert_eq!(page["has_more"],Value::Bool(true));assert_eq!(page["next_cursor"],Value::from(100_i64));
    let page=task_output::read(&config,&worker.tenant,"output-task",100,|_|Ok(())).unwrap().unwrap();
    assert_eq!(page["has_more"],Value::Bool(false));assert_eq!(page["next_cursor"],Value::from(115_i64));
    setup.batch("UPDATE task_runs SET lease_expires_at='2026-01-02' WHERE task_id='output-task';").unwrap();
    assert_eq!(append(run),Err(execution_claim::Error::Conflict));
    setup.batch("UPDATE tasks SET status='completed' WHERE id='output-task';").unwrap();
    assert_eq!(append(run),Err(execution_claim::Error::Conflict));
    let page=task_output::read(&config,&worker.tenant,"output-task",115,|_|Ok(())).unwrap().unwrap();
    assert_eq!(page["status"],Value::String("completed".into()));assert_eq!(page["outputs"],Value::Array(vec![]));
    setup.batch("INSERT INTO task_output_chunks(task_id,cursor,worker_id,output,timestamp) SELECT 'output-task',n,'output-worker',repeat('x',100000),'timestamp' FROM generate_series(116,145) n;").unwrap();
    let page=task_output::read(&config,&worker.tenant,"output-task",115,|_|Ok(())).unwrap().unwrap();
    assert_eq!(page["next_cursor"],Value::from(135_i64));assert_eq!(page["has_more"],Value::Bool(true));
    setup.batch("INSERT INTO task_output_chunks(task_id,cursor,worker_id,output,timestamp) VALUES ('output-task',146,'output-worker',repeat('x',3000000),'timestamp');").unwrap();
    assert_eq!(task_output::read(&config,&worker.tenant,"output-task",145,|_|Ok(())),Err(execution_claim::Error::Unavailable));

}

fn open_output_stream(address: std::net::SocketAddr,path:&str,last:Option<&str>)->std::io::BufReader<std::net::TcpStream> {
    use std::io::BufRead;
    let mut socket=std::net::TcpStream::connect(address).unwrap();socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let last=last.map(|v|format!("Last-Event-ID: {v}\r\n")).unwrap_or_default();
    write!(socket,"GET {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer synthetic-test-credential\r\n{last}\r\n").unwrap();
    let mut reader=std::io::BufReader::new(socket);let mut headers=String::new();
    loop {let mut line=String::new();assert!(reader.read_line(&mut line).unwrap()>0);if line=="\r\n"{break;}headers.push_str(&line);}
    assert!(headers.starts_with("HTTP/1.1 200"),"{headers}");reader
}
fn read_output_frame(reader:&mut impl std::io::BufRead)->String {
    let mut frame=String::new();loop{let mut line=String::new();assert!(reader.read_line(&mut line).unwrap()>0);if line=="\n"{return frame;}frame.push_str(&line);}
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; atomic transcript projection"]
fn output_transcripts_are_atomic_and_tenant_bound() {
    use codetether_api::{conversations::worker_sync::WorkerIdentity,json::{Object,Value},postgres::{usage,task_output::{self,Chunk},execution_claim},timestamp::Timestamp};
    let db=Database::start_transport(true);
    let config=usage::Config{endpoint:db.endpoint(),password:None,user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    codetether_api::migrations::run(codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),&codetether_api::migrations::bundled()).unwrap();
    let mut setup=db.connect();
    setup.batch(r#"INSERT INTO tenants(id,realm_name) VALUES ('t','test'),('foreign','foreign');
        INSERT INTO workers(worker_id,name,tenant_id,status) VALUES ('worker','Output','t','active');
        INSERT INTO workspaces(id,name,path,tenant_id,worker_id) VALUES ('space','Space','/space','t','worker');
        INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,status,metadata) VALUES
        ('task','t','space','Output','Prompt','pending','{"source":"forgejo-webhook","forgejo_agent_task_id":1,"model_ref":"test:model"}');"#).unwrap();
    let worker=WorkerIdentity{id:"worker".into(),tenant:"t".into()};
    let now=Timestamp::from_value(&Value::String("2026-01-03T00:00:00Z".into())).unwrap();
    let receipt=execution_claim::claim(&config,&worker,"task",600,&now).unwrap();
    let Value::String(run)=&receipt["run_id"] else {panic!()};
    let event=Object::from([
        ("type".into(),Value::String("agent.reasoning".into())),
        ("payload".into(),Value::Object(Object::from([("codetether_event_type".into(),Value::String("spoofed".into()))]))),
    ]);
    let append=|text:&str,event:Option<&Object>|task_output::append(&config,&worker,"task",Chunk{run,output:text,event},&now);
    // A late commit failure rolls back output, derived session, task link, and message together.
    setup.batch("CREATE FUNCTION reject_transcript() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'synthetic commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_transcript AFTER INSERT ON session_messages DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_transcript();").unwrap();
    assert_eq!(append("first",None),Err(execution_claim::Error::OutcomeUnknown));
    assert_eq!(setup.query("SELECT (SELECT count(*) FROM task_output_chunks)::text,(SELECT count(*) FROM sessions)::text,(SELECT count(*) FROM session_messages)::text,metadata->>'session_id' FROM tasks WHERE id='task'",&[]).unwrap().rows,vec![vec![Some("0".into()),Some("0".into()),Some("0".into()),None]]);
    setup.batch("DROP TRIGGER reject_transcript ON session_messages; DROP FUNCTION reject_transcript();").unwrap();
    assert_eq!(append(" first\n",Some(&event)).unwrap()["cursor"],Value::from(1_i64));
    assert_eq!(setup.query("SELECT s.tenant_id,s.workspace_id,m.role,m.content,m.model,m.tool_calls->0->>'codetether_event_type',t.metadata->>'session_id' FROM sessions s JOIN session_messages m ON m.session_id=s.id JOIN tasks t ON t.id='task'",&[]).unwrap().rows,vec![vec![Some("t".into()),Some("space".into()),Some("reasoning".into()),Some(" first\n".into()),Some("test:model".into()),Some("agent.reasoning".into()),Some("task-task".into())]]);
    // Event-only chunks must survive; empty keep-alives need no transcript row.
    append("",Some(&event)).unwrap();append("",None).unwrap();
    assert_eq!(setup.query("SELECT count(*)::text FROM session_messages",&[]).unwrap().rows[0][0].as_deref(),Some("2"));
    // Existing session IDs must never give a task access to another tenant.
    setup.batch("INSERT INTO sessions(id,tenant_id) VALUES ('foreign-session','foreign'); UPDATE tasks SET metadata=jsonb_set(metadata,'{session_id}','\"foreign-session\"') WHERE id='task';").unwrap();
    assert_eq!(append("forbidden",None),Err(execution_claim::Error::Forbidden));
    assert_eq!(setup.query("SELECT max(cursor)::text FROM task_output_chunks",&[]).unwrap().rows[0][0].as_deref(),Some("3"));
    setup.batch("UPDATE tasks SET metadata=jsonb_set(metadata,'{session_id}','\"task-task\"') WHERE id='task';").unwrap();
    std::thread::scope(|scope| {
        let jobs:Vec<_>=(0..4).map(|_|scope.spawn(||append("parallel",None))).collect();
        for job in jobs {job.join().unwrap().unwrap();}
    });
    assert_eq!(setup.query("SELECT count(*)::text,count(DISTINCT id)::text FROM session_messages",&[]).unwrap().rows,vec![vec![Some("6".into()),Some("6".into())]]);
    // Legacy unowned sessions without a verified workspace cannot be adopted.
    setup.batch("INSERT INTO sessions(id) VALUES ('orphan'); UPDATE tasks SET workspace_id=NULL,metadata=jsonb_set(metadata,'{session_id}','\"orphan\"') WHERE id='task';").unwrap();
    assert_eq!(append("orphan claim",None),Err(execution_claim::Error::Forbidden));
    // Legacy sessions can be adopted only through the task's verified workspace.
    setup.batch(r#"INSERT INTO sessions(id,workspace_id) VALUES ('legacy','space'); UPDATE tasks SET workspace_id='space',metadata='{"source":"forgejo-webhook","forgejo_agent_task_id":"2","session_id":"legacy"}' WHERE id='task';"#).unwrap();
    append("legacy",None).unwrap();
    assert_eq!(setup.query("SELECT tenant_id FROM sessions WHERE id='legacy'",&[]).unwrap().rows[0][0].as_deref(),Some("t"));
    // Tasks without workspaces still create explicitly tenant-owned sessions.
    setup.batch(r#"UPDATE tasks SET workspace_id=NULL,metadata='{"source":"forgejo-webhook","forgejo_agent_task_id":3,"session_id":"without-workspace"}' WHERE id='task';"#).unwrap();
    append("no workspace",None).unwrap();
    assert_eq!(setup.query("SELECT tenant_id,workspace_id FROM sessions WHERE id='without-workspace'",&[]).unwrap().rows,vec![vec![Some("t".into()),None]]);
    // A non-Forgejo task does not require or create a transcript.
    setup.batch("UPDATE tasks SET metadata='{}' WHERE id='task';").unwrap();
    append("ordinary",None).unwrap();
    assert_eq!(setup.query("SELECT count(*)::text FROM session_messages",&[]).unwrap().rows[0][0].as_deref(),Some("8"));
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; authorized Forgejo publication"]
fn forgejo_publication_pages_and_rechecks_authority() {
    use codetether_api::{forgejo::{events::Event,publisher::{self,Existing,Transport}},postgres::{forgejo_transcript::{self,Binding,Error},usage}};
    struct Remote { events:Vec<Event>, calls:usize, mutator:Option<Session> }
    impl Transport for Remote {
        fn list(&mut self)->Result<Vec<Existing>,publisher::Error> {
            self.calls+=1;
            Ok(self.events.iter().enumerate().map(|(i,e)|Existing{sequence:i as u64+1,external_id:e.external_id().into()}).collect())
        }
        fn append(&mut self,_:u64,e:&Event)->Result<(),publisher::Error> {self.calls+=1;self.events.push(e.clone());
            if let Some(mut conn)=self.mutator.take() {conn.batch(r#"UPDATE tasks SET metadata=jsonb_set(metadata,'{session_id}','"other"') WHERE id='task';"#).unwrap();}
            Ok(())}
    }
    let db=Database::start_transport(true);
    let config=usage::Config{endpoint:db.endpoint(),password:None,user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    codetether_api::migrations::run(codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),&codetether_api::migrations::bundled()).unwrap();
    let mut setup=db.connect();
    setup.batch(r#"INSERT INTO tenants(id,realm_name) VALUES ('t','test'),('foreign','foreign');
        INSERT INTO sessions(id,tenant_id) VALUES ('session','t'),('other','foreign');
        INSERT INTO tasks(id,tenant_id,title,prompt,status,metadata) VALUES ('task','t','Publish','Prompt','completed','{"source":"forgejo-webhook","repo":"owner/repo","forgejo_agent_task_id":7,"session_id":"session"}');
        INSERT INTO session_messages(id,session_id,role,content,created_at)
        SELECT lpad(n::text,3,'0'),'session','assistant','message '||n::text,'2026-01-01'::timestamptz FROM generate_series(1,105) n;"#).unwrap();
    let binding=Binding{tenant:"t",task:"task",repository:"owner/repo",remote_task:7};
    let mut remote=Remote{events:vec![],calls:0,mutator:None};
    let wrong=Binding{tenant:"t",task:"task",repository:"wrong/repo",remote_task:7};
    assert_eq!(forgejo_transcript::publish(&config,&wrong,&mut remote,|_,_|Ok(())),Err(Error::Forbidden));
    assert_eq!(remote.calls,0);
    let foreign=Binding{tenant:"foreign",task:"task",repository:"owner/repo",remote_task:7};
    assert_eq!(forgejo_transcript::publish(&config,&foreign,&mut remote,|_,_|Ok(())),Err(Error::Forbidden));
    assert_eq!(remote.calls,0);
    let mut checks=0;
    assert_eq!(forgejo_transcript::publish(&config,&binding,&mut remote,|action,resource| {
        assert!(matches!(action,"tasks:read"|"sessions:read"));
        assert_eq!(resource.get("tenant_id"),Some(&codetether_api::json::Value::String("t".into())));
        checks+=1;if checks>6 {Err(Error::Forbidden)}else{Ok(())}
    }),Err(Error::Forbidden));
    assert_eq!(remote.events.len(),1);
    assert_eq!(forgejo_transcript::publish(&config,&binding,&mut remote,|_,_|Ok(())),Ok(104));
    assert_eq!(remote.events.len(),105);
    assert_eq!(forgejo_transcript::publish(&config,&binding,&mut remote,|_,_|Ok(())),Ok(0));
    // A concurrent ownership change is not blocked by snapshot reads and is
    // observed before the next remote append, rather than hidden by the snapshot.
    let mut moved=Remote{events:vec![],calls:0,mutator:Some(db.connect())};
    assert_eq!(forgejo_transcript::publish(&config,&binding,&mut moved,|_,_|Ok(())),Err(Error::Forbidden));
    assert_eq!(moved.events.len(),1);
    setup.batch("UPDATE tasks SET metadata=jsonb_set(metadata,'{session_id}','\"other\"') WHERE id='task';").unwrap();
    let calls=remote.calls;
    assert_eq!(forgejo_transcript::publish(&config,&binding,&mut remote,|_,_|Ok(())),Err(Error::Forbidden));
    assert_eq!(remote.calls,calls);
    setup.batch("UPDATE tasks SET metadata=jsonb_set(metadata,'{session_id}','\"session\"') WHERE id='task'; INSERT INTO session_messages(id,session_id,content,created_at) VALUES ('huge','session',repeat('x',600000),'2026-02-01');").unwrap();
    assert_eq!(forgejo_transcript::publish(&config,&binding,&mut remote,|_,_|Ok(())),Err(Error::Invalid));
    assert_eq!(remote.events.len(),105);
    // The concrete HTTP operation publishes before linking and never claims
    // workflow lifecycle ownership on behalf of an intermediate task.
    setup.batch("DELETE FROM session_messages; INSERT INTO session_messages(id,session_id,role,content) VALUES ('only','session','assistant','hello');").unwrap();
    for revoke_before_link in [false,true] {
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address=listener.local_addr().unwrap();
    let server=std::thread::spawn(move || {
        for method in ["GET","POST","PATCH"].into_iter().take(if revoke_before_link {2} else {3}) {
            let (socket,_)=listener.accept().unwrap();let mut reader=std::io::BufReader::new(socket);
            let request=codetether_api::http::read_request(&mut reader).unwrap();assert_eq!(request.method,method);
            let body=match method {
                "GET"=>r#"{"events":[]}"#,
                "POST"=>r#"{"id":1,"sequence":1}"#,
                _=>{
                    let text=std::str::from_utf8(&request.body).unwrap();assert!(!text.contains("status"));
                    assert!(text.contains("external_session_id"));
                    r#"{"id":7,"external_task_id":"task","external_session_id":"session"}"#
                }
            };
            write!(reader.get_mut(),"HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    let mut checks=0;
    let result=forgejo_transcript::publish_http(&config,&binding,address,"synthetic-token",|_,_| {
        checks+=1;
        if revoke_before_link && checks>6 {Err(Error::Forbidden)} else {Ok(())}
    });
    assert_eq!(result,if revoke_before_link {Err(Error::Forbidden)} else {Ok(1)});
    server.join().unwrap();
    }
    // Terminal lifecycle is separately authorized and never takes ownership
    // from Temporal, even when the operator enables it for this binding.
    for (status, enabled, temporal, denied) in [
        ("failed",true,false,false), ("completed",true,false,false),
        ("cancelled",true,false,false), ("running",true,false,false),
        ("failed",false,false,false), ("failed",true,true,false),
        ("failed",true,false,true),
    ] {
        setup.query("UPDATE tasks SET status=$1,result='done',error='failure detail',metadata=jsonb_set(metadata,'{temporal_orchestrated}',$2::jsonb) WHERE id='task'", &[Some(status),Some(if temporal {"true"} else {"false"})]).unwrap();
        let lifecycle = enabled && !temporal && status != "running";
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address=listener.local_addr().unwrap();
        let server=std::thread::spawn(move || {
            for method in ["GET","POST","PATCH"].into_iter().take(if denied {2} else {3}) {
                let (socket,_)=listener.accept().unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader=std::io::BufReader::new(socket);
                let request=codetether_api::http::read_request(&mut reader).unwrap();
                assert_eq!(request.method,method);
                let body=match method {
                    "GET"=>r#"{"events":[]}"#.to_owned(),
                    "POST"=>r#"{"id":1,"sequence":1}"#.to_owned(),
                    _=> {
                        let codetether_api::json::Value::Object(payload)=codetether_api::json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap() else {panic!()};
                        assert_eq!(payload.contains_key("status"),lifecycle);
                        if lifecycle {
                            assert_eq!(payload["status"],codetether_api::json::Value::String(status.into()));
                            assert_eq!(payload["error"],codetether_api::json::Value::String("failure detail".into()));
                        }
                        let mut receipt=payload;
                        receipt.insert("id".into(),7_u64.into());
                        codetether_api::json::encode(&codetether_api::json::Value::Object(receipt))
                    }
                };
                write!(reader.get_mut(),"HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let mut writes=0;
        let result=forgejo_transcript::publish_http_with_lifecycle(&config,&binding,address,"synthetic-token",enabled,|action,_| {
            if action == "tasks:write" {writes+=1;if denied {return Err(Error::Forbidden)}}
            Ok(())
        });
        assert_eq!(writes,usize::from(lifecycle));
        assert_eq!(result,if denied {Err(Error::Forbidden)} else {Ok(1)});
        server.join().unwrap();
    }

}

fn exercise_forgejo_worker<A: codetether_api::postgres::conversation_runtime::Authenticate + Send + Sync + 'static>(
    db:&Database, runtime:&std::sync::Arc<codetether_api::postgres::conversation_runtime::Runtime<A>>,
) {
    use codetether_api::{forgejo::config::Config,postgres::forgejo_worker::Worker,json::{self,Value}};
    let mut setup=db.connect();
    setup.batch(r#"INSERT INTO sessions(id,workspace_id,tenant_id) VALUES ('forgejo-worker-session','w1','t1');
        INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,status,metadata) VALUES ('forgejo-worker-task','t1','w1','Publish','Publish','completed','{"source":"forgejo-webhook","repo":"owner/repo","forgejo_agent_task_id":7,"issue_number":9,"session_id":"forgejo-worker-session"}');
        INSERT INTO session_messages(id,session_id,role,content) VALUES ('forgejo-worker-message','forgejo-worker-session','assistant','hello');"#).unwrap();
    let folder=directory("forgejo-worker");let service=folder.join("service");let token=folder.join("token");let configuration=folder.join("config.json");
    fs::write(&service,"synthetic-test-credential").unwrap();fs::write(&token,"first-token").unwrap();
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let address=listener.local_addr().unwrap();
    fs::write(&configuration,format!(r#"{{"address":"{address}","forgejo_token_file":"{}","service_token_file":"{}","interval_seconds":1,"bindings":[{{"tenant_id":"t1","task_id":"forgejo-worker-task","repository":"owner/repo","remote_task_id":7,"terminal_issue":9}}]}}"#,token.display(),service.display())).unwrap();
    let server_token=token.clone();let server_service=service.clone();
    listener.set_nonblocking(true).unwrap();
    let server=std::thread::spawn(move || {
        let mut event_id=String::new();
        for (index,method) in ["GET","POST","PATCH","GET","POST","GET","PATCH"].iter().enumerate() {
            let deadline=Instant::now()+Duration::from_secs(20);
            let socket=loop { match listener.accept() {
                Ok((socket,_))=>break socket,
                Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{assert!(Instant::now()<deadline,"publisher request missing");std::thread::sleep(Duration::from_millis(10));},
                Err(e)=>panic!("{e}"),
            }};
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader=std::io::BufReader::new(socket);
            let request=codetether_api::http::read_request(&mut reader).unwrap();assert_eq!(&request.method,method);
            let auth=if index<5 {"token first-token"} else {"token rotated-token"};
            assert_eq!(request.header_values("authorization").next(),Some(auth.as_bytes()));
            let body=match *method {
                "GET" if index==3 => "[]".to_owned(),
                "POST" if index==4 => {
                    assert_eq!(request.target,"/api/v1/repos/owner/repo/issues/9/comments");
                    let Value::Object(mut data)=json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap() else {panic!()};
                    let Value::String(body)=&data["body"] else {panic!()};
                    assert!(body.contains("worker reported completion"));
                    assert!(body.contains("<!-- codetether-forgejo-terminal:forgejo-worker-task -->"));
                    data.insert("id".into(),44_u64.into());
                    json::encode(&Value::Object(data))
                },
                "GET" if index==0=>r#"{"events":[]}"#.to_owned(),
                "GET"=>format!(r#"{{"events":[{{"external_id":"{event_id}","sequence":1}}]}}"#),
                "POST"=>{
                    let Value::Object(data)=json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap() else {panic!()};
                    let Value::String(id)=&data["external_id"] else {panic!()};event_id=id.clone();
                    r#"{"id":1,"sequence":1}"#.to_owned()
                },
                _=>r#"{"id":7,"external_task_id":"forgejo-worker-task","external_session_id":"forgejo-worker-session"}"#.to_owned(),
            };
            let status=if index==4 {201} else {200};
            write!(reader.get_mut(),"HTTP/1.1 {status} OK\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            if index==4 {fs::write(&server_token,"rotated-token").unwrap();}
            if index==6 {fs::write(&server_service,"revoked-credential").unwrap();}
        }
    });
    let mut worker=Worker::start(std::sync::Arc::downgrade(runtime),Config::load(&configuration).unwrap()).unwrap();
    let deadline=Instant::now()+Duration::from_secs(20);
    while !worker.is_finished() {assert!(Instant::now()<deadline,"Forgejo worker did not halt after revocation");std::thread::sleep(Duration::from_millis(20));}
    worker.shutdown();server.join().unwrap();
    assert_eq!(setup.query("SELECT state,comment_id::text FROM forgejo_terminal_deliveries WHERE task_id='forgejo-worker-task'",&[]).unwrap().rows,vec![vec![Some("delivered".into()),Some("44".into())]]);
    assert!(Worker::start(std::sync::Arc::downgrade(runtime),Config::load(&configuration).unwrap()).is_err());
    // The same runtime worker projects Temporal-owned task completion, then
    // replays the accepted journal without sending another signal.
    fs::write(&service,"synthetic-test-credential").unwrap();
    setup.batch("UPDATE tasks SET result='FINAL VERDICT: BLOCKED',metadata=metadata || '{\"temporal_orchestrated\":true,\"workflow_stage\":\"review\"}'::jsonb WHERE id='forgejo-worker-task'").unwrap();
    let temporal_token=folder.join("temporal-token");fs::write(&temporal_token,"temporal-secret").unwrap();
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let temporal_address=listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let settings=fs::read_to_string(&configuration).unwrap().replace(&address.to_string(),&temporal_address.to_string()).replace("\"terminal_issue\":9",&format!(r#""terminal_issue":9,"temporal":{{"address":"{temporal_address}","namespace":"default","run_id":"run-123","token_file":"{}"}}"#,temporal_token.display()));
    fs::write(&configuration,settings).unwrap();
    let server_service=service.clone();
    let server=std::thread::spawn(move || {
        let mut event_id=String::new();
        for (index,method) in ["GET","POST","PATCH","POST","GET","PATCH"].iter().enumerate() {
            let deadline=Instant::now()+Duration::from_secs(20);
            let socket=loop {match listener.accept(){Ok((socket,_))=>break socket,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(10));},Err(e)=>panic!("{e}")}};
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader=std::io::BufReader::new(socket);let request=codetether_api::http::read_request(&mut reader).unwrap();assert_eq!(&request.method,method);
            let body=match index {
                0=>r#"{"events":[]}"#.to_owned(),
                1=>{let Value::Object(data)=json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap() else {panic!()};let Value::String(id)=&data["external_id"] else {panic!()};event_id=id.clone();r#"{"id":1,"sequence":1}"#.to_owned()},
                3=>{
                    assert_eq!(request.target,"/api/v1/namespaces/default/workflows/forgejo-agent-task-7/signal/task_terminal");
                    assert_eq!(request.header_values("authorization").next(),Some(b"Bearer temporal-secret".as_slice()));
                    "{}".to_owned()
                },
                4=>format!(r#"{{"events":[{{"external_id":"{event_id}","sequence":1}}]}}"#),
                _=>r#"{"id":7,"external_task_id":"forgejo-worker-task","external_session_id":"forgejo-worker-session"}"#.to_owned(),
            };
            write!(reader.get_mut(),"HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            if index==5 {fs::write(&server_service,"revoked-credential").unwrap();}
        }
    });
    let mut worker=Worker::start(std::sync::Arc::downgrade(runtime),Config::load(&configuration).unwrap()).unwrap();
    let deadline=Instant::now()+Duration::from_secs(20);
    while !worker.is_finished(){assert!(Instant::now()<deadline,"Temporal publisher did not halt");std::thread::sleep(Duration::from_millis(20));}
    worker.shutdown();server.join().unwrap();
    assert_eq!(setup.query("SELECT state,payload->>'verdict',run_id FROM temporal_terminal_signals WHERE task_id='forgejo-worker-task'",&[]).unwrap().rows,vec![vec![Some("accepted".into()),Some("BLOCKED".into()),Some("run-123".into())]]);
    fs::write(&service,"synthetic-test-credential").unwrap();
    let updated=fs::read_to_string(&configuration).unwrap().replace("\"interval_seconds\":1","\"interval_seconds\":3600");
    fs::write(&configuration,updated).unwrap();
    let mut waiting=Worker::start(std::sync::Arc::downgrade(runtime),Config::load(&configuration).unwrap()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let before=Instant::now();waiting.shutdown();assert!(before.elapsed()<Duration::from_secs(2));
    setup.batch("DELETE FROM temporal_terminal_signals WHERE task_id='forgejo-worker-task'; DELETE FROM forgejo_terminal_deliveries WHERE task_id='forgejo-worker-task'; DELETE FROM tasks WHERE id='forgejo-worker-task'; DELETE FROM sessions WHERE id='forgejo-worker-session';").unwrap();
    fs::remove_dir_all(folder).unwrap();
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; standalone Rust migration CLI"]
fn standalone_migration_cli_creates_and_selects_databases() {
    use codetether_api::postgres::usage::Endpoint;
    let db=Database::start_transport(true);
    let Endpoint::Tcp(address)=db.endpoint() else {panic!()};
    let folder=directory("migration-cli");let executable=folder.join("migrate");
    fs::copy(env!("CARGO_BIN_EXE_codetether-migrate"),&executable).unwrap();
    fs::write(folder.join(".env"),format!("A2A_DATABASE_URL='postgresql://postgres@{address}/a2a_server'\n")).unwrap();
    let command=|| {let mut cmd=Command::new(&executable);cmd.current_dir(&folder).env_remove("DATABASE_URL").env_remove("A2A_DATABASE_URL");cmd};
    let first=command().args(["--dev","--create"]).output().unwrap();
    assert!(first.status.success(),"{}",String::from_utf8_lossy(&first.stderr));
    assert!(String::from_utf8_lossy(&first.stdout).contains("Tables ("));
    let repeat=command().args(["--dev","--create"]).output().unwrap();
    assert!(repeat.status.success(),"{}",String::from_utf8_lossy(&repeat.stderr));
    assert!(String::from_utf8_lossy(&repeat.stdout).contains("Migrations: 0 applied"));
    // Explicit URLs take precedence over development/production name selection.
    let explicit=command().args(["--url",&format!("postgresql://postgres@{address}/a2a_server_dev"),"--prod"]).output().unwrap();
    assert!(explicit.status.success());
    let mut admin=db.connect();
    assert_eq!(admin.query("SELECT count(*)::text FROM pg_database WHERE datname='a2a_server'",&[]).unwrap().rows[0][0].as_deref(),Some("0"));
    fs::write(folder.join(".env"),format!("A2A_DATABASE_URL=postgresql://postgres@{address}/a2a_server_dev\n")).unwrap();
    let production=command().args(["--prod","--create"]).output().unwrap();
    assert!(production.status.success(),"{}",String::from_utf8_lossy(&production.stderr));
    assert_eq!(admin.query("SELECT count(*)::text FROM pg_database WHERE datname='a2a_server'",&[]).unwrap().rows[0][0].as_deref(),Some("1"));
    // An exported URL overrides the file; quoted identifiers cannot escape CREATE DATABASE.
    let quoted=command().env("DATABASE_URL",format!("postgresql://postgres@{address}/quoted%22%3B--")).args(["--create"]).output().unwrap();
    assert!(quoted.status.success(),"{}",String::from_utf8_lossy(&quoted.stderr));
    assert_eq!(admin.query("SELECT datname FROM pg_database WHERE datname=$1",&[Some("quoted\";--")]).unwrap().rows[0][0].as_deref(),Some("quoted\";--"));
    let invalid=command().args(["--url","postgresql://u:private-sentinel@192.0.2.1/db"]).output().unwrap();
    assert!(!invalid.status.success());
    assert!(!String::from_utf8_lossy(&invalid.stderr).contains("private-sentinel"));
    fs::remove_dir_all(folder).unwrap();
}

#[test]
#[ignore = "requires Docker, OPA and local postgres:16-alpine image; isolated native notification store"]
fn notification_claims_fence_receipts_and_bound_retries() {
    use codetether_api::{postgres::{notifications::{self, Channel, Outcome}, usage::Config, execution_claim::Error}, timestamp::Timestamp};
    let db = Database::start();
    let config = Config { password: db.password(), endpoint: db.endpoint(), user: "postgres".into(), database: "postgres".into(), timeout: Duration::from_secs(5) };
    codetether_api::migrations::run(
        codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),
        &codetether_api::migrations::bundled().into_iter().filter(|m| !m.name.starts_with("043_")).collect::<Vec<_>>(),
    ).unwrap();
    let mut setup = db.connect();
    setup.batch("INSERT INTO tenants(id,realm_name) VALUES ('nt','nt'),('foreign','foreign');
        INSERT INTO tasks(id,title,prompt,tenant_id) VALUES ('notification-task','notify','notify','nt'),('foreign-task','private','private','foreign');
        INSERT INTO task_runs(id,task_id,tenant_id,status,notify_email,notify_webhook_url) VALUES
        ('notification-run','notification-task','nt','completed','a@example.test','https://example.test/hook'),
        ('mismatch','foreign-task','nt','completed','secret@example.test',NULL),
        ('not-terminal','notification-task','nt','running','a@example.test',NULL),
        ('changed','notification-task','nt','completed','a@example.test',NULL),
        ('legacy-pending','notification-task','nt','completed','a@example.test',NULL);
        UPDATE task_runs SET notification_status='pending', notification_attempts=1, updated_at='2026-01-01T00:00:00Z' WHERE id='legacy-pending';").unwrap();
    // Upgrade populated legacy state without losing delivery attempts or payloads.
    let before=setup.query("SELECT row_to_json(r)::text FROM task_runs r ORDER BY id",&[]).unwrap().rows;
    codetether_api::migrations::run(
        codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),
        &codetether_api::migrations::bundled(),
    ).unwrap();
    assert_eq!(before,setup.query("SELECT row_to_json(r)::text FROM task_runs r ORDER BY id",&[]).unwrap().rows);
    for signature in ["get_pending_notification_retries(integer)","claim_notification_for_send(text,integer)","mark_notification_sent(text)","mark_notification_failed(text,text,integer)","claim_webhook_for_send(text,integer)","mark_webhook_sent(text)","mark_webhook_failed(text,text,integer)"] {
        assert_eq!(setup.query("SELECT to_regprocedure($1)::text",&[Some(signature)]).unwrap().rows,vec![vec![None]],"{signature}");
    }
    let time = |seconds| Timestamp::from_epoch_seconds(1767225600.0 + seconds).unwrap();
    assert!(matches!(notifications::claim(&config,"foreign","notification-run",Channel::Email,&time(0.0)),Err(Error::Forbidden)));
    assert!(matches!(notifications::claim(&config,"nt","mismatch",Channel::Email,&time(0.0)),Err(Error::Forbidden)));
    assert!(notifications::claim(&config,"nt","not-terminal",Channel::Email,&time(0.0)).unwrap().is_none());
    let contenders: Vec<_> = (0..6).map(|_| {
        let config = config.clone();
        std::thread::spawn(move || notifications::claim(&config,"nt","notification-run",Channel::Email,&Timestamp::from_epoch_seconds(1767225600.0).unwrap()).unwrap())
    }).collect();
    let mut winners: Vec<_> = contenders.into_iter().filter_map(|t|t.join().unwrap()).collect();
    assert_eq!(winners.len(),1);
    let old = winners.remove(0);
    assert_eq!(old.run_id(),"notification-run");
    assert_eq!(old.destination(),"a@example.test");
    notifications::validate(&config,&old,&time(0.0)).unwrap();
    assert_eq!(notifications::validate(&config,&old,&time(300.0)),Err(Error::Conflict));
    // Updating unrelated run state cannot extend the native notification lease.
    setup.batch("UPDATE task_runs SET updated_at='2030-01-01' WHERE id='notification-run'").unwrap();
    let current = notifications::claim(&config,"nt","notification-run",Channel::Email,&time(301.0)).unwrap().unwrap();
    assert_eq!(notifications::validate(&config,&old,&time(302.0)),Err(Error::Conflict));
    assert_eq!(notifications::finish(&config,&old,Outcome::Sent,&time(302.0)),Err(Error::Conflict));
    notifications::finish(&config,&current,Outcome::Sent,&time(302.0)).unwrap();
    assert!(notifications::claim(&config,"nt","notification-run",Channel::Email,&time(999.0)).unwrap().is_none());
    assert_eq!(notifications::finish(&config,&current,Outcome::Failed,&time(303.0)),Err(Error::Conflict));
    // The two delivery channels have independent claims and retry schedules.
    let webhook = notifications::claim(&config,"nt","notification-run",Channel::Webhook,&time(0.0)).unwrap().unwrap();
    notifications::finish(&config,&webhook,Outcome::Failed,&time(0.0)).unwrap();
    assert!(notifications::claim(&config,"nt","notification-run",Channel::Webhook,&time(59.0)).unwrap().is_none());
    let webhook = notifications::claim(&config,"nt","notification-run",Channel::Webhook,&time(60.0)).unwrap().unwrap();
    notifications::finish(&config,&webhook,Outcome::Failed,&time(60.0)).unwrap();
    assert!(notifications::claim(&config,"nt","notification-run",Channel::Webhook,&time(359.0)).unwrap().is_none());
    let webhook = notifications::claim(&config,"nt","notification-run",Channel::Webhook,&time(360.0)).unwrap().unwrap();
    notifications::finish(&config,&webhook,Outcome::Failed,&time(360.0)).unwrap();
    assert!(notifications::claim(&config,"nt","notification-run",Channel::Webhook,&time(9999.0)).unwrap().is_none());
    assert_eq!(setup.query("SELECT notification_status,webhook_status,webhook_attempts::text,webhook_next_retry_at::text FROM task_runs WHERE id='notification-run'",&[]).unwrap().rows,
        vec![vec![Some("sent".into()),Some("failed".into()),Some("3".into()),None]]);
    let changed = notifications::claim(&config,"nt","changed",Channel::Email,&time(0.0)).unwrap().unwrap();
    setup.batch("UPDATE task_runs SET notify_email='b@example.test' WHERE id='changed'").unwrap();
    assert_eq!(notifications::finish(&config,&changed,Outcome::Sent,&time(1.0)),Err(Error::Conflict));
    setup.batch("UPDATE task_runs SET notify_email='a@example.test',status='needs_input' WHERE id='changed'").unwrap();
    assert_eq!(notifications::finish(&config,&changed,Outcome::Sent,&time(1.0)),Err(Error::Conflict));
    assert!(notifications::claim(&config,"nt","legacy-pending",Channel::Email,&time(300.0)).unwrap().is_none());
    let recovered = notifications::claim(&config,"nt","legacy-pending",Channel::Email,&time(301.0)).unwrap().unwrap();
    notifications::finish(&config,&recovered,Outcome::Sent,&time(302.0)).unwrap();
    exercise_notification_dispatch(&db, &config);
}

fn exercise_notification_dispatch(db: &Database, config: &codetether_api::postgres::usage::Config) {
    use codetether_api::{
        conversations::worker_sync, http::Request, json::{Object, Value}, policy::{Opa, Rule, access::IdentityVerifier},
        postgres::{conversation_runtime::{Authenticate, Runtime}, notification_runtime::Delivery, notifications::Channel, execution_claim::Error},
        protocol::rpc::tasks::AccessError,
    };
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    // Synthetic verified identity for testing runtime orchestration, not JWT verification.
    struct Identity;
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(Object::from([("email".into(),Value::String("sender@example.test".into())),("email_verified".into(),Value::Bool(true)),("user_id".into(),Value::String("service".into())),("tenant_id".into(),Value::String("nt".into())),("roles".into(),Value::Array(vec![Value::String("admin".into())]))]))
        }
    }
    impl worker_sync::IdentityVerifier for Identity {
        fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity,worker_sync::Error> { Err(worker_sync::Error::Unauthenticated) }
    }
    struct Auth(Arc<AtomicBool>);
    impl Authenticate for Auth {
        type Identity = Identity;
        fn authenticate(&self,_: &Request) -> Result<Identity,AccessError> {
            if self.0.load(Ordering::SeqCst) { Ok(Identity) } else { Err(AccessError::Unauthenticated) }
        }
    }
    struct Process(std::process::Child);
    impl Drop for Process { fn drop(&mut self) { let _=self.0.kill(); let _=self.0.wait(); } }
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address=listener.local_addr().unwrap(); drop(listener);
    let mut policy=Process(Command::new("opa").args(["run","--server","--addr",&address.to_string(),"--log-level","error"])
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies")).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let opa=Opa::new(address).unwrap();
    let deadline=Instant::now()+Duration::from_secs(5);
    while opa.evaluate(Rule::Access,&Object::new()).is_err() {
        assert!(policy.0.try_wait().unwrap().is_none()); assert!(Instant::now()<deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let allowed=Arc::new(AtomicBool::new(true));
    let runtime=Runtime {
        authentication:Auth(allowed.clone()), database:config.clone(), opa, roles:Default::default(), loops:Default::default(),
        tenant_billing:None,billing_portal:None,execution_publisher:Arc::new(|_: &codetether_api::execution::AgentTask|Err(())), mcp:None,
        workers:codetether_api::workers::ConnectedRegistry::new(3,8).unwrap(), routing:Default::default(),local_bearer:None,local_runtime:None,
    };
    let mut setup=db.connect();
    setup.batch("INSERT INTO task_runs(id,task_id,tenant_id,status,notify_email) VALUES
        ('delivery-ok','notification-task','nt','completed','a@example.test'),
        ('delivery-failed','notification-task','nt','completed','a@example.test'),
        ('delivery-revoked','notification-task','nt','completed','a@example.test');").unwrap();
    let request=Request { method:"POST".into(),target:"/internal".into(),headers:vec![],trailers:vec![],body:vec![] };
    assert_eq!(runtime.deliver_notification("nt","delivery-ok",Channel::Email,&request,|c| { assert_eq!(c.destination(),"a@example.test"); Ok(()) }).unwrap(),Delivery::Sent);
    assert_eq!(runtime.deliver_notification("nt","delivery-ok",Channel::Email,&request,|_|panic!("must not resend")).unwrap(),Delivery::NoWork);
    assert_eq!(runtime.deliver_notification("nt","delivery-failed",Channel::Email,&request,|_|Err(())).unwrap(),Delivery::Failed);
    assert_eq!(runtime.deliver_notification("nt","delivery-revoked",Channel::Email,&request,|_| {allowed.store(false,Ordering::SeqCst);Ok(())}),Err(Error::Forbidden));
    assert_eq!(runtime.deliver_notification("nt","delivery-failed",Channel::Email,&request,|_|panic!("must not send after revocation")),Err(Error::Forbidden));
    assert_eq!(setup.query("SELECT id,notification_status FROM task_runs WHERE id LIKE 'delivery-%' ORDER BY id",&[]).unwrap().rows,
        vec![vec![Some("delivery-failed".into()),Some("failed".into())],vec![Some("delivery-ok".into()),Some("sent".into())],vec![Some("delivery-revoked".into()),Some("pending".into())]]);
    // Real HTTP statuses must determine the persisted webhook outcome.
    allowed.store(true,Ordering::SeqCst);
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let destination=format!("http://{}/hook",listener.local_addr().unwrap());
    let receiver=std::thread::spawn(move || {
        for status in [500,204] {
            let (mut stream,_)=listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let received=codetether_api::http::read_request(&mut std::io::BufReader::new(&mut stream)).unwrap();
            assert_eq!(received.target,"/hook");
            assert_eq!(received.header_values("X-CodeTether-Signature").count(),1);
            use std::io::Write;
            write!(stream,"HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        }
    });
    for id in ["webhook-fail","webhook-ok"] {
        setup.query("INSERT INTO task_runs(id,task_id,tenant_id,status,notify_webhook_url) VALUES($1,'notification-task','nt','completed',$2)",&[Some(id),Some(&destination)]).unwrap();
    }
    let sender=codetether_api::postgres::notification_webhook::Webhook::new(&destination,b"synthetic-secret").unwrap();
    assert_eq!(runtime.deliver_webhook("nt","webhook-fail",&request,&sender).unwrap(),Delivery::Failed);
    assert_eq!(runtime.deliver_webhook("nt","webhook-ok",&request,&sender).unwrap(),Delivery::Sent);
    receiver.join().unwrap();
    assert_eq!(setup.query("SELECT id,webhook_status FROM task_runs WHERE id LIKE 'webhook-%' ORDER BY id",&[]).unwrap().rows,
        vec![vec![Some("webhook-fail".into()),Some("failed".into())],vec![Some("webhook-ok".into()),Some("sent".into())]]);

    assert!(runtime.pending_webhooks("nt",&destination,10,&request).unwrap().is_empty());
    setup.query("UPDATE task_runs SET webhook_next_retry_at=NOW()-INTERVAL '1 minute' WHERE id='webhook-fail'",&[]).unwrap();
    assert_eq!(runtime.pending_webhooks("nt",&destination,10,&request).unwrap(),vec!["webhook-fail"]);
    // Startup-owned worker discovers only its configured tenant/destination.
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let destination=format!("http://{}/scheduled",listener.local_addr().unwrap());
    let receiver=std::thread::spawn(move || {
        let (mut stream,_)=listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let received=codetether_api::http::read_request(&mut std::io::BufReader::new(&mut stream)).unwrap();
        assert_eq!(received.target,"/scheduled");
        assert!(String::from_utf8(received.body).unwrap().contains("scheduled-run"));
        use std::io::Write;
        stream.write_all(b"HTTP/1.1 204 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    setup.query("INSERT INTO task_runs(id,task_id,tenant_id,status,notify_webhook_url) VALUES('scheduled-run','notification-task','nt','completed',$1),('wrong-tenant','foreign-task','foreign','completed',$1)",&[Some(&destination)]).unwrap();
    setup.query("INSERT INTO task_runs(id,task_id,tenant_id,status,notify_webhook_url) VALUES('wrong-destination','notification-task','nt','completed','http://127.0.0.1:1/other')",&[]).unwrap();
    assert_eq!(runtime.pending_webhooks("nt",&destination,10,&request).unwrap(),vec!["scheduled-run"]);
    let token_file=db.dir.join("webhook-service-token");
    let secret_file=db.dir.join("webhook-signing-secret");
    let config_file=db.dir.join("webhook-worker.json");
    std::fs::write(&token_file,"synthetic-token").unwrap();
    std::fs::write(&secret_file,"synthetic-signing-secret").unwrap();
    let configuration=|interval| format!(r#"{{"tenant_id":"nt","destination":"{destination}","service_token_file":"{}","signing_secret_file":"{}","interval_seconds":{interval},"batch_size":10}}"#,token_file.display(),secret_file.display());
    std::fs::write(&config_file,configuration(1)).unwrap();
    let runtime=Arc::new(runtime);
    let config=codetether_api::postgres::webhook_config::Config::load(&config_file).unwrap();
    let mut worker=codetether_api::postgres::notification_worker::Worker::start(Arc::downgrade(&runtime),config).unwrap();
    let deadline=Instant::now()+Duration::from_secs(10);
    loop {
        let result=setup.query("SELECT webhook_status FROM task_runs WHERE id='scheduled-run'",&[]).unwrap();
        if result.rows==vec![vec![Some("sent".into())]] {break;}
        assert!(Instant::now()<deadline); assert!(!worker.is_finished());
        std::thread::sleep(Duration::from_millis(20));
    }
    receiver.join().unwrap();
    assert_eq!(setup.query("SELECT webhook_status FROM task_runs WHERE id IN ('wrong-tenant','wrong-destination')",&[]).unwrap().rows,vec![vec![Some("none".into())],vec![Some("none".into())]]);
    std::fs::write(&token_file,"").unwrap();
    let deadline=Instant::now()+Duration::from_secs(5);
    while !worker.is_finished() { assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(20)); }
    worker.shutdown();
    let config=codetether_api::postgres::webhook_config::Config::load(&config_file).unwrap();
    assert!(codetether_api::postgres::notification_worker::Worker::start(Arc::downgrade(&runtime),config).is_err());
    std::fs::write(&token_file,"rotated-token").unwrap();
    std::fs::write(&config_file,configuration(3600)).unwrap();
    let config=codetether_api::postgres::webhook_config::Config::load(&config_file).unwrap();
    let mut worker=codetether_api::postgres::notification_worker::Worker::start(Arc::downgrade(&runtime),config).unwrap();
    let started=Instant::now();worker.shutdown();assert!(started.elapsed()<Duration::from_secs(3));

    // SendGrid-compatible response handling goes through the same claim lifecycle.
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address=listener.local_addr().unwrap();
    let receiver=std::thread::spawn(move || {
        for status in [500,202] {
            let (mut stream,_)=listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let received=codetether_api::http::read_request(&mut std::io::BufReader::new(&mut stream)).unwrap();
            assert_eq!(received.target,"/v3/mail/send");
            let body=String::from_utf8(received.body).unwrap();
            assert!(body.contains("full result text"));
            use std::io::Write;
            write!(stream,"HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        }
    });
    setup.batch("INSERT INTO task_runs(id,task_id,tenant_id,status,notify_email,result_summary,result_full) VALUES
        ('email-failed','notification-task','nt','completed','recipient@example.test','short','{\"summary\":\"full result text\"}'::jsonb),
        ('email-accepted','notification-task','nt','completed','recipient@example.test','short','{\"summary\":\"full result text\"}'::jsonb);").unwrap();
    let content=codetether_api::notifications::email::Config::new("sender@example.test","worker",None,"task").unwrap();
    let sender=codetether_api::postgres::notification_email::Sender::new(address,"synthetic-key",content).unwrap();
    assert_eq!(runtime.deliver_email("nt","email-failed",&request,&sender).unwrap(),Delivery::Failed);
    assert_eq!(runtime.deliver_email("nt","email-accepted",&request,&sender).unwrap(),Delivery::Sent);
    receiver.join().unwrap();
    assert_eq!(setup.query("SELECT id,notification_status FROM task_runs WHERE id LIKE 'email-%' ORDER BY id",&[]).unwrap().rows,
        vec![vec![Some("email-accepted".into()),Some("sent".into())],vec![Some("email-failed".into()),Some("failed".into())]]);


    // Isolate the scheduler fixtures from the earlier manual-claim scenarios.
    setup.query("UPDATE task_runs SET notification_status='sent' WHERE tenant_id='nt'",&[]).unwrap();
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address=listener.local_addr().unwrap();
    let receiver=std::thread::spawn(move || {
        let (mut stream,_)=listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let received=codetether_api::http::read_request(&mut std::io::BufReader::new(&mut stream)).unwrap();
        assert_eq!(received.target,"/v3/mail/send");
        assert!(String::from_utf8(received.body).unwrap().contains("recipient@example.test"));
        use std::io::Write;
        stream.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    setup.batch("INSERT INTO task_runs(id,task_id,tenant_id,status,notify_email) VALUES
        ('email-scheduled','notification-task','nt','completed','recipient@example.test'),
        ('email-foreign','foreign-task','foreign','completed','recipient@example.test');").unwrap();
    assert_eq!(runtime.pending_emails("nt",10,&request).unwrap(),vec!["email-scheduled"]);
    let key_file=db.dir.join("email-api-key");
    let config_file=db.dir.join("email-worker.json");
    std::fs::write(&key_file,"synthetic-key").unwrap();
    std::fs::write(&config_file,format!(r#"{{"tenant_id":"nt","address":"{address}","from_email":"sender@example.test","worker_name":"worker","service_token_file":"{}","api_key_file":"{}","interval_seconds":1,"batch_size":10}}"#,token_file.display(),key_file.display())).unwrap();
    let config=codetether_api::postgres::email_config::Config::load(&config_file).unwrap();
    let mut worker=codetether_api::postgres::notification_worker::Worker::start(Arc::downgrade(&runtime),config).unwrap();
    let deadline=Instant::now()+Duration::from_secs(10);
    loop {
        let result=setup.query("SELECT notification_status FROM task_runs WHERE id='email-scheduled'",&[]).unwrap();
        if result.rows==vec![vec![Some("sent".into())]] {break;}
        assert!(Instant::now()<deadline);assert!(!worker.is_finished());
        std::thread::sleep(Duration::from_millis(20));
    }
    receiver.join().unwrap();
    assert_eq!(setup.query("SELECT notification_status FROM task_runs WHERE id='email-foreign'",&[]).unwrap().rows,vec![vec![Some("none".into())]]);
    // A removed provider credential prevents the next discovered run from sending.
    std::fs::write(&key_file,"").unwrap();
    setup.query("INSERT INTO task_runs(id,task_id,tenant_id,status,notify_email) VALUES('email-revoked','notification-task','nt','completed','recipient@example.test')",&[]).unwrap();
    let deadline=Instant::now()+Duration::from_secs(5);
    while !worker.is_finished() {assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(20));}
    worker.shutdown();
    assert_eq!(setup.query("SELECT notification_status FROM task_runs WHERE id='email-revoked'",&[]).unwrap().rows,vec![vec![Some("none".into())]]);
    let config=codetether_api::postgres::email_config::Config::load(&config_file).unwrap();
    assert!(codetether_api::postgres::notification_worker::Worker::start(Arc::downgrade(&runtime),config).is_err());

    // Authenticated ingress binds the sender to the verified user before any write.
    setup.batch("INSERT INTO workers(worker_id,name,tenant_id) VALUES ('email-worker','Email worker','nt');
        INSERT INTO workspaces(id,name,path,tenant_id,worker_id) VALUES ('email-ws','Email workspace','/email','nt','email-worker'),('foreign-email-ws','Foreign workspace','/foreign-email','foreign',NULL);
        INSERT INTO sessions(id,workspace_id,tenant_id) VALUES ('email-session','email-ws','nt'),('legacy-email-session','email-ws',NULL),('conflicting-email-session','email-ws','foreign'),('foreign-email-session','foreign-email-ws','foreign');").unwrap();
    let routing=codetether_api::notifications::reply::Routing::new("inbound.example.test","task").unwrap();
    let now=codetether_api::timestamp::Timestamp::now_naive_utc().unwrap();
    let receive=|from,to|runtime.receive_email_reply(&request,codetether_api::postgres::email_inbound::Message {
        delivery_id:"authenticated-email-one",from,to,subject:"Re: continue",text:"Please continue",
    },&routing,&std::collections::BTreeMap::new(),&now);
    let to="task+email-session+email-ws@inbound.example.test";
    assert!(matches!(receive("impostor@example.test",to),Err(codetether_api::postgres::email_inbound::Error::Forbidden)));
    assert!(matches!(receive("sender@example.test","task+foreign-email-session+foreign-email-ws@inbound.example.test"),Err(codetether_api::postgres::email_inbound::Error::Access(_))));
    assert_eq!(setup.query("SELECT count(*)::text FROM email_delivery_receipts",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    for recipient in ["task+foreign-email-session@inbound.example.test","task+missing-email-session@inbound.example.test","task+conflicting-email-session@inbound.example.test"] {
        assert!(matches!(receive("sender@example.test",recipient),Err(codetether_api::postgres::email_inbound::Error::Access(codetether_api::conversations::access::Error::NotFound))));
    }
    let created=receive("sender@example.test","task+email-session@inbound.example.test").unwrap();
    assert!(created.publication.is_err()); // The durable task survives a publication failure.
    assert_eq!(setup.query("SELECT tenant_id,metadata->>'resume_session_id' FROM tasks WHERE id=$1",&[Some(created.task.id())]).unwrap().rows,vec![vec![Some("nt".into()),Some("email-session".into())]]);
    assert!(matches!(receive("sender@example.test",to),Err(codetether_api::postgres::email_inbound::Error::Commit(_))));

    let legacy=runtime.receive_email_reply(&request,codetether_api::postgres::email_inbound::Message {
        delivery_id:"legacy-session-email",from:"sender@example.test",to:"task+legacy-email-session@inbound.example.test",subject:"Re: continue",text:"Please continue",
    },&routing,&std::collections::BTreeMap::new(),&now).unwrap();
    assert_eq!(setup.query("SELECT workspace_id,tenant_id,metadata->>'resume_session_id' FROM tasks WHERE id=$1",&[Some(legacy.task.id())]).unwrap().rows,vec![vec![Some("email-ws".into()),Some("nt".into()),Some("legacy-email-session".into())]]);

    let body=br#"{"delivery_id":"http-email-one","from":"sender@example.test","to":"task+email-session+email-ws@inbound.example.test","subject":"Re: continue","text":"Please continue"}"#;
    let mut wire=format!("POST /v1/email/inbound HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",body.len()).into_bytes();
    wire.extend_from_slice(body);
    let mut http_request=codetether_api::http::read_request(&mut std::io::Cursor::new(wire)).unwrap();
    let handle=|request:&Request|codetether_api::postgres::email_http::handle_with(&runtime,request,&now,&routing,&std::collections::BTreeMap::new());
    let accepted=handle(&http_request);
    assert_eq!(accepted.status,202);
    let Value::Object(accepted)=codetether_api::json::parse(std::str::from_utf8(&accepted.body).unwrap()).unwrap() else {panic!("expected JSON response object")};
    assert_eq!(accepted.get("status"),Some(&Value::String("queued".into())));
    assert_eq!(accepted.get("published"),Some(&Value::Bool(false)));
    assert_eq!(handle(&http_request).status,409);
    let multipart=[("delivery_id","multipart-email-one"),("from","sender@example.test"),("to","task+email-session@inbound.example.test"),("subject","Re: résumé"),("text","Please continue")].into_iter().map(|(name,value)|format!("--mail-boundary\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")).collect::<String>()+"--mail-boundary--\r\n";
    http_request.body=multipart.as_bytes().to_vec();
    http_request.headers=vec![codetether_api::http::Header {name:"content-type".into(),value:b"multipart/form-data; boundary=\"mail-boundary\"".to_vec()}];
    assert_eq!(handle(&http_request).status,202);
    assert_eq!(handle(&http_request).status,409);
    http_request.body=multipart.replace("sender@example.test","impostor@example.test").into_bytes();
    assert_eq!(handle(&http_request).status,403);
    http_request.method="GET".into();
    assert_eq!(handle(&http_request).status,405);
    assert!(runtime.handle(&http_request,&now).is_some());
    http_request.method="POST".into();
    allowed.store(false,Ordering::SeqCst);
    assert!(matches!(receive("sender@example.test",to),Err(codetether_api::postgres::email_inbound::Error::Identity(_))));
    assert_eq!(handle(&http_request).status,401);
}

#[test]
fn native_a2a_stream_accepts_finished_submission_but_not_finished_subscription() {
    use codetether_api::{json, protocol::v1::{Task, WireModel, dispatch::Error, polling_subscription, subscription::Start}};
    let task=Task::from_value(&json::parse(r#"{"id":"fast-task","contextId":"fast-context","status":{"state":"TASK_STATE_COMPLETED"},"history":[{"messageId":"private-history","role":"ROLE_USER","parts":[{"text":"private prompt"}]}],"artifacts":[{"artifactId":"result","parts":[{"text":"fast-result"}]}]}"#).unwrap()).unwrap();
    let finished=task.clone();
    assert!(matches!(polling_subscription::open("fast-task",json::Value::Null,move || Ok(finished.clone()),|| true),Err(Error::UnsupportedOperation)));
    let wrong=task.clone();
    assert!(matches!(polling_subscription::open_started("fast-task",json::Value::Null,Start::Submitted{context_id:"wrong".into(),history_length:None},move || Ok(wrong.clone()),|| true),Err(Error::InvalidResponse)));
    for allowed in [true,false] {
        let finished=task.clone();
        let stream=polling_subscription::open_started("fast-task",json::Value::String("fast-call".into()),Start::Submitted{context_id:"fast-context".into(),history_length:Some(0)},move || Ok(finished.clone()),move || allowed).unwrap();
        let output=receive_native_resume_stream(stream);
        assert_eq!(output.contains("TASK_STATE_COMPLETED"),allowed);
        assert_eq!(output.contains("fast-result"),allowed);
        assert!(!output.contains("private-history"));
        assert!(!output.contains("private prompt"));
    }
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; isolated database"]
fn native_registry_diagnostic_reports_only_aggregates_with_read_only_role() {
    use codetether_api::json;
    let db=Database::start();
    let mut connection=db.connect();
    connection.batch("CREATE TABLE workers(last_seen timestamptz, models jsonb); CREATE TABLE workspaces(agent_config jsonb); CREATE ROLE diagnostic_reader LOGIN; GRANT SELECT ON workers, workspaces TO diagnostic_reader;").unwrap();
    let url=format!("postgresql://diagnostic_reader@{}/postgres",db.dir.to_str().unwrap().replace('/',"%2F"));
    let run=|| Command::new(env!("CARGO_BIN_EXE_codetether-db-diagnostics")).env_clear().env("DATABASE_URL",&url).arg("--worker-registry-size").output().unwrap();
    let empty=run();
    assert!(empty.status.success(),"{}",String::from_utf8_lossy(&empty.stderr));
    let output=String::from_utf8(empty.stdout).unwrap();
    let rows:Vec<_>=output.lines().map(|s|json::parse(s).unwrap()).collect();
    assert_eq!(rows,vec![json::parse("[]").unwrap(),json::parse(r#"{"workspaces":0,"config_bytes":0}"#).unwrap()]);
    connection.batch(r#"INSERT INTO workers VALUES (NOW(),'"never-emit"'),(NOW()-INTERVAL '2 days',NULL),(NULL,'[]'); INSERT INTO workspaces VALUES ('"secret"'),(NULL);"#).unwrap();
    let populated=run();
    assert!(populated.status.success(),"{}",String::from_utf8_lossy(&populated.stderr));
    let output=String::from_utf8(populated.stdout).unwrap();
    assert!(!output.contains("never-emit")); assert!(!output.contains("secret"));
    let rows:Vec<_>=output.lines().map(|s|json::parse(s).unwrap()).collect();
    assert_eq!(rows,vec![json::parse(r#"[{"recent":false,"workers":1,"model_json_bytes":0,"largest_catalog_bytes":0},{"recent":true,"workers":1,"model_json_bytes":12,"largest_catalog_bytes":12},{"recent":null,"workers":1,"model_json_bytes":2,"largest_catalog_bytes":2}]"#).unwrap(),json::parse(r#"{"workspaces":2,"config_bytes":8}"#).unwrap()]);
    connection.batch("ALTER TABLE workers ADD COLUMN tenant_id text DEFAULT 't1', ADD COLUMN worker_id text, ADD COLUMN name text, ADD COLUMN capabilities jsonb DEFAULT '[]', ADD COLUMN hostname text, ADD COLUMN global_workspace_id text, ADD COLUMN registered_at timestamptz, ADD COLUMN status text DEFAULT 'active'; UPDATE workers SET worker_id=CASE WHEN last_seen IS NULL THEN 'undated' WHEN last_seen>NOW()-INTERVAL '1 day' THEN 'fresh' ELSE 'stale' END; UPDATE workers SET models=CASE WHEN worker_id='fresh' THEN '[\"active\"]'::jsonb ELSE jsonb_build_array(repeat('x',9*1024*1024)) END; INSERT INTO workers(tenant_id,worker_id,last_seen,models) VALUES ('t2','foreign',NOW(),jsonb_build_array(repeat('x',9*1024*1024)));").unwrap();
    let check=|| Command::new(env!("CARGO_BIN_EXE_codetether-db-diagnostics")).env_clear().env("DATABASE_URL",&url).args(["--worker-query-check","t1"]).output().unwrap();
    let checked=check();
    assert!(checked.status.success(),"{}",String::from_utf8_lossy(&checked.stderr));
    let json::Value::Object(report)=json::parse(std::str::from_utf8(&checked.stdout).unwrap()).unwrap() else {panic!()};
    assert_eq!(report["visible_workers"],json::Value::from(1_u64));
    assert_eq!(report["stored_workers"],json::Value::from(3_u64));
    assert_eq!(report["bulk_model_bytes"],json::Value::from(10_u64));
    assert_eq!(report["bounded"],json::Value::Bool(true));
    connection.batch("UPDATE workers SET models=jsonb_build_array(repeat('x',6*1024*1024)) WHERE worker_id='fresh'").unwrap();
    let excessive=check();
    assert!(!excessive.status.success()); assert!(excessive.stdout.is_empty());
    assert!(String::from_utf8_lossy(&excessive.stderr).contains("response budget"));
    connection.batch("REVOKE SELECT ON workers FROM diagnostic_reader").unwrap();
    let denied=run(); assert!(!denied.status.success()); assert!(denied.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&denied.stderr).contains(&url));
}

fn exercise_workflow_monitor<A: codetether_api::postgres::conversation_runtime::Authenticate>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        http::Request,
        json::{self, Value},
    };
    let mut probe = db.connect();
    probe.query("INSERT INTO workers(worker_id,name,tenant_id,status,last_seen) VALUES ('wfmon-active','active','t1','active',$1::timestamptz),('wfmon-foreign-worker','foreign-secret-worker','t2','active',$1::timestamptz)", &[Some(&now.isoformat())]).unwrap();
    probe.batch(r#"
        INSERT INTO tasks(id,title,prompt,agent_type,status,tenant_id,workspace_id,metadata,error) VALUES
        ('wfmon-a','pending','work','build','pending','t1','w1','{"source":"github-app","repo":"owner/repo","pr_number":1,"target_worker_id":"wfmon-foreign-worker"}',NULL),
        ('wfmon-b','failed','work','build','failed','t1','w1','{"source":"github-app","repo":"owner/repo","pr_number":1,"target_worker_id":"wfmon-active"}','z.ai unavailable'),
        ('wfmon-foreign','foreign-secret-task','work','build','failed','t2','w2','{"source":"github-app","repo":"owner/repo","pr_number":1}',NULL);
        INSERT INTO task_runs(id,task_id,tenant_id,status,last_error) VALUES
        ('wfmon-run','wfmon-b','t1','failed','Vault unavailable'),
        ('wfmon-foreign-run','wfmon-b','t2','failed','foreign-secret-run');
    "#).unwrap();
    let request = |target: &str, authenticated: bool| Request {
        method: "GET".into(),
        target: target.into(),
        body: vec![],
        trailers: vec![],
        headers: if authenticated {
            vec![
                codetether_api::http::Header {
                    name: "authorization".into(),
                    value: b"Bearer synthetic-test-credential".to_vec(),
                },
                codetether_api::http::Header {
                    name: "x-tenant-id".into(),
                    value: b"t2".to_vec(),
                },
            ]
        } else {
            vec![]
        },
    };
    let path = "/v1/agent/workflows/github-app?repos=owner%2Frepo";
    assert_eq!(
        runtime.handle(&request(path, false), now).unwrap().status,
        401
    );
    assert_eq!(
        runtime
            .handle(
                &request("/v1/agent/workflows/github-app?tenant_id=t2", true),
                now
            )
            .unwrap()
            .status,
        422
    );
    let response = runtime.handle(&request(path, true), now).unwrap();
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let text = String::from_utf8(response.body).unwrap();
    assert!(!text.contains("foreign-secret"));
    let Value::Object(body) = json::parse(&text).unwrap() else {
        panic!()
    };
    let Value::Array(tasks) = &body["tasks"] else {
        panic!()
    };
    assert_eq!(tasks.len(), 2);
    let Value::Array(runs) = &body["runs"] else {
        panic!()
    };
    assert_eq!(runs.len(), 1);
    let Value::Object(run) = &runs[0] else {
        panic!()
    };
    assert_eq!(
        run["error_class"],
        Value::String("provider_unavailable".into())
    );
    let Value::Object(routes) = &body["route_states"] else {
        panic!()
    };
    assert_eq!(routes["missing_worker"], Value::from(1_u64));
    assert_eq!(routes["active_worker"], Value::from(1_u64));
    let Value::Object(totals) = &body["totals"] else {
        panic!()
    };
    assert_eq!(totals["pending"], Value::from(1_u64));
    assert_eq!(totals["failed"], Value::from(1_u64));
    let Value::Object(failures) = &body["failure_classes"] else {
        panic!()
    };
    assert_eq!(failures["provider_zai"], Value::from(1_u64));
    let response = runtime
        .handle(&request(&format!("{path}&limit=1"), true), now)
        .unwrap();
    assert_eq!(response.status, 200);
    let Value::Object(limited) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    let Value::Array(tasks) = &limited["tasks"] else {
        panic!()
    };
    assert_eq!(tasks.len(), 1);
    assert_eq!(limited["totals"], body["totals"]);
    let response = runtime
        .handle(
            &request("/v1/agent/workflows/github-app?repos=absent/repo", true),
            now,
        )
        .unwrap();
    assert_eq!(response.status, 200);
    let Value::Object(empty) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(empty["tasks"], Value::Array(vec![]));
    probe.batch("UPDATE tasks SET metadata=metadata || jsonb_build_object('large',repeat('x',1048576)) WHERE id='wfmon-a'").unwrap();
    let oversized = runtime.handle(&request(path, true), now).unwrap();
    assert_eq!(oversized.status, 503);
    assert!(
        !String::from_utf8(oversized.body)
            .unwrap()
            .contains("foreign-secret")
    );
    probe.batch("DELETE FROM task_runs WHERE id LIKE 'wfmon-%'; DELETE FROM tasks WHERE id LIKE 'wfmon-%'; DELETE FROM workers WHERE worker_id LIKE 'wfmon-%';").unwrap();
}
fn exercise_analytics_reports<A: codetether_api::postgres::conversation_runtime::Authenticate>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        http::{Header, Request},
        json::{self, Value},
    };
    let mut connection = db.connect();
    connection
        .batch(
            r#"
    INSERT INTO analytics_funnels(id,name,steps,tenant_id) VALUES
    ('report-own','Own','[{"event_type":"report-view"},{"event_type":"report-paid"}]','t1'),
    ('report-foreign','Foreign','[]','t2'),('report-empty','Empty','[]','t1');
    INSERT INTO analytics_identity_map(anonymous_id,user_id,tenant_id) VALUES
    ('report-a','report-user','t1'),('report-b','report-user','t2');
    "#,
        )
        .unwrap();
    connection.query(r#"INSERT INTO analytics_events(id,event_type,anonymous_id,tenant_id,event_time) VALUES
    ('11111111-0000-0000-0000-000000000001','report-view','report-a','t1',$1::timestamptz),
    ('11111111-0000-0000-0000-000000000002','report-view','report-a','t1',$1::timestamptz),
    ('11111111-0000-0000-0000-000000000003','report-view','report-c','t1',$1::timestamptz),
    ('11111111-0000-0000-0000-000000000004','report-paid','report-a','t1',$1::timestamptz),
    ('11111111-0000-0000-0000-000000000005','report-view','report-b','t2',$1::timestamptz),
    ('11111111-0000-0000-0000-000000000006','report-view','report-null',NULL,$1::timestamptz),
    ('11111111-0000-0000-0000-000000000007','report-view','report-old','t1',$1::timestamptz-INTERVAL '20 days');
    "#, &[Some(&now.isoformat())]).unwrap();
    connection.batch(r#"INSERT INTO analytics_touchpoints(anonymous_id,touchpoint_type,event_id,event_type,utm_source) VALUES
    ('report-a','first_touch','11111111-0000-0000-0000-000000000001','report-view','own-source'),
    ('report-b','last_touch','11111111-0000-0000-0000-000000000005','report-view','foreign-secret'),
    ('report-a','conversion_touch','11111111-0000-0000-0000-000000000005','report-view','foreign-event-secret');"#).unwrap();
    let request = |target: &str| Request {
        method: "GET".into(),
        target: target.into(),
        body: vec![],
        trailers: vec![],
        headers: vec![
            Header {
                name: "authorization".into(),
                value: b"Bearer synthetic-test-credential".to_vec(),
            },
            Header {
                name: "x-tenant-id".into(),
                value: b"t2".to_vec(),
            },
        ],
    };
    let read = |target: &str| {
        let response = runtime.handle(&request(target), now).unwrap();
        assert_eq!(
            response.status,
            200,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        let Value::Object(body) =
            json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
        else {
            panic!()
        };
        body
    };
    let path = "/v1/analytics/funnel?funnel_id=report-own";
    let body = read(path);
    assert_eq!(body["total_entered"], Value::from(2_u64));
    assert_eq!(body["total_converted"], Value::from(1_u64));
    assert_eq!(json::encode(&body["overall_conversion_rate"]), "50.00");
    let empty = read("/v1/analytics/funnel?funnel_id=report-empty");
    assert_eq!(empty["steps"], Value::Array(vec![]));
    assert_eq!(empty["total_entered"], Value::from(0_u64));
    assert_eq!(
        runtime
            .handle(
                &request("/v1/analytics/funnel?funnel_id=report-foreign"),
                now
            )
            .unwrap()
            .status,
        404
    );
    assert_eq!(
        runtime
            .handle(&request("/v1/analytics/funnel?days=0"), now)
            .unwrap()
            .status,
        422
    );
    let mut unauth = request(path);
    unauth.headers.clear();
    assert_eq!(runtime.handle(&unauth, now).unwrap().status, 401);
    let mut post = request(path);
    post.method = "POST".into();
    assert_eq!(runtime.handle(&post, now).unwrap().status, 405);
    let attribution = read("/v1/analytics/attribution/report-user");
    assert_eq!(
        attribution["first_touch_source"],
        Value::String("own-source".into())
    );
    assert_eq!(attribution["last_touch_source"], Value::Null);
    assert_eq!(attribution["conversion_source"], Value::Null);
    assert!(!json::encode(&Value::Object(attribution)).contains("foreign"));
    let missing = read("/v1/analytics/attribution/report-missing");
    assert_eq!(missing["first_touch_source"], Value::Null);
    connection.batch(r#"INSERT INTO analytics_conversions(id,event_id,conversion_type,email) VALUES
    ('22222222-0000-0000-0000-000000000001','11111111-0000-0000-0000-000000000001','signup','own@example.test'),
    ('22222222-0000-0000-0000-000000000002','11111111-0000-0000-0000-000000000005','signup','foreign@example.test'),
    ('22222222-0000-0000-0000-000000000003',NULL,'signup','unowned@example.test');"#).unwrap();
    let pending = runtime
        .handle(&request("/v1/analytics/pending-conversions"), now)
        .unwrap();
    assert_eq!(pending.status, 200);
    let Value::Array(rows) = json::parse(std::str::from_utf8(&pending.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(rows.len(), 1);
    assert!(!String::from_utf8(pending.body).unwrap().contains("foreign"));
    let mut mark =
        request("/v1/analytics/mark-forwarded/22222222-0000-0000-0000-000000000001?platform=fb");
    mark.method = "POST".into();
    mark.body = br#"{"receipt":"accepted"}"#.to_vec();
    let response = runtime.handle(&mark, now).unwrap();
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let forwarded = runtime
        .handle(
            &request("/v1/analytics/pending-conversions?platform=fb"),
            now,
        )
        .unwrap();
    assert_eq!(forwarded.status, 200);
    assert_eq!(
        json::parse(std::str::from_utf8(&forwarded.body).unwrap()).unwrap(),
        Value::Array(vec![])
    );
    let unaffected = runtime
        .handle(
            &request("/v1/analytics/pending-conversions?platform=google"),
            now,
        )
        .unwrap();
    assert_eq!(unaffected.status, 200);
    let Value::Array(rows) = json::parse(std::str::from_utf8(&unaffected.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(rows.len(), 1);
    mark.target =
        "/v1/analytics/mark-forwarded/22222222-0000-0000-0000-000000000002?platform=fb".into();
    assert_eq!(runtime.handle(&mark, now).unwrap().status, 404);
    mark.target = "/v1/analytics/mark-forwarded/22222222-0000-0000-0000-000000000003".into();
    assert_eq!(runtime.handle(&mark, now).unwrap().status, 404);
    mark.target =
        "/v1/analytics/mark-forwarded/22222222-0000-0000-0000-000000000001?platform=bad".into();
    assert_eq!(runtime.handle(&mark, now).unwrap().status, 422);
    mark.headers.clear();
    assert_eq!(runtime.handle(&mark, now).unwrap().status, 401);
    let stored=connection.query("SELECT fb_response->>'receipt',x_forwarded::text,google_forwarded::text FROM analytics_conversions WHERE id='22222222-0000-0000-0000-000000000001'",&[]).unwrap();
    assert_eq!(stored.rows[0][0].as_deref(), Some("accepted"));
    assert_eq!(stored.rows[0][1].as_deref(), Some("false"));
    assert_eq!(stored.rows[0][2].as_deref(), Some("false"));
    connection
        .batch("DELETE FROM analytics_conversions WHERE id::text LIKE '22222222-%'")
        .unwrap();
    connection.batch("INSERT INTO analytics_events(event_type,anonymous_id,tenant_id,user_id) VALUES ('test','report-a','t2',NULL),('test','report-a',NULL,NULL),('test','report-a','t1','existing-user')").unwrap();
    let mut identify = request("/v1/analytics/identify");
    identify.method = "POST".into();
    identify.body=br#"{"anonymous_id":"report-a","user_id":"identified-user","workspace_id":"w1","email":"identified@example.test","traits":{"accepted":true}}"#.to_vec();
    let linked = runtime.handle(&identify, now).unwrap();
    assert_eq!(
        linked.status,
        200,
        "{}",
        String::from_utf8_lossy(&linked.body)
    );
    let saved=connection.query("SELECT user_id,workspace_id,email FROM analytics_identity_map WHERE anonymous_id='report-a'",&[]).unwrap();
    assert_eq!(
        saved.rows[0],
        vec![
            Some("identified-user".into()),
            Some("w1".into()),
            Some("identified@example.test".into())
        ]
    );
    let history=connection.query("SELECT COUNT(*)::text FROM analytics_events WHERE anonymous_id='report-a' AND user_id='identified-user' AND workspace_id='w1' AND tenant_id='t1'",&[]).unwrap();
    assert_eq!(history.rows[0][0].as_deref(), Some("3"));
    identify.body =
        br#"{"anonymous_id":"report-a","user_id":"replacement","workspace_id":"w2"}"#.to_vec();
    assert_eq!(runtime.handle(&identify, now).unwrap().status, 409);
    identify.body = br#"{"anonymous_id":"report-b","user_id":"replacement"}"#.to_vec();
    assert_eq!(runtime.handle(&identify, now).unwrap().status, 409);
    let foreign = connection
        .query(
            "SELECT user_id FROM analytics_identity_map WHERE anonymous_id='report-b'",
            &[],
        )
        .unwrap();
    assert_eq!(foreign.rows[0][0].as_deref(), Some("report-user"));
    identify.body = br#"{"anonymous_id":"report-new","workspace_id":"w1"}"#.to_vec();
    assert_eq!(runtime.handle(&identify, now).unwrap().status, 200);
    let new=connection.query("SELECT tenant_id,(workspace_linked_at IS NOT NULL)::text,(user_linked_at IS NULL)::text FROM analytics_identity_map WHERE anonymous_id='report-new'",&[]).unwrap();
    assert_eq!(
        new.rows[0],
        vec![Some("t1".into()), Some("true".into()), Some("true".into())]
    );
    identify.body = br#"{"anonymous_id":"report-a"}"#.to_vec();
    assert_eq!(runtime.handle(&identify, now).unwrap().status, 200);
    let preserved=connection.query("SELECT user_id,workspace_id,email FROM analytics_identity_map WHERE anonymous_id='report-a'",&[]).unwrap();
    assert_eq!(preserved.rows, saved.rows);
    let isolated = connection.query("SELECT COUNT(*)::text FROM analytics_events WHERE anonymous_id='report-a' AND tenant_id IS DISTINCT FROM 't1' AND user_id IS NULL",&[]).unwrap();
    assert_eq!(isolated.rows[0][0].as_deref(), Some("2"));
    let existing = connection.query("SELECT COUNT(*)::text FROM analytics_events WHERE anonymous_id='report-a' AND user_id='existing-user'",&[]).unwrap();
    assert_eq!(existing.rows[0][0].as_deref(), Some("1"));
    identify.headers.clear();
    assert_eq!(runtime.handle(&identify, now).unwrap().status, 401);
    let mut track = request("/v1/analytics/page");
    track.method = "POST".into();
    track.body=br#"{"anonymous_id":"report-track","page_url":"https://example.test/first","utm_source":"first"}"#.to_vec();
    let first = runtime.handle(&track, now).unwrap();
    assert_eq!(
        first.status,
        200,
        "{}",
        String::from_utf8_lossy(&first.body)
    );
    track.target = "/v1/analytics/track".into();
    track.body=br#"{"anonymous_id":"report-track","event_type":"paid","utm_source":"last","conversion_value":12.50,"properties":{"email":"payer@example.test"},"x_click_id":"click-1"}"#.to_vec();
    let paid = runtime.handle(&track, now).unwrap();
    assert_eq!(paid.status, 200, "{}", String::from_utf8_lossy(&paid.body));
    let touches=connection.query("SELECT touchpoint_type,utm_source FROM analytics_touchpoints WHERE anonymous_id='report-track' ORDER BY touchpoint_type",&[]).unwrap();
    assert_eq!(
        touches.rows,
        vec![
            vec![Some("conversion_touch".into()), Some("last".into())],
            vec![Some("first_touch".into()), Some("first".into())],
            vec![Some("last_touch".into()), Some("last".into())]
        ]
    );
    let conversion=connection.query("SELECT c.email,c.x_click_id,c.conversion_value::text,e.tenant_id FROM analytics_conversions c JOIN analytics_events e ON e.id=c.event_id WHERE e.anonymous_id='report-track'",&[]).unwrap();
    assert_eq!(
        conversion.rows,
        vec![vec![
            Some("payer@example.test".into()),
            Some("click-1".into()),
            Some("12.50".into()),
            Some("t1".into())
        ]]
    );
    track.body = br#"{"anonymous_id":"report-b","event_type":"paid"}"#.to_vec();
    assert_eq!(runtime.handle(&track, now).unwrap().status, 409);
    track.body =
        br#"{"anonymous_id":"report-invalid-workspace","event_type":"paid","workspace_id":"w2"}"#
            .to_vec();
    assert_eq!(runtime.handle(&track, now).unwrap().status, 409);
    let rejected=connection.query("SELECT COUNT(*)::text FROM analytics_events WHERE anonymous_id='report-invalid-workspace'",&[]).unwrap();
    assert_eq!(rejected.rows[0][0].as_deref(), Some("0"));
    // A conversion insert failure must roll back event, identity, and touchpoints.
    connection.batch("ALTER TABLE analytics_conversions ADD CONSTRAINT reject_test_email CHECK(email IS DISTINCT FROM 'reject@example.test')").unwrap();
    track.body=br#"{"anonymous_id":"report-rollback","event_type":"paid","properties":{"email":"reject@example.test"}}"#.to_vec();
    assert_eq!(runtime.handle(&track, now).unwrap().status, 503);
    let rolled=connection.query("SELECT ((SELECT COUNT(*) FROM analytics_events WHERE anonymous_id='report-rollback')+(SELECT COUNT(*) FROM analytics_identity_map WHERE anonymous_id='report-rollback')+(SELECT COUNT(*) FROM analytics_touchpoints WHERE anonymous_id='report-rollback'))::text",&[]).unwrap();
    assert_eq!(rolled.rows[0][0].as_deref(), Some("0"));
    connection.batch("ALTER TABLE analytics_conversions DROP CONSTRAINT reject_test_email; DELETE FROM analytics_conversions WHERE event_id IN (SELECT id FROM analytics_events WHERE anonymous_id='report-track');").unwrap();
    connection.batch("DELETE FROM analytics_touchpoints WHERE anonymous_id LIKE 'report-%'; DELETE FROM analytics_events WHERE anonymous_id LIKE 'report-%'; DELETE FROM analytics_identity_map WHERE anonymous_id LIKE 'report-%'; DELETE FROM analytics_funnels WHERE id LIKE 'report-%';").unwrap();
}
fn exercise_crash_reports<A: codetether_api::postgres::conversation_runtime::Authenticate>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{http::Request, json};
    let mut request=Request{method:"POST".into(),target:"/v1/crash-reports".into(),headers:vec![],trailers:vec![],body:br#"{"report_id":"native-crash-test","version":"1.0","os":"linux","arch":"x86_64","timestamp":"2026-01-02T03:04:05Z","error":"panic","backtrace":"first\nsecond","context":{"command":"worker"}}"#.to_vec()};
    let response = runtime.handle(&request, now).unwrap();
    assert_eq!(response.status, 202);
    assert_eq!(
        json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),
        json::parse(r#"{"status":"accepted","persisted":true}"#).unwrap()
    );
    let mut connection = db.connect();
    connection
        .batch(include_str!("../migrations/045_crash_reports.sql"))
        .unwrap();
    let rows=connection.query("SELECT version,os,arch,error,backtrace,context->>'command',(client_ts='2026-01-02T03:04:05Z'::timestamptz)::text FROM crash_reports WHERE report_id='native-crash-test'",&[]).unwrap();
    assert_eq!(
        rows.rows,
        vec![vec![
            Some("1.0".into()),
            Some("linux".into()),
            Some("x86_64".into()),
            Some("panic".into()),
            Some("first\nsecond".into()),
            Some("worker".into()),
            Some("true".into())
        ]]
    );
    request.body =
        br#"{"report_id":"native-crash-invalid-time","timestamp":"bad timestamp","context":{}}"#
            .to_vec();
    assert_eq!(runtime.handle(&request, now).unwrap().status, 202);
    let rows=connection.query("SELECT (client_ts IS NULL)::text,(context IS NULL)::text FROM crash_reports WHERE report_id='native-crash-invalid-time'",&[]).unwrap();
    assert_eq!(
        rows.rows,
        vec![vec![Some("true".into()), Some("true".into())]]
    );
    // No table creation on requests: unavailability is accurately reported.
    connection
        .batch("ALTER TABLE crash_reports RENAME TO crash_reports_test_hidden")
        .unwrap();
    let response = runtime.handle(&request, now).unwrap();
    assert_eq!(response.status, 202);
    assert_eq!(
        json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),
        json::parse(r#"{"status":"accepted","persisted":false}"#).unwrap()
    );
    connection.batch("ALTER TABLE crash_reports_test_hidden RENAME TO crash_reports; DELETE FROM crash_reports WHERE report_id LIKE 'native-crash-%'").unwrap();
    request.body = b"[]".to_vec();
    assert_eq!(runtime.handle(&request, now).unwrap().status, 422);
    request.method = "GET".into();
    assert_eq!(runtime.handle(&request, now).unwrap().status, 405);
}
fn exercise_finops_costs<A: codetether_api::postgres::conversation_runtime::Authenticate>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        http::{Header, Request},
        json::{self, Value},
    };
    let mut connection = db.connect();
    connection.query("INSERT INTO token_usage(tenant_id,provider,model,input_tokens,output_tokens,cost_micro_cents,created_at,project_id) VALUES ('t1','finops-test','model',10,20,1234500,$1::timestamptz,'cost-project'),('t1','finops-test','model',5,10,1000000,$1::timestamptz,NULL),('t2','finops-test','foreign',1000,1000,90000000,$1::timestamptz,NULL),('t1','finops-test','old',1,1,99999999,$1::timestamptz-INTERVAL '60 days',NULL),('t1','finops-test','future',1,1,99999999,$1::timestamptz+INTERVAL '1 day',NULL)",&[Some(&now.isoformat())]).unwrap();
    connection.query("INSERT INTO daily_cost_snapshots(tenant_id,snapshot_date,provider,model,request_count,total_input_tokens,total_output_tokens,total_cost_micro_cents) VALUES ('t1',($1::timestamptz AT TIME ZONE 'UTC')::date-1,'finops-test','model',3,30,60,3456700),('t1',($1::timestamptz AT TIME ZONE 'UTC')::date,'finops-test','model',99,999,999,99999999),('t2',($1::timestamptz AT TIME ZONE 'UTC')::date-1,'finops-test','model',99,999,999,99999999)",&[Some(&now.isoformat())]).unwrap();
    let request = |target: &str| Request {
        method: "GET".into(),
        target: target.into(),
        body: vec![],
        trailers: vec![],
        headers: vec![
            Header {
                name: "authorization".into(),
                value: b"Bearer synthetic-test-credential".to_vec(),
            },
            Header {
                name: "x-tenant-id".into(),
                value: b"t2".to_vec(),
            },
        ],
    };
    let read = |target: &str| {
        let r = runtime.handle(&request(target), now).unwrap();
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
        let Value::Array(rows) = json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap() else {
            panic!()
        };
        rows
    };
    // Recent usage includes historical and future-dated ledger entries, but never another tenant.
    let recent = read("/v1/token-billing/usage/recent");
    assert_eq!(recent.len(), 4);
    let Value::Object(first) = &recent[0] else { panic!() };
    assert_eq!(first["model"], Value::String("future".into()));
    let Value::Object(second) = &recent[1] else { panic!() };
    let Value::Object(third) = &recent[2] else { panic!() };
    assert_eq!(json::encode(&second["cost_dollars"]).parse::<f64>().unwrap(), 1.0);
    assert_eq!(json::encode(&third["cost_dollars"]).parse::<f64>().unwrap(), 1.2345);
    assert_eq!(third["input_tokens"], Value::from(10_u64));
    assert_eq!(third["output_tokens"], Value::from(20_u64));
    assert_eq!(third["user_id"], Value::Null);
    assert!(!third.contains_key("tenant_id"));
    assert_eq!(read("/v1/token-billing/usage/recent?limit=1"), vec![recent[0].clone()]);
    for query in ["limit=0", "limit=501", "limit=-1", "limit=1&limit=2", "user_id=foreign"] {
        assert_eq!(runtime.handle(&request(&format!("/v1/token-billing/usage/recent?{query}")), now).unwrap().status, 422);
    }
    let mut bad_method = request("/v1/token-billing/usage/recent");
    bad_method.method = "POST".into();
    assert_eq!(runtime.handle(&bad_method, now).unwrap().status, 405);
    bad_method.method = "GET".into();
    bad_method.headers.clear();
    assert_eq!(runtime.handle(&bad_method, now).unwrap().status, 401);
    connection.batch("UPDATE tenants SET token_balance_micro_cents=1234500,monthly_spend_limit_cents=0 WHERE id='t1'; INSERT INTO token_usage(tenant_id,provider,model,input_tokens,output_tokens,reasoning_tokens,cache_read_tokens,cache_write_tokens,cost_micro_cents,base_cost_micro_cents,created_at) VALUES ('t1','summary-test','one',10,20,3,4,5,1234500,1000000,'2024-02-01T00:00:00Z'),('t1','summary-test','two',1,2,0,0,0,1000000,500000,'2024-02-29T23:59:59Z'),('t1','summary-test','excluded',1,2,0,0,0,99999999,99999999,'2024-03-01T00:00:00Z'),('t1','summary-test','excluded',1,2,0,0,0,99999999,99999999,'2024-01-31T23:59:59Z'),('t2','summary-test','foreign',1,2,0,0,0,99999999,99999999,'2024-02-15T00:00:00Z');").unwrap();
    let summary_request = request("/v1/token-billing/usage/summary?month=2024-02");
    let response = runtime.handle(&summary_request, now).unwrap();
    assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
    let Value::Object(summary) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else { panic!() };
    assert_eq!(summary["tenant_id"], Value::String("t1".into()));
    assert_eq!(summary["month"], Value::String("2024-02-01T00:00:00+00:00".into()));
    assert_eq!(json::encode(&summary["monthly_limit_dollars"]).parse::<f64>().unwrap(), 0.0);
    assert_eq!(json::encode(&summary["balance_dollars"]).parse::<f64>().unwrap(), 1.2345);
    let Value::Object(totals) = &summary["totals"] else { panic!() };
    assert_eq!(totals["request_count"], Value::from(2_u64));
    assert_eq!(totals["input_tokens"], Value::from(11_u64));
    assert_eq!(totals["reasoning_tokens"], Value::from(3_u64));
    assert_eq!(totals["cache_read_tokens"], Value::from(4_u64));
    assert_eq!(totals["cache_write_tokens"], Value::from(5_u64));
    assert_eq!(json::encode(&totals["cost_dollars"]).parse::<f64>().unwrap(), 2.2345);
    assert_eq!(json::encode(&totals["base_cost_dollars"]).parse::<f64>().unwrap(), 1.5);
    let Value::Array(models) = &summary["by_model"] else { panic!() };
    assert_eq!(models.len(), 2);
    let Value::Object(model) = &models[0] else { panic!() };
    assert_eq!(model["model"], Value::String("one".into()));
    assert_eq!(model["total_tokens"], Value::from(33_u64));
    let empty = runtime.handle(&request("/v1/token-billing/usage/summary?month=2050-12"), now).unwrap();
    assert_eq!(empty.status, 200);
    let Value::Object(empty) = json::parse(std::str::from_utf8(&empty.body).unwrap()).unwrap() else { panic!() };
    assert_eq!(empty["by_model"], Value::Array(vec![]));
    assert_eq!(runtime.handle(&request("/v1/token-billing/usage/summary"), now).unwrap().status, 200);
    for query in ["month=2024-13", "month=0000-01", "month=2024-2", "month=2024-02&month=2024-03", "tenant_id=t2", "month=%F0%9F%98%80"] {
        assert_eq!(runtime.handle(&request(&format!("/v1/token-billing/usage/summary?{query}")), now).unwrap().status, 400);
    }
    connection.batch("DELETE FROM token_usage WHERE provider='summary-test'; UPDATE tenants SET token_balance_micro_cents=0,monthly_spend_limit_cents=NULL WHERE id='t1';").unwrap();
    connection.batch("UPDATE tenants SET monthly_spend_limit_cents=9876,monthly_spend_alert_cents=1234 WHERE id='t2'").unwrap();
    let set_limit = |body: &str| {
        let mut r = request("/v1/token-billing/config/spending-limit");
        r.method = "PUT".into();
        r.body = body.as_bytes().to_vec();
        runtime.handle(&r, now).unwrap()
    };
    for (body, expected) in [(r#"{"monthly_limit_cents":0,"monthly_alert_cents":0}"#, Some(0.0)), (r#"{"monthly_limit_cents":1234,"monthly_alert_cents":1000}"#, Some(12.34)), (r#"{"monthly_limit_cents":2147483647}"#, Some(21474836.47)), ("{}", None)] {
        let response = set_limit(body);
        assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
        let Value::Object(result) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else { panic!() };
        match expected {
            Some(value) => assert_eq!(json::encode(&result["monthly_limit_dollars"]).parse::<f64>().unwrap(), value),
            None => assert_eq!(result["monthly_limit_dollars"], Value::Null),
        }
    }
    for body in [r#"{"monthly_limit_cents":-1}"#, r#"{"monthly_limit_cents":2147483648}"#, r#"{"monthly_limit_cents":1.2}"#, r#"{"monthly_alert_cents":true}"#, r#"{"tenant_id":"t2"}"#] {
        assert_eq!(set_limit(body).status, 422);
    }
    let values = connection.query("SELECT monthly_spend_limit_cents::text,monthly_spend_alert_cents::text FROM tenants WHERE id='t2'", &[]).unwrap();
    assert_eq!(values.rows[0], vec![Some("9876".into()),Some("1234".into())]);
    let values = connection.query("SELECT monthly_spend_limit_cents::text,monthly_spend_alert_cents::text FROM tenants WHERE id='t1'", &[]).unwrap();
    assert_eq!(values.rows[0], vec![None,None]);
    connection.batch("UPDATE tenants SET monthly_spend_limit_cents=NULL,monthly_spend_alert_cents=NULL WHERE id='t2'").unwrap();
    let configure = |body: &str| {
        let mut r = request("/v1/token-billing/config/billing-model");
        r.method = "PUT".into();
        r.body = body.as_bytes().to_vec();
        runtime.handle(&r, now).unwrap()
    };
    for model in ["prepaid", "metered", "subscription"] {
        let response = configure(&format!(r#"{{"billing_model":"{model}","monthly_limit_cents":500,"monthly_alert_cents":300,"markup_percent":12.34}}"#));
        assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
        let Value::Object(result) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else { panic!() };
        assert_eq!(result["billing_model"], Value::String(model.into()));
        let values = connection.query("SELECT billing_model,monthly_spend_limit_cents::text,monthly_spend_alert_cents::text,token_markup_percent::text FROM tenants WHERE id='t1'", &[]).unwrap();
        assert_eq!(values.rows[0], vec![Some(model.into()),Some("500".into()),Some("300".into()),Some("12.34".into())]);
    }
    for body in ["{}", r#"{"billing_model":"unknown"}"#, r#"{"billing_model":"prepaid","markup_percent":100.01}"#, r#"{"billing_model":"prepaid","markup_percent":-1}"#, r#"{"billing_model":"prepaid","markup_percent":null}"#, r#"{"billing_model":"prepaid","monthly_limit_cents":2147483648}"#, r#"{"billing_model":"prepaid","tenant_id":"t2"}"#] {
        assert_eq!(configure(body).status, 422);
    }
    assert_eq!(configure(r#"{"billing_model":"subscription"}"#).status, 200);
    let values = connection.query("SELECT monthly_spend_limit_cents::text,monthly_spend_alert_cents::text,token_markup_percent::text FROM tenants WHERE id='t1'", &[]).unwrap();
    assert_eq!(values.rows[0], vec![None,None,Some("0.00".into())]);
    let values = connection.query("SELECT monthly_spend_limit_cents::text,monthly_spend_alert_cents::text,token_markup_percent::text FROM tenants WHERE id='t2'", &[]).unwrap();
    assert_eq!(values.rows[0], vec![None,None,Some("0.00".into())]);
    connection.batch("INSERT INTO model_pricing(provider,model,input_cost_per_m,output_cost_per_m,cache_read_cost_per_m,cache_write_cost_per_m,reasoning_cost_per_m,is_active) VALUES ('pricing-test','b',1.23,4.56,NULL,NULL,NULL,TRUE),('pricing-test','a',1,2,0,0,0,TRUE),('pricing-test','hidden',9,9,9,9,9,FALSE)").unwrap();
    let prices = read("/v1/token-billing/pricing?provider=pricing-test");
    assert_eq!(prices.len(), 2);
    let Value::Object(first) = &prices[0] else { panic!() };
    let Value::Object(second) = &prices[1] else { panic!() };
    assert_eq!(first["model"], Value::String("a".into()));
    assert_eq!(json::encode(&first["reasoning_cost_per_m"]).parse::<f64>().unwrap(), 0.0);
    assert_eq!(second["reasoning_cost_per_m"], Value::Null);
    assert_eq!(json::encode(&second["input_cost_per_m"]).parse::<f64>().unwrap(), 1.23);
    assert_eq!(json::encode(&second["cache_read_cost_per_m"]).parse::<f64>().unwrap(), 0.0);
    assert!(read("/v1/token-billing/pricing?provider=nonexistent-pricing-test").is_empty());
    assert!(read("/v1/token-billing/pricing").len() >= 2);
    assert_eq!(read("/v1/token-billing/pricing?provider="), read("/v1/token-billing/pricing"));
    for query in ["provider=a&provider=b", "provider=%00", "unexpected=x"] {
        assert_eq!(runtime.handle(&request(&format!("/v1/token-billing/pricing?{query}")),now).unwrap().status, 422);
    }
    let mut anonymous = request("/v1/token-billing/pricing");
    anonymous.headers.clear();
    assert_eq!(runtime.handle(&anonymous,now).unwrap().status, 401);
    let save_price = |body: &str| {
        let mut r = request("/v1/token-billing/pricing"); r.method = "PUT".into(); r.body = body.as_bytes().to_vec();
        runtime.handle(&r,now).unwrap()
    };
    let id = first["id"].clone();
    assert_eq!(save_price(r#"{"provider":"pricing-test","model":"a","input_cost_per_m":0.000001,"output_cost_per_m":999999.999999,"reasoning_cost_per_m":0}"#).status,200);
    let updated = read("/v1/token-billing/pricing?provider=pricing-test");
    let Value::Object(updated) = &updated[0] else { panic!() };
    assert_eq!(updated["id"],id);
    assert_eq!(json::encode(&updated["input_cost_per_m"]).parse::<f64>().unwrap(),0.000001);
    assert_eq!(json::encode(&updated["output_cost_per_m"]).parse::<f64>().unwrap(),999999.999999);
    assert_eq!(save_price(r#"{"provider":"pricing-test","model":"new","input_cost_per_m":1.234567,"output_cost_per_m":2}"#).status,200);
    assert_eq!(read("/v1/token-billing/pricing?provider=pricing-test").len(),3);
    assert_eq!(save_price(r#"{"provider":"pricing-test","model":"hidden","input_cost_per_m":1,"output_cost_per_m":2}"#).status,200);
    assert_eq!(read("/v1/token-billing/pricing?provider=pricing-test").len(),3); // Update preserves inactive status.
    for body in [r#"{"provider":"pricing-test","model":"a","input_cost_per_m":1000000,"output_cost_per_m":2}"#, r#"{"provider":"pricing-test","model":"a","input_cost_per_m":-1,"output_cost_per_m":2}"#, r#"{"provider":"pricing-test","model":"a","input_cost_per_m":1}"#, r#"{"provider":"","model":"a","input_cost_per_m":1,"output_cost_per_m":2}"#] {
        assert_eq!(save_price(body).status,422);
    }
    let mut denied = request("/v1/token-billing/pricing"); denied.method="PUT".into(); denied.body=br#"{"provider":"pricing-test","model":"a","input_cost_per_m":1,"output_cost_per_m":2}"#.to_vec(); denied.headers.clear();
    assert_eq!(runtime.handle(&denied,now).unwrap().status,401);
    connection.batch("DELETE FROM model_pricing WHERE provider='pricing-test'").unwrap();
    connection.batch("UPDATE tenants SET token_balance_micro_cents=1234500,tokens_as_of=NULL WHERE id='t1'").unwrap();
    let add_credit = |body: &str| {
        let mut r = request("/v1/token-billing/credits"); r.method="POST".into(); r.body=body.as_bytes().to_vec();
        runtime.handle(&r,now).unwrap()
    };
    for (body, expected) in [(r#"{"amount_cents":100}"#,2.2345),(r#"{"amount_cents":2000}"#,22.2345)] {
        let response=add_credit(body); assert_eq!(response.status,200);
        let Value::Object(result)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else {panic!()};
        assert_eq!(json::encode(&result["new_balance_dollars"]).parse::<f64>().unwrap(),expected);
    }
    for body in ["{}",r#"{"amount_cents":99}"#,r#"{"amount_cents":-100}"#,r#"{"amount_cents":100.5}"#,r#"{"amount_cents":2147483648}"#,r#"{"amount_cents":100,"tenant_id":"t2"}"#] {
        assert_eq!(add_credit(body).status,422);
    }
    let row=connection.query("SELECT token_balance_micro_cents::text,(tokens_as_of IS NOT NULL)::text FROM tenants WHERE id='t1'",&[]).unwrap();
    assert_eq!(row.rows[0],vec![Some("22234500".into()),Some("true".into())]);
    let row=connection.query("SELECT token_balance_micro_cents::text FROM tenants WHERE id='t2'",&[]).unwrap();
    assert_eq!(row.rows[0],vec![Some("0".into())]);
    connection.batch("UPDATE tenants SET token_balance_micro_cents=9223372036854775807,tokens_as_of=NULL WHERE id='t1'").unwrap();
    assert_eq!(add_credit(r#"{"amount_cents":100}"#).status,503);
    let row=connection.query("SELECT token_balance_micro_cents::text,tokens_as_of::text FROM tenants WHERE id='t1'",&[]).unwrap();
    assert_eq!(row.rows[0],vec![Some("9223372036854775807".into()),None]);
    connection.batch("UPDATE tenants SET token_balance_micro_cents=0 WHERE id='t1'").unwrap();
    let budget = || {
        let response=runtime.handle(&request("/v1/token-billing/budget"),now).unwrap();
        assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
        let Value::Object(result)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else {panic!()}; result
    };
    connection.batch("UPDATE tenants SET billing_model='prepaid',token_balance_micro_cents=0,monthly_spend_limit_cents=NULL WHERE id='t1'").unwrap();
    assert_eq!(budget()["allowed"],Value::Bool(false));
    connection.batch("UPDATE tenants SET token_balance_micro_cents=1234500 WHERE id='t1'").unwrap();
    let result=budget();
    assert_eq!(result["allowed"],Value::Bool(true));
    assert_eq!(json::encode(&result["balance_dollars"]).parse::<f64>().unwrap(),1.2345);
    assert_eq!(result["monthly_limit_dollars"],Value::Null);
    connection.batch("UPDATE tenants SET billing_model='subscription',monthly_spend_limit_cents=0 WHERE id='t1'; INSERT INTO token_usage(tenant_id,provider,model,cost_micro_cents,created_at) VALUES ('t1','budget-test','model',1000000,NOW())").unwrap();
    let result=budget();
    assert_eq!(result["allowed"],Value::Bool(false));
    assert_eq!(json::encode(&result["monthly_limit_dollars"]).parse::<f64>().unwrap(),0.0);
    assert_eq!(result["billing_model"],Value::String("subscription".into()));
    let expected=connection.query("SELECT COALESCE(SUM(cost_micro_cents),0)::text FROM token_usage WHERE tenant_id='t1' AND created_at>=date_trunc('month',NOW() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'",&[]).unwrap();
    assert_eq!(json::encode(&result["monthly_spend_dollars"]).parse::<f64>().unwrap(),expected.rows[0][0].as_ref().unwrap().parse::<f64>().unwrap()/1000000.0);
    let mut invalid=request("/v1/token-billing/budget?tenant_id=t2");
    assert_eq!(runtime.handle(&invalid,now).unwrap().status,422);
    invalid.target="/v1/token-billing/budget".into();invalid.headers.clear();
    assert_eq!(runtime.handle(&invalid,now).unwrap().status,401);
    connection.batch("DELETE FROM token_usage WHERE provider='budget-test'; UPDATE tenants SET billing_model='subscription',token_balance_micro_cents=0,monthly_spend_limit_cents=NULL WHERE id='t1'").unwrap();
    let breakdown = read("/v1/finops/cost-breakdown");
    assert_eq!(breakdown.len(), 1);
    let Value::Object(row) = &breakdown[0] else {
        panic!()
    };
    assert_eq!(row["dimension"], Value::String("finops-test/model".into()));
    assert_eq!(row["cost_micro_cents"], Value::from(2234500_u64));
    assert_eq!(json::encode(&row["cost_dollars"]), "2.23");
    assert_eq!(row["input_tokens"], Value::from(15_u64));
    assert_eq!(read("/v1/finops/cost-breakdown?group_by=project").len(), 2);
    for group in ["user", "environment", "day"] {
        assert_eq!(
            read(&format!("/v1/finops/cost-breakdown?group_by={group}")).len(),
            1
        );
    }
    let trend = read("/v1/finops/cost-trend");
    assert_eq!(trend.len(), 2);
    let Value::Object(yesterday) = &trend[0] else {
        panic!()
    };
    let Value::Object(today) = &trend[1] else {
        panic!()
    };
    assert_eq!(yesterday["cost_micro_cents"], Value::from(3456700_u64));
    assert_eq!(today["cost_micro_cents"], Value::from(2234500_u64));
    assert_eq!(json::encode(&today["cost_dollars"]), "2.2345");
    assert_eq!(today["tokens"], Value::from(45_u64));
    let mut denied = request("/v1/finops/cost-trend");
    denied.headers.clear();
    assert_eq!(runtime.handle(&denied, now).unwrap().status, 401);
    assert_eq!(
        runtime
            .handle(&request("/v1/finops/cost-trend?days=366"), now)
            .unwrap()
            .status,
        422
    );
    connection.batch("DELETE FROM token_usage WHERE provider='finops-test'; DELETE FROM daily_cost_snapshots WHERE provider='finops-test';").unwrap();
    assert!(read("/v1/finops/cost-breakdown").is_empty());
    assert!(read("/v1/finops/cost-trend").is_empty());
    connection.batch("INSERT INTO cost_alerts(id,tenant_id,alert_type,severity,title,message) VALUES (900001,'t1','test','critical','alert-test','own'),(900002,'t1','test','warning','alert-test','own'),(900003,'t2','test','critical','alert-test','foreign')").unwrap();
    let summary = |runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>| {
        let response = runtime
            .handle(&request("/v1/finops/alerts/summary"), now)
            .unwrap();
        assert_eq!(response.status, 200);
        let Value::Object(row) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
        else {
            panic!()
        };
        row
    };
    let counts = summary(runtime);
    assert_eq!(counts["total"], Value::from(2_u64));
    assert_eq!(counts["critical"], Value::from(1_u64));
    assert_eq!(counts["warning"], Value::from(1_u64));
    assert_eq!(counts["info"], Value::from(0_u64));
    assert_eq!(read("/v1/finops/alerts?limit=1").len(), 1);
    assert_eq!(read("/v1/finops/alerts?unacknowledged_only=true").len(), 2);
    let mut ack = request("/v1/finops/alerts/900001/acknowledge");
    ack.method = "POST".into();
    assert_eq!(runtime.handle(&ack, now).unwrap().status, 200);
    let stored=connection.query("SELECT acknowledged::text,acknowledged_by,(acknowledged_at IS NOT NULL)::text FROM cost_alerts WHERE id=900001",&[]).unwrap();
    assert_eq!(stored.rows[0][0].as_deref(), Some("true"));
    assert!(stored.rows[0][1].as_deref().is_some_and(|s| !s.is_empty()));
    assert_eq!(stored.rows[0][2].as_deref(), Some("true"));
    assert_eq!(summary(runtime)["total"], Value::from(1_u64));
    assert_eq!(read("/v1/finops/alerts?unacknowledged_only=true").len(), 1);
    assert_eq!(read("/v1/finops/alerts").len(), 2);
    ack.target = "/v1/finops/alerts/900003/acknowledge".into();
    assert_eq!(runtime.handle(&ack, now).unwrap().status, 404);
    ack.target = "/v1/finops/alerts/not-an-id/acknowledge".into();
    assert_eq!(runtime.handle(&ack, now).unwrap().status, 422);
    assert_eq!(
        runtime
            .handle(&request("/v1/finops/alerts?limit=501"), now)
            .unwrap()
            .status,
        422
    );
    ack.headers.clear();
    assert_eq!(runtime.handle(&ack, now).unwrap().status, 401);
    connection
        .batch("DELETE FROM cost_alerts WHERE title='alert-test'")
        .unwrap();
    assert_eq!(summary(runtime)["total"], Value::from(0_u64));
    connection.batch("INSERT INTO cost_recommendations(id,tenant_id,recommendation_type,title,description,estimated_savings_percent,estimated_savings_cents) VALUES (910001,'t1','test','recommendation-test','own',10,1250),(910002,'t1','test','recommendation-test','own',20,2550),(910003,'t2','test','recommendation-test','foreign',99,99999)").unwrap();
    let recommendations = read("/v1/finops/recommendations");
    assert_eq!(recommendations.len(), 2);
    let Value::Object(first) = &recommendations[0] else {
        panic!()
    };
    assert_eq!(first["id"], Value::from(910002_u64));
    assert_eq!(first["estimated_savings_cents"], Value::from(2550_u64));
    assert_eq!(
        json::encode(&first["estimated_savings_dollars"])
            .parse::<f64>()
            .unwrap(),
        25.5
    );
    assert!(read("/v1/finops/recommendations?status=dismissed").is_empty());
    let mut dismiss = request("/v1/finops/recommendations/910002/dismiss");
    dismiss.method = "POST".into();
    dismiss.body = br#"{"reason":"not applicable"}"#.to_vec();
    assert_eq!(runtime.handle(&dismiss, now).unwrap().status, 200);
    let saved = connection
        .query(
            "SELECT status,dismissed_reason FROM cost_recommendations WHERE id=910002",
            &[],
        )
        .unwrap();
    assert_eq!(
        saved.rows[0],
        vec![Some("dismissed".into()), Some("not applicable".into())]
    );
    assert_eq!(read("/v1/finops/recommendations").len(), 1);
    assert_eq!(read("/v1/finops/recommendations?status=dismissed").len(), 1);
    dismiss.target = "/v1/finops/recommendations/910003/dismiss".into();
    assert_eq!(runtime.handle(&dismiss, now).unwrap().status, 404);
    dismiss.target = "/v1/finops/recommendations/910001/dismiss".into();
    dismiss.body = br#"{"reason":true}"#.to_vec();
    assert_eq!(runtime.handle(&dismiss, now).unwrap().status, 422);
    dismiss.body = b"{}".to_vec();
    assert_eq!(runtime.handle(&dismiss, now).unwrap().status, 200);
    dismiss.headers.clear();
    assert_eq!(runtime.handle(&dismiss, now).unwrap().status, 401);
    assert_eq!(
        runtime
            .handle(&request("/v1/finops/recommendations?status=invalid"), now)
            .unwrap()
            .status,
        422
    );
    connection
        .batch("DELETE FROM cost_recommendations WHERE title='recommendation-test'")
        .unwrap();
    connection.query("INSERT INTO token_usage(tenant_id,provider,model,input_tokens,output_tokens,cost_micro_cents,created_at) SELECT 't1','anthropic','claude-opus-4-6',1000,100,CASE WHEN n<=200 THEN 100000 ELSE 10000000 END,$1::timestamptz FROM generate_series(1,206) n",&[Some(&now.isoformat())]).unwrap();
    let mut generate = request("/v1/finops/recommendations/generate");
    generate.method = "POST".into();
    let response = runtime.handle(&generate, now).unwrap();
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let Value::Object(generated) =
        json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(generated["generated_count"], Value::from(3_u64));
    let stored=connection.query("SELECT recommendation_type,estimated_savings_cents::text FROM cost_recommendations WHERE tenant_id='t1' ORDER BY recommendation_type",&[]).unwrap();
    assert_eq!(
        stored.rows,
        vec![
            vec![Some("cache_optimization".into()), Some("1200".into())],
            vec![Some("model_downgrade".into()), Some("6400".into())],
            vec![Some("prompt_reduction".into()), Some("3000".into())]
        ]
    );
    connection.batch("UPDATE model_pricing SET output_cost_per_m=0 WHERE provider='anthropic' AND model='claude-opus-4-6'; DELETE FROM cost_recommendations WHERE tenant_id='t1'").unwrap();
    let zero_price = runtime.handle(&generate, now).unwrap();
    assert_eq!(zero_price.status, 200);
    let Value::Object(zero_price) =
        json::parse(std::str::from_utf8(&zero_price.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(zero_price["generated_count"], Value::from(2_u64));
    connection.batch("UPDATE model_pricing SET output_cost_per_m=75 WHERE provider='anthropic' AND model='claude-opus-4-6'").unwrap();
    // Fail one class of insertion and ensure the other classes do not partially commit.
    connection.batch("DELETE FROM cost_recommendations WHERE tenant_id='t1'; ALTER TABLE cost_recommendations ADD CONSTRAINT reject_prompt_test CHECK(recommendation_type!='prompt_reduction')").unwrap();
    assert_eq!(runtime.handle(&generate, now).unwrap().status, 503);
    assert!(read("/v1/finops/recommendations").is_empty());
    connection.batch("ALTER TABLE cost_recommendations DROP CONSTRAINT reject_prompt_test; DELETE FROM token_usage WHERE tenant_id='t1' AND provider='anthropic' AND model='claude-opus-4-6';").unwrap();
    let empty = runtime.handle(&generate, now).unwrap();
    assert_eq!(empty.status, 200);
    let Value::Object(empty) = json::parse(std::str::from_utf8(&empty.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(empty["generated_count"], Value::from(0_u64));
    generate.target = "/v1/finops/recommendations/generate?lookback_days=6".into();
    assert_eq!(runtime.handle(&generate, now).unwrap().status, 422);
    generate.headers.clear();
    assert_eq!(runtime.handle(&generate, now).unwrap().status, 401);
    connection.query("INSERT INTO token_usage(tenant_id,provider,model,input_tokens,output_tokens,reasoning_tokens,cost_micro_cents,base_cost_micro_cents,created_at) VALUES ('t1','snapshot-test','model',10,1,1,100,80,(date_trunc('day',$1::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')-INTERVAL '1 day'),('t1','snapshot-test','model',20,2,3,200,170,(date_trunc('day',$1::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')-INTERVAL '1 second'),('t1','snapshot-test','excluded',100,100,100,9999,9999,date_trunc('day',$1::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'),('t2','snapshot-test','model',100,100,100,9999,9999,$1::timestamptz-INTERVAL '1 day')",&[Some(&now.isoformat())]).unwrap();
    let mut snapshot = request("/v1/finops/snapshots/build");
    snapshot.method = "POST".into();
    for _ in 0..2 {
        let response = runtime.handle(&snapshot, now).unwrap();
        assert_eq!(
            response.status,
            200,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        let Value::Object(response) =
            json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(response["snapshots_created"], Value::from(1_u64));
    }
    let saved=connection.query("SELECT request_count::text,total_input_tokens::text,total_output_tokens::text,total_reasoning_tokens::text,total_cost_micro_cents::text,total_base_cost_micro_cents::text,avg_tokens_per_request::text FROM daily_cost_snapshots WHERE provider='snapshot-test'",&[]).unwrap();
    assert_eq!(
        saved.rows,
        vec![vec![
            Some("2".into()),
            Some("30".into()),
            Some("3".into()),
            Some("4".into()),
            Some("300".into()),
            Some("250".into()),
            Some("18.50".into())
        ]]
    );
    snapshot.target = "/v1/finops/snapshots/build?snapshot_date=2025-02-29".into();
    assert_eq!(runtime.handle(&snapshot, now).unwrap().status, 422);
    snapshot.target = "/v1/finops/snapshots/build?snapshot_date=2000-01-01".into();
    let response = runtime.handle(&snapshot, now).unwrap();
    assert_eq!(response.status, 200);
    let Value::Object(response) =
        json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(response["snapshots_created"], Value::from(0_u64));
    snapshot.headers.clear();
    assert_eq!(runtime.handle(&snapshot, now).unwrap().status, 401);
    connection.batch("DELETE FROM token_usage WHERE provider='snapshot-test'; DELETE FROM daily_cost_snapshots WHERE provider='snapshot-test'").unwrap();
    let forecast_time = codetether_api::timestamp::Timestamp::from_value(&Value::String(
        "2024-02-15T12:00:00Z".into(),
    ))
    .unwrap();
    connection.batch("INSERT INTO daily_cost_snapshots(tenant_id,snapshot_date,provider,model,total_cost_micro_cents) VALUES ('t1','2024-02-01','forecast-test','model',1000000),('t1','2024-02-02','forecast-test','model',2000000),('t1','2024-02-03','forecast-test','model',3000000),('t1','2024-02-15','forecast-test','model',999000000),('t1','2024-02-16','forecast-test','model',999000000),('t1','2024-01-01','forecast-test','model',29000000),('t2','2024-02-01','forecast-test','model',999000000); INSERT INTO token_usage(tenant_id,provider,model,cost_micro_cents,created_at) VALUES ('t1','forecast-test','model',6000000,'2024-02-15T10:00:00Z'),('t1','forecast-test','model',999000000,'2024-02-15T13:00:00Z'),('t2','forecast-test','model',999000000,'2024-02-15T10:00:00Z');").unwrap();
    let forecast = |time: &codetether_api::timestamp::Timestamp| {
        let response = runtime
            .handle(&request("/v1/finops/forecast"), time)
            .unwrap();
        assert_eq!(
            response.status,
            200,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        let Value::Object(row) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
        else {
            panic!()
        };
        row
    };
    let report = forecast(&forecast_time);
    assert_eq!(report["days_in_period"], Value::from(29_u64));
    assert_eq!(report["days_elapsed"], Value::from(15_u64));
    assert_eq!(
        json::encode(&report["projected_cost_dollars"])
            .parse::<f64>()
            .unwrap(),
        87.0
    );
    assert_eq!(
        json::encode(&report["daily_average_dollars"])
            .parse::<f64>()
            .unwrap(),
        3.0
    );
    assert_eq!(
        json::encode(&report["pct_change_vs_last_period"])
            .parse::<f64>()
            .unwrap(),
        200.0
    );
    assert_eq!(report["confidence"], Value::String("high".into()));
    assert_eq!(report["trend"], Value::String("increasing".into()));
    connection.batch("UPDATE daily_cost_snapshots SET total_cost_micro_cents=9000000 WHERE tenant_id='t1' AND provider='forecast-test' AND snapshot_date IN ('2024-02-01','2024-02-02')").unwrap();
    assert_eq!(
        forecast(&forecast_time)["trend"],
        Value::String("decreasing".into())
    );
    for (date, confidence) in [
        ("2024-02-06T12:00:00Z", "low"),
        ("2024-02-07T12:00:00Z", "medium"),
        ("2024-02-14T12:00:00Z", "high"),
    ] {
        let time =
            codetether_api::timestamp::Timestamp::from_value(&Value::String(date.into())).unwrap();
        assert_eq!(
            forecast(&time)["confidence"],
            Value::String(confidence.into())
        );
    }
    let empty_time = codetether_api::timestamp::Timestamp::from_value(&Value::String(
        "2050-12-31T12:00:00Z".into(),
    ))
    .unwrap();
    let empty = forecast(&empty_time);
    assert_eq!(empty["days_in_period"], Value::from(31_u64));
    assert_eq!(empty["confidence"], Value::String("low".into()));
    assert_eq!(empty["trend"], Value::String("stable".into()));
    assert_eq!(empty["pct_change_vs_last_period"], Value::Null);
    assert_eq!(
        json::encode(&empty["projected_cost_dollars"])
            .parse::<f64>()
            .unwrap(),
        0.0
    );
    connection.batch("DELETE FROM token_usage WHERE provider='forecast-test'; DELETE FROM daily_cost_snapshots WHERE provider='forecast-test'").unwrap();
    connection.batch("INSERT INTO budget_policies(tenant_id,name,hard_limit_cents) VALUES ('t2','policy-test',9999)").unwrap();
    let mut policy = request("/v1/finops/policies");
    policy.method = "POST".into();
    policy.body =
        br#"{"name":"policy-test","hard_limit_cents":0,"action_on_hard":"block"}"#.to_vec();
    let first = runtime.handle(&policy, now).unwrap();
    assert_eq!(
        first.status,
        201,
        "{}",
        String::from_utf8_lossy(&first.body)
    );
    let Value::Object(first) = json::parse(std::str::from_utf8(&first.body).unwrap()).unwrap()
    else {
        panic!()
    };
    let rows = read("/v1/finops/policies");
    assert_eq!(rows.len(), 1);
    let Value::Object(row) = &rows[0] else {
        panic!()
    };
    assert_eq!(row["hard_limit_cents"], Value::from(0_u64));
    assert_eq!(row["scope"], Value::String("tenant".into()));
    assert_eq!(row["period"], Value::String("monthly".into()));
    policy.body=br#"{"name":"policy-test","soft_limit_cents":100,"hard_limit_cents":200,"scope":"project","scope_filter":"project-a","period":"weekly","action_on_soft":"alert+webhook","action_on_hard":"throttle","webhook_url":"https://example.test/hook"}"#.to_vec();
    let updated = runtime.handle(&policy, now).unwrap();
    assert_eq!(updated.status, 201);
    let Value::Object(updated) = json::parse(std::str::from_utf8(&updated.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(updated["id"], first["id"]);
    let stored=connection.query("SELECT hard_limit_cents::text,scope,scope_filter,period,action_on_hard FROM budget_policies WHERE tenant_id='t1' AND name='policy-test'",&[]).unwrap();
    assert_eq!(
        stored.rows[0],
        vec![
            Some("200".into()),
            Some("project".into()),
            Some("project-a".into()),
            Some("weekly".into()),
            Some("throttle".into())
        ]
    );
    let foreign=connection.query("SELECT hard_limit_cents::text FROM budget_policies WHERE tenant_id='t2' AND name='policy-test'",&[]).unwrap();
    assert_eq!(foreign.rows[0][0].as_deref(), Some("9999"));
    for invalid in [
        r#"{"name":"bad"}"#,
        r#"{"name":"bad","hard_limit_cents":-1}"#,
        r#"{"name":"bad","hard_limit_cents":2147483648}"#,
        r#"{"name":"bad","hard_limit_cents":1,"scope":"bad"}"#,
        r#"{"name":"bad","hard_limit_cents":1,"action_on_hard":"execute"}"#,
        r#"{"name":"bad","hard_limit_cents":1,"tenant_id":"t2"}"#,
    ] {
        policy.body = invalid.as_bytes().to_vec();
        assert_eq!(runtime.handle(&policy, now).unwrap().status, 422);
    }
    policy.headers.clear();
    assert_eq!(runtime.handle(&policy, now).unwrap().status, 401);
    connection
        .batch("DELETE FROM budget_policies WHERE name='policy-test'")
        .unwrap();
    connection.query("INSERT INTO token_usage(tenant_id,provider,model,project_id,cost_micro_cents,created_at) VALUES ('t1','evaluate-test','model','project-a',2000000,$1::timestamptz),('t2','evaluate-test','model','project-a',90000000,$1::timestamptz)",&[Some(&now.isoformat())]).unwrap();
    connection.batch("INSERT INTO budget_policies(tenant_id,name,scope,scope_filter,period,soft_limit_cents,hard_limit_cents,action_on_hard,is_active) VALUES ('t1','eval-soft','tenant',NULL,'monthly',100,1000,'block',true),('t1','eval-hard','project','project-a','daily',100,200,'block',true),('t1','eval-large','tenant',NULL,'weekly',NULL,2147483647,'block',true),('t1','eval-off','tenant',NULL,'daily',NULL,1,'block',false),('t2','eval-foreign','tenant',NULL,'daily',NULL,1,'block',true)").unwrap();
    let mut evaluate = request("/v1/finops/policies/evaluate");
    evaluate.method = "POST".into();
    for _ in 0..2 {
        let response = runtime.handle(&evaluate, now).unwrap();
        assert_eq!(
            response.status,
            200,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        let Value::Object(response) =
            json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(response["breached_count"], Value::from(2_u64));
    }
    let alerts=connection.query("SELECT severity,actual_value::numeric(10,2)::text FROM cost_alerts WHERE title LIKE 'Budget policy \"eval-%' ORDER BY severity",&[]).unwrap();
    assert_eq!(
        alerts.rows,
        vec![
            vec![Some("critical".into()), Some("2.00".into())],
            vec![Some("warning".into()), Some("2.00".into())]
        ]
    );
    let evaluated=connection.query("SELECT COUNT(*)::text FROM budget_policies WHERE name LIKE 'eval-%' AND last_evaluated_at IS NOT NULL",&[]).unwrap();
    assert_eq!(evaluated.rows[0][0].as_deref(), Some("3"));
    // Expire deduplication records, then force an alert failure: timestamps must roll back.
    connection.batch("UPDATE cost_alerts SET created_at=NOW()-INTERVAL '2 hours' WHERE title LIKE 'Budget policy \"eval-%'; UPDATE budget_policies SET last_evaluated_at=NULL WHERE name LIKE 'eval-%'; ALTER TABLE cost_alerts ADD CONSTRAINT reject_eval_test CHECK(title NOT LIKE 'Budget policy \"eval-%') NOT VALID").unwrap();
    assert_eq!(runtime.handle(&evaluate, now).unwrap().status, 503);
    let rolled=connection.query("SELECT COUNT(*)::text FROM budget_policies WHERE name LIKE 'eval-%' AND last_evaluated_at IS NOT NULL",&[]).unwrap();
    assert_eq!(rolled.rows[0][0].as_deref(), Some("0"));
    connection
        .batch("ALTER TABLE cost_alerts DROP CONSTRAINT reject_eval_test")
        .unwrap();
    assert_eq!(runtime.handle(&evaluate, now).unwrap().status, 200);
    let renewed = connection
        .query(
            "SELECT COUNT(*)::text FROM cost_alerts WHERE title LIKE 'Budget policy \"eval-%'",
            &[],
        )
        .unwrap();
    assert_eq!(renewed.rows[0][0].as_deref(), Some("4"));
    evaluate.headers.clear();
    assert_eq!(runtime.handle(&evaluate, now).unwrap().status, 401);
    connection.batch("DELETE FROM cost_alerts WHERE title LIKE 'Budget policy \"eval-%'; DELETE FROM budget_policies WHERE name LIKE 'eval-%'; DELETE FROM token_usage WHERE provider='evaluate-test'").unwrap();
    let budget_time = codetether_api::timestamp::Timestamp::from_value(&Value::String(
        "2025-05-15T12:00:00Z".into(),
    ))
    .unwrap();
    let check = || {
        let response = runtime
            .handle(&request("/v1/finops/budget-check"), &budget_time)
            .unwrap();
        assert_eq!(
            response.status,
            200,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        let Value::Object(report) =
            json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
        else {
            panic!()
        };
        report
    };
    connection
        .batch(
            "UPDATE tenants SET billing_model='prepaid',token_balance_micro_cents=0 WHERE id='t1'",
        )
        .unwrap();
    assert_eq!(check()["allowed"], Value::Bool(false));
    let mut blocked = request("/v1/agent/tasks");
    blocked.method = "POST".into();
    blocked.body = br#"{"title":"must not start"}"#.to_vec();
    assert_eq!(runtime.handle(&blocked, &budget_time).unwrap().status, 402);
    connection
        .batch("UPDATE tenants SET token_balance_micro_cents=1 WHERE id='t1'")
        .unwrap();
    assert_eq!(check()["allowed"], Value::Bool(true));
    connection.batch("UPDATE tenants SET billing_model='subscription',monthly_spend_limit_cents=1000,monthly_spend_alert_cents=375 WHERE id='t1'; INSERT INTO token_usage(tenant_id,provider,model,project_id,cost_micro_cents,created_at) VALUES ('t1','guard-test','model','project-a',3000000,'2025-05-14T12:00:00Z'),('t1','guard-test','model','project-a',1000000,'2025-05-15T11:00:00Z');").unwrap();
    assert_eq!(check()["allowed"], Value::Bool(true));
    assert_eq!(check()["allowed"], Value::Bool(true));
    let alerts=connection.query("SELECT COUNT(*)::text FROM cost_alerts WHERE tenant_id='t1' AND title='Spending alert threshold reached'",&[]).unwrap();
    assert_eq!(alerts.rows[0][0].as_deref(), Some("1"));
    connection.batch("INSERT INTO budget_policies(tenant_id,name,period,hard_limit_cents,action_on_hard) VALUES ('t1','guard-policy','daily',200,'block')").unwrap();
    assert_eq!(check()["allowed"], Value::Bool(true));
    connection
        .batch("UPDATE budget_policies SET period='monthly' WHERE name='guard-policy'")
        .unwrap();
    assert_eq!(check()["allowed"], Value::Bool(false));
    connection.batch("UPDATE budget_policies SET scope='project',scope_filter='other' WHERE name='guard-policy'").unwrap();
    assert_eq!(check()["allowed"], Value::Bool(true));
    connection
        .batch("UPDATE tenants SET monthly_spend_limit_cents=400 WHERE id='t1'")
        .unwrap();
    assert_eq!(check()["allowed"], Value::Bool(false));
    connection.batch("DELETE FROM budget_policies WHERE name='guard-policy'; DELETE FROM token_usage WHERE provider='guard-test'; DELETE FROM cost_alerts WHERE tenant_id='t1' AND title='Spending alert threshold reached'; UPDATE tenants SET monthly_spend_limit_cents=NULL,monthly_spend_alert_cents=NULL,token_balance_micro_cents=0,billing_model='subscription' WHERE id='t1'").unwrap();
    connection.query("INSERT INTO daily_cost_snapshots(tenant_id,snapshot_date,provider,model,total_cost_micro_cents,request_count) SELECT 't1',($1::timestamptz AT TIME ZONE 'UTC')::date-n,'anomaly-test','model',n*1000000,n FROM generate_series(1,3) n",&[Some(&now.isoformat())]).unwrap();
    connection.query("INSERT INTO token_usage(tenant_id,provider,model,cost_micro_cents,created_at) SELECT 't1','anomaly-test','model',1000000,$1::timestamptz FROM generate_series(1,10)",&[Some(&now.isoformat())]).unwrap();
    let findings = read("/v1/finops/anomalies");
    assert_eq!(findings.len(), 3);
    let Value::Object(cost) = &findings[0] else {
        panic!()
    };
    let Value::Object(volume) = &findings[1] else {
        panic!()
    };
    let Value::Object(rate) = &findings[2] else {
        panic!()
    };
    assert_eq!(cost["anomaly_type"], Value::String("cost_jump".into()));
    assert_eq!(cost["severity"], Value::String("critical".into()));
    assert_eq!(volume["anomaly_type"], Value::String("volume_spike".into()));
    assert_eq!(rate["anomaly_type"], Value::String("rate_spike".into()));
    assert_eq!(
        json::encode(&rate["deviation_factor"])
            .parse::<f64>()
            .unwrap(),
        5.0
    );
    assert_eq!(read("/v1/finops/anomalies").len(), 3);
    let alert_count=connection.query("SELECT COUNT(*)::text FROM cost_alerts WHERE tenant_id='t1' AND title='Cost anomaly: cost_jump'",&[]).unwrap();
    assert_eq!(alert_count.rows[0][0].as_deref(), Some("1"));
    connection
        .batch("UPDATE tenants SET anomaly_sensitivity=20 WHERE id='t1'")
        .unwrap();
    assert!(read("/v1/finops/anomalies").is_empty());
    connection.batch("UPDATE tenants SET anomaly_sensitivity=2 WHERE id='t1'; UPDATE daily_cost_snapshots SET total_cost_micro_cents=2000000,request_count=2 WHERE provider='anomaly-test'").unwrap();
    assert_eq!(read("/v1/finops/anomalies").len(), 1);
    connection.query("DELETE FROM daily_cost_snapshots WHERE provider='anomaly-test' AND snapshot_date=($1::timestamptz AT TIME ZONE 'UTC')::date-3",&[Some(&now.isoformat())]).unwrap();
    assert!(read("/v1/finops/anomalies").is_empty());
    assert_eq!(
        runtime
            .handle(&request("/v1/finops/anomalies?lookback_days=2"), now)
            .unwrap()
            .status,
        422
    );
    connection.batch("DELETE FROM token_usage WHERE provider='anomaly-test'; DELETE FROM daily_cost_snapshots WHERE provider='anomaly-test'; DELETE FROM cost_alerts WHERE tenant_id='t1' AND title='Cost anomaly: cost_jump'").unwrap();
}

fn exercise_external_ingest<A: codetether_api::postgres::conversation_runtime::Authenticate>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{http::{Header,Request},json::{self,Value}};
    let request=|path:&str,body:&str|Request {method:"POST".into(),target:path.into(),body:body.as_bytes().to_vec(),trailers:vec![],headers:vec![Header{name:"authorization".into(),value:b"Bearer synthetic-test-credential".to_vec()}]};
    let path="/v1/agent/workspaces/w1/sessions/external-ingest-test/ingest";
    let body=r#"{"source":" vscode ","worker_id":"informational-only","session":{"title":"Imported chat","created":1735689600000,"projectID":"project","path":"/one","summary":{"topic":"Rust"}},"messages":[{"id":"external-message-test","info":{"role":"assistant","model":{"providerID":"test","modelID":"model"}},"parts":[{"type":"text","text":"Imported content"}],"tokens":{"input":10},"toolCalls":[{"id":"tool"}]}]}"#;
    for _ in 0..2 {
        let response=runtime.handle(&request(path,body),now).unwrap();
        assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
        let Value::Object(result)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
        assert_eq!(result["source"],Value::String("vscode".into()));
        assert_eq!(result["messages_ingested"],Value::from(1_u64));
    }
    let mut connection=db.connect();
    assert_eq!(connection.query("SELECT tenant_id,title,project_id,directory,summary->>'source',summary->>'worker_id' FROM sessions WHERE id='external-ingest-test'",&[]).unwrap().rows,vec![vec![Some("t1".into()),Some("Imported chat".into()),Some("project".into()),Some("/one".into()),Some("vscode".into()),Some("informational-only".into())]]);
    assert_eq!(connection.query("SELECT role,content,model,tool_calls->0->>'id' FROM session_messages WHERE id='external-message-test'",&[]).unwrap().rows,vec![vec![Some("assistant".into()),Some("Imported content".into()),Some("test/model".into()),Some("tool".into())]]);
    assert_eq!(connection.query("SELECT count(*)::text FROM token_usage WHERE session_id='external-ingest-test'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(connection.query("SELECT extract(epoch FROM created_at)::bigint::text FROM sessions WHERE id='external-ingest-test'",&[]).unwrap().rows,vec![vec![Some("1735689600".into())]]);
    assert_eq!(runtime.handle(&request("/v1/agent/codebases/w1/sessions/external-ingest-test/ingest",body),now).unwrap().status,200);
    for prefix in ["workspaces", "codebases"] {
        let mut read=request(&format!("/v1/agent/{prefix}/w1/sessions/external-ingest-test"), "");read.method="GET".into();
        let response=runtime.handle(&read,now).unwrap();
        assert_eq!(response.status,200);
        let Value::Object(details)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else {panic!()};
        assert_eq!(details["id"],Value::String("external-ingest-test".into()));
        assert_eq!(details["title"],Value::String("Imported chat".into()));
        read.target.push_str("/messages?limit=1");
        let response=runtime.handle(&read,now).unwrap();
        assert_eq!(response.status,200);
        let Value::Object(history)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else {panic!()};
        assert_eq!(history["source"],Value::String("database".into()));
        let Value::Array(messages)=&history["messages"] else {panic!()};
        assert_eq!(messages.len(),1);
        let Value::Object(message)=&messages[0] else {panic!()};
        assert_eq!(message["id"],Value::String("external-message-test".into()));
        read.target=read.target.replace("/w1/","/w2/");
        assert_eq!(runtime.handle(&read,now).unwrap().status,403);
    }
    for prefix in ["workspaces","codebases"] {
        let mut listing=request(&format!("/v1/agent/{prefix}/w1/sessions?q=Imported+chat&limit=1"),"");listing.method="GET".into();
        let response=runtime.handle(&listing,now).unwrap();assert_eq!(response.status,200);
        let Value::Object(page)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
        assert_eq!(page["total"],Value::from(1_u64));assert_eq!(page["hasMore"],Value::Bool(false));assert_eq!(page["source"],Value::String("database".into()));
        let Value::Array(sessions)=&page["sessions"]else{panic!()};assert_eq!(sessions.len(),1);
        let Value::Object(session)=&sessions[0]else{panic!()};assert_eq!(session["id"],Value::String("external-ingest-test".into()));
        listing.target.push_str("&offset=1");
        let response=runtime.handle(&listing,now).unwrap();assert_eq!(response.status,200);
        let Value::Object(page)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
        assert_eq!(page["total"],Value::from(1_u64));assert_eq!(page["sessions"],Value::Array(vec![]));
        listing.target=listing.target.replace("/w1/","/w2/");assert_eq!(runtime.handle(&listing,now).unwrap().status,403);
    }
    let generated=runtime.handle(&request(path,r#"{"messages":[{"role":"user","content":"New id"}]}"#),now).unwrap();
    assert_eq!(generated.status,200);
    assert_eq!(connection.query("SELECT count(*)::text FROM session_messages WHERE session_id='external-ingest-test'",&[]).unwrap().rows,vec![vec![Some("2".into())]]);
    let foreign="/v1/agent/workspaces/w2/sessions/foreign-ingest-test/ingest";
    assert_eq!(runtime.handle(&request(foreign,body),now).unwrap().status,403);
    let conflicting="/v1/agent/workspaces/w1/sessions/other-ingest-test/ingest";
    assert_eq!(runtime.handle(&request(conflicting,body),now).unwrap().status,403);
    assert_eq!(connection.query("SELECT session_id FROM session_messages WHERE id='external-message-test'",&[]).unwrap().rows,vec![vec![Some("external-ingest-test".into())]]);
    assert_eq!(runtime.handle(&request(path,r#"{"messages":[{"session_id":"foreign"}]}"#),now).unwrap().status,422);
    let mut anonymous=request(path,body);anonymous.headers.clear();
    assert_eq!(runtime.handle(&anonymous,now).unwrap().status,401);
    connection.batch("INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,status,metadata) VALUES ('signed-view-test','t1','w1','View','View','completed','{\"session_id\":\"external-ingest-test\"}'); UPDATE session_messages SET content='<script>alert(1)</script>',tool_calls='[{\"name\":\"bash\",\"input\":{\"token\":\"do-not-display\",\"command\":\"echo ok\"}}]' WHERE id='external-message-test'").unwrap();
    let signed_request=|task:&str,expires:i64| {
        let signature=codetether_api::postgres::session_view::signature(task,expires,"test-secret");
        let mut req=request(&format!("/sessions/tasks/{task}?expires={expires}&signature={signature}"),"");req.method="GET".into();req.headers.clear();req
    };
    let mut missing_signature=request("/sessions/tasks/signed-view-test", "");missing_signature.method="GET".into();missing_signature.headers.clear();
    assert_eq!(runtime.handle(&missing_signature,now).unwrap().status,422);
    let req=signed_request("signed-view-test",2000000000);
    let response=codetether_api::postgres::session_view::handle(&req,&runtime.database,now,Some("test-secret"));
    assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
    let html=String::from_utf8(response.body).unwrap();
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));assert!(!html.contains("<script>"));assert!(!html.contains("do-not-display"));assert!(html.contains("[REDACTED]"));assert!(html.contains("echo ok"));
    assert!(response.headers.contains(&("Referrer-Policy".into(),"no-referrer".into())));
    assert_eq!(codetether_api::postgres::session_view::handle(&req,&runtime.database,now,Some("wrong-secret")).status,403);
    assert_eq!(codetether_api::postgres::session_view::handle(&req,&runtime.database,now,None).status,503);
    assert_eq!(codetether_api::postgres::session_view::handle(&signed_request("signed-view-test",0),&runtime.database,now,Some("test-secret")).status,410);
    connection.batch("UPDATE tasks SET tenant_id='t2' WHERE id='signed-view-test'").unwrap();
    assert_eq!(codetether_api::postgres::session_view::handle(&req,&runtime.database,now,Some("test-secret")).status,403);
    connection.batch("DELETE FROM tasks WHERE id='signed-view-test'").unwrap();
    assert_eq!(codetether_api::postgres::session_view::handle(&req,&runtime.database,now,Some("test-secret")).status,404);
    connection.batch("DELETE FROM session_messages WHERE session_id IN ('external-ingest-test','other-ingest-test'); DELETE FROM sessions WHERE id IN ('external-ingest-test','other-ingest-test')").unwrap();
}

fn exercise_stripe_meter(
    db: &Database,
    database: &codetether_api::postgres::usage::Config,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::postgres::stripe_meter::{prepare,Error};
    let mut connection=db.connect();
    connection.batch("UPDATE tenants SET billing_model='metered',stripe_customer_id='cus_original' WHERE id='t1';").unwrap();
    connection.query("INSERT INTO token_usage(tenant_id,provider,model,cost_micro_cents,created_at,stripe_reported) VALUES ('t1','meter-test','fractional',12345,$1::timestamptz,FALSE),('t1','meter-test','tiny',1,$1::timestamptz,FALSE),('t1','meter-test','zero',0,$1::timestamptz,FALSE),('t1','meter-test','reported',100,$1::timestamptz,TRUE),('t1','meter-test','old',100,$1::timestamptz-INTERVAL '36 days',FALSE),('t1','meter-test','future',100,$1::timestamptz+INTERVAL '1 hour',FALSE),('t2','meter-test','foreign',100,$1::timestamptz,FALSE)",&[Some(&now.isoformat())]).unwrap();
    assert_eq!(prepare(database,"t1","tokens",now,0),Err(Error::Invalid));
    assert_eq!(prepare(database,"t1","",now,100),Err(Error::Invalid));
    assert_eq!(prepare(database,"missing","tokens",now,100),Err(Error::Invalid));
    assert_eq!(prepare(database,"t1","tokens",now,1),Ok(1));
    assert_eq!(prepare(database,"t1","tokens",now,100),Ok(3));
    let sql="SELECT o.id::text,u.model,o.customer_id,o.event_name,o.micro_cents::text,o.event_timestamp::text,o.state FROM stripe_meter_outbox o JOIN token_usage u ON u.id=o.usage_id WHERE u.provider='meter-test' ORDER BY u.model";
    let original=connection.query(sql,&[]).unwrap().rows;
    assert_eq!(original.len(),4);
    let meter_url=format!("postgresql://postgres@{}/postgres",db.dir.to_str().unwrap().replace('/',"%2F"));
    let meter_command=|args:&[&str]|Command::new(env!("CARGO_BIN_EXE_codetether-meter")).env_clear().env("DATABASE_URL",&meter_url).args(args).output().unwrap();
    let pending=meter_command(&["pending","t1"]);
    assert!(pending.status.success(),"{}",String::from_utf8_lossy(&pending.stderr));
    let pending=String::from_utf8(pending.stdout).unwrap();
    assert_eq!(pending.lines().count(),4);
    for line in pending.lines() { codetether_api::json::parse(line).unwrap(); }
    assert!(!pending.contains("foreign"));
    let foreign=meter_command(&["pending","t2"]);
    assert!(foreign.status.success());
    assert!(foreign.stdout.is_empty());

    for row in &original {
        assert_eq!(row[2].as_deref(),Some("cus_original"));
        assert_eq!(row[3].as_deref(),Some("tokens"));
        let model=row[1].as_deref().unwrap();
        assert_eq!(row[6].as_deref(),Some(if model=="old"||model=="future"{"reconcile"}else{"prepared"}));
        if model=="fractional" { assert_eq!(row[4].as_deref(),Some("12345")); }
        if model=="tiny" { assert_eq!(row[4].as_deref(),Some("1")); }
    }
    connection.batch("UPDATE tenants SET stripe_customer_id='cus_changed' WHERE id='t1';").unwrap();
    assert_eq!(prepare(database,"t1","changed_meter",now,100),Ok(0));
    connection.batch(include_str!("../migrations/046_stripe_meter_outbox.sql")).unwrap();
    assert_eq!(connection.query(sql,&[]).unwrap().rows,original);
    assert_eq!(connection.query("SELECT count(*)::text FROM token_usage WHERE provider='meter-test' AND stripe_reported=TRUE",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    use codetether_api::{billing::meter,postgres::stripe_meter::{dispatch,Dispatch}};
    struct Never;
    impl meter::Transport for Never {
        fn post(&mut self,_:meter::Request<'_>)->Result<meter::Response,meter::Error>{panic!("unexpected send")}
    }
    struct Fake<'a> {
        database: &'a codetether_api::postgres::usage::Config,
        now: &'a codetether_api::timestamp::Timestamp,
        calls: usize,
        accept: bool,
    }
    impl meter::Transport for Fake<'_> {
        fn post(&mut self,request:meter::Request<'_>)->Result<meter::Response,meter::Error>{
            self.calls+=1;
            // The sending state is visible to another connection before I/O.
            assert_eq!(dispatch(self.database,"t1",self.now,&mut Never),Ok(Dispatch::Blocked));
            if !self.accept {return Err(meter::Error::OutcomeUnknown);}
            let field=|key:&str|request.body.split('&').find_map(|s|s.strip_prefix(key)).unwrap().to_string();
            assert_eq!(field("event_name="),"tokens");
            assert_eq!(field("payload%5Bstripe_customer_id%5D="),"cus_original");
            let body=format!(r#"{{"object":"billing.meter_event","event_name":"tokens","identifier":"{}","timestamp":{},"payload":{{"stripe_customer_id":"cus_original","value":"{}"}}}}"#,request.idempotency_key,field("timestamp="),field("payload%5Bvalue%5D="));
            Ok(meter::Response{status:200,body:body.into_bytes()})
        }
    }
    let mut transport=Fake{database,now,calls:0,accept:true};
    assert_eq!(dispatch(database,"t2",now,&mut Never),Ok(Dispatch::Idle));
    assert_eq!(dispatch(database,"t1",now,&mut transport),Ok(Dispatch::Accepted));
    assert_eq!(connection.query("SELECT count(*)::text FROM stripe_meter_outbox o JOIN token_usage u ON u.id=o.usage_id WHERE o.state='accepted' AND u.stripe_reported=TRUE AND o.attempt_count=1 AND o.accepted_at IS NOT NULL",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    transport.accept=false;
    assert_eq!(dispatch(database,"t1",now,&mut transport),Ok(Dispatch::Reconcile));
    assert_eq!(dispatch(database,"t1",now,&mut Never),Ok(Dispatch::Blocked));
    assert_eq!(transport.calls,2);
    assert_eq!(connection.query("SELECT count(*)::text FROM token_usage WHERE provider='meter-test' AND stripe_reported=TRUE",&[]).unwrap().rows,vec![vec![Some("2".into())]]);
    assert_eq!(connection.query("SELECT count(*)::text FROM stripe_meter_outbox WHERE state='reconcile' AND attempt_count=1 AND accepted_at IS NULL",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    use codetether_api::postgres::stripe_meter::reconcile_accepted;
    let pending=connection.query("SELECT id::text,event_timestamp::text,(micro_cents/10000)::text || '.' || lpad((micro_cents%10000)::text,4,'0') FROM stripe_meter_outbox WHERE state='reconcile' AND attempt_count=1",&[]).unwrap().rows.remove(0);
    let id=pending[0].as_deref().unwrap();
    let ack=||meter::Response{status:200,body:format!(r#"{{"object":"billing.meter_event","event_name":"tokens","identifier":"{}","timestamp":{},"payload":{{"stripe_customer_id":"cus_original","value":"{}"}}}}"#,id,pending[1].as_deref().unwrap(),pending[2].as_deref().unwrap()).into_bytes()};
    assert_eq!(reconcile_accepted(database,"t2",id,ack()),Err(Error::Invalid));
    let mut wrong=ack();
    wrong.body=String::from_utf8(wrong.body).unwrap().replace("cus_original","cus_wrong").into_bytes();
    assert_eq!(reconcile_accepted(database,"t1",id,wrong),Err(Error::Invalid));
    assert_eq!(dispatch(database,"t1",now,&mut Never),Ok(Dispatch::Blocked));
    let evidence_path=db.dir.join("stripe-ack.json");
    fs::write(&evidence_path,ack().body).unwrap();
    let recovered=meter_command(&["reconcile-accepted","t1",id,evidence_path.to_str().unwrap()]);
    assert!(recovered.status.success(),"{}",String::from_utf8_lossy(&recovered.stderr));
    assert_eq!(String::from_utf8(recovered.stdout).unwrap().trim(),r#"{"status":"accepted"}"#);
    fs::write(&evidence_path,vec![b'x';65537]).unwrap();
    let oversized=meter_command(&["reconcile-accepted","t1",id,evidence_path.to_str().unwrap()]);
    assert!(!oversized.status.success());
    assert!(oversized.stdout.is_empty());

    let accepted=connection.query("SELECT o.accepted_at::text,u.stripe_reported_at::text FROM stripe_meter_outbox o JOIN token_usage u ON u.id=o.usage_id WHERE o.id::text=$1",&[Some(id)]).unwrap().rows;
    assert!(accepted[0].iter().all(Option::is_some));
    assert_eq!(reconcile_accepted(database,"t1",id,ack()),Ok(()));
    assert_eq!(connection.query("SELECT o.accepted_at::text,u.stripe_reported_at::text FROM stripe_meter_outbox o JOIN token_usage u ON u.id=o.usage_id WHERE o.id::text=$1",&[Some(id)]).unwrap().rows,accepted);
    assert_eq!(dispatch(database,"t1",now,&mut Never),Ok(Dispatch::Idle));
    assert_eq!(connection.query("SELECT count(*)::text FROM stripe_meter_outbox o JOIN token_usage u ON u.id=o.usage_id WHERE o.state='accepted' AND u.stripe_reported AND u.stripe_reported_at IS NOT NULL",&[]).unwrap().rows,vec![vec![Some("2".into())]]);

    connection.batch("UPDATE tenants SET billing_model='subscription' WHERE id='t1'; INSERT INTO token_usage(tenant_id,provider,model,cost_micro_cents) VALUES ('t1','meter-test','subscription',100);").unwrap();
    assert_eq!(prepare(database,"t1","tokens",now,100),Ok(0));
    connection.batch("DELETE FROM stripe_meter_outbox WHERE usage_id IN (SELECT id FROM token_usage WHERE provider='meter-test'); DELETE FROM token_usage WHERE provider='meter-test'; UPDATE tenants SET billing_model='subscription',stripe_customer_id=NULL WHERE id='t1';").unwrap();
}

fn exercise_billing_usage<A: codetether_api::postgres::conversation_runtime::Authenticate>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{http::{Request,Header},json::{self,Value}};
    let request=|target:&str|Request{method:"GET".into(),target:target.into(),body:vec![],trailers:vec![],headers:vec![Header{name:"authorization".into(),value:b"Bearer synthetic-test-credential".to_vec()}]};
    let read=|| {
        let response=runtime.handle(&request("/v1/billing/usage"),now).unwrap();
        assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
        let Value::Object(value)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
        value
    };
    let mut conn=db.connect();
    let old_plan=conn.query("SELECT plan FROM tenants WHERE id='t1'",&[]).unwrap().rows[0][0].clone();
    let before=read();
    conn.batch("INSERT INTO workers(worker_id,name,tenant_id,status) VALUES ('usage-foreign','Other','t2','active'); INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('usage-foreign','Other','/other','t2'); INSERT INTO tasks(id,title,prompt,tenant_id) VALUES ('usage-foreign','Other','Prompt','t2');").unwrap();
    assert_eq!(read(),before);
    for (plan,tasks,workers,codebases) in [("free",100,1,3),("pro",5000,5,20),("enterprise",-1,-1,-1),("unknown",100,1,3)] {
        conn.query("UPDATE tenants SET plan=$1 WHERE id='t1'",&[Some(plan)]).unwrap();
        let value=read();
        assert_eq!(value["tasks_limit"],Value::from(tasks as i64));
        assert_eq!(value["workers_limit"],Value::from(workers as i64));
        assert_eq!(value["codebases_limit"],Value::from(codebases as i64));
    }
    conn.batch("INSERT INTO tasks(id,title,prompt,tenant_id) SELECT 'usage-count-'||n,'Count','Prompt','t1' FROM generate_series(1,10001) n;").unwrap();
    assert_eq!(read()["tasks_used"],Value::from(10000_i64));
    let mut anonymous=request("/v1/billing/usage");anonymous.headers.clear();
    assert_eq!(runtime.handle(&anonymous,now).unwrap().status,401);
    assert_eq!(runtime.handle(&request("/v1/billing/usage?tenant_id=t2"),now).unwrap().status,422);
    let mut post=request("/v1/billing/usage");post.method="POST".into();
    assert_eq!(runtime.handle(&post,now).unwrap().status,405);
    conn.batch("DELETE FROM tasks WHERE id='usage-foreign' OR id LIKE 'usage-count-%'; DELETE FROM workspaces WHERE id='usage-foreign'; DELETE FROM workers WHERE worker_id='usage-foreign';").unwrap();
    conn.query("UPDATE tenants SET plan=$1 WHERE id='t1'",&[old_plan.as_deref()]).unwrap();
}

fn exercise_funnel_state<A: codetether_api::postgres::conversation_runtime::Authenticate>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{http::{Request,Header},json::{self,Value,Object},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{funnel_state,loop_http::Services}};
    let request=||Request{method:"GET".into(),target:funnel_state::PATH.into(),body:vec![],trailers:vec![],headers:vec![Header{name:"authorization".into(),value:b"Bearer synthetic-test-credential".to_vec()}]};
    let read=|| {
        let response=runtime.handle(&request(),now).unwrap();
        assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
        json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    };
    assert_eq!(read(),json::parse(r#"{"snapshot":null,"message":"No snapshots available"}"#).unwrap());
    let mut conn=db.connect();
    conn.batch(r#"INSERT INTO funnel_state_snapshots(id,funnel_brain_state,ad_brain_state,created_at) VALUES ('funnel-old','{}','{}','2024-01-01'),('funnel-a','{"variants":2}','{"roas":1}','2025-01-01'),('funnel-z','{"variants":18}','{"roas":2.5}','2025-01-01'),('funnel-null','{}','{}',NULL);"#).unwrap();
    let Value::Object(row)=read()else{panic!()};
    let Value::Object(snapshot)=&row["snapshot"]else{panic!()};
    assert_eq!(snapshot["funnelBrain"],json::parse(r#"{"variants":18}"#).unwrap());
    assert_eq!(snapshot["adBrain"],json::parse(r#"{"roas":2.5}"#).unwrap());
    assert!(matches!(&snapshot["snapshotAt"],Value::String(v) if v.starts_with("2025-01-01T00:00:00")));
    struct Identity(Object);
    impl IdentityVerifier for Identity {fn verify(&self)->Result<Object,AccessError>{Ok(self.0.clone())}}
    for role in ["viewer","operator","editor"] {
        let Value::Object(claims)=json::parse(&format!(r#"{{"user_id":"reader","roles":["{role}"],"tenant_id":"t1","auth_source":"keycloak","scopes":[]}}"#)).unwrap()else{panic!()};
        assert_eq!(funnel_state::handle(&request(),&Identity(claims),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles}).status,403);
    }
    let mut anonymous=request();anonymous.headers.clear();
    assert_eq!(runtime.handle(&anonymous,now).unwrap().status,401);
    let mut invalid=request();invalid.target.push_str("?tenant_id=t1");
    assert_eq!(runtime.handle(&invalid,now).unwrap().status,422);
    conn.batch("UPDATE funnel_state_snapshots SET funnel_brain_state=jsonb_build_object('oversized',repeat('x',1100000)) WHERE id='funnel-z';").unwrap();
    assert_eq!(runtime.handle(&request(),now).unwrap().status,413);
    conn.batch("ALTER TABLE funnel_state_snapshots RENAME TO hidden_funnel_state_snapshots;").unwrap();
    assert_eq!(runtime.handle(&request(),now).unwrap().status,503);
    conn.batch("ALTER TABLE hidden_funnel_state_snapshots RENAME TO funnel_state_snapshots; DELETE FROM funnel_state_snapshots WHERE id LIKE 'funnel-%';").unwrap();
    use codetether_api::postgres::{funnel_snapshot::{self,Report},execution_claim::Error};
    let report=Report::parse(br#"{"funnelBrain":{"allVariants":[{"id":"v1","impressions":12}]},"adBrain":{"roas":2.5}}"#).unwrap();
    conn.query("INSERT INTO funnel_state_snapshots(id,created_at) SELECT 'snapshot-old-'||lpad(n::text,3,'0'),$1::timestamptz-interval '1 day' FROM generate_series(1,101) n",&[Some(&now.isoformat())]).unwrap();
    conn.batch("INSERT INTO funnel_state_snapshots(id,created_at) VALUES ('snapshot-null',NULL)").unwrap();
    funnel_snapshot::persist(&runtime.database,"snapshot-current",&report,now).unwrap();
    let count=conn.query("SELECT count(*)::text FROM funnel_state_snapshots",&[]).unwrap();assert_eq!(count.rows[0][0].as_deref(),Some("100"));
    assert!(conn.query("SELECT id FROM funnel_state_snapshots WHERE id IN ('snapshot-null','snapshot-old-001','snapshot-old-002')",&[]).unwrap().rows.is_empty());
    let Value::Object(result)=read()else{panic!()};let Value::Object(snapshot)=&result["snapshot"]else{panic!()};
    assert_eq!(snapshot["adBrain"],json::parse(r#"{"roas":2.5}"#).unwrap());
    assert_eq!(funnel_snapshot::persist(&runtime.database,"snapshot-current",&report,now),Err(Error::Conflict));
    conn.batch("CREATE FUNCTION reject_snapshot_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test snapshot commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_snapshot_commit AFTER INSERT ON funnel_state_snapshots DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_snapshot_commit();").unwrap();
    assert_eq!(funnel_snapshot::persist(&runtime.database,"snapshot-uncertain",&report,now),Err(Error::OutcomeUnknown));
    assert!(conn.query("SELECT id FROM funnel_state_snapshots WHERE id='snapshot-uncertain'",&[]).unwrap().rows.is_empty());
    assert_eq!(conn.query("SELECT count(*)::text FROM funnel_state_snapshots",&[]).unwrap().rows[0][0].as_deref(),Some("100"));
    assert_eq!(conn.query("SELECT id FROM funnel_state_snapshots WHERE id='snapshot-old-003'",&[]).unwrap().rows.len(),1);
    conn.batch("DROP TRIGGER reject_snapshot_commit ON funnel_state_snapshots; DROP FUNCTION reject_snapshot_commit(); DELETE FROM funnel_state_snapshots WHERE id LIKE 'snapshot-%'").unwrap();
    use std::sync::{Arc,atomic::{AtomicBool,AtomicUsize,Ordering}};
    use codetether_api::postgres::{conversation_runtime::Runtime,funnel_worker::Options};
    struct Live(Arc<AtomicBool>);
    impl IdentityVerifier for Live {fn verify(&self)->Result<Object,AccessError>{let role=if self.0.load(Ordering::SeqCst){"admin"}else{"viewer"};let Value::Object(v)=json::parse(&format!(r#"{{"user_id":"snapshot-service","tenant_id":"t1","roles":["{role}"],"auth_source":"keycloak","scopes":[]}}"#)).unwrap()else{panic!()};Ok(v)}}
    let mut worker_runtime=Runtime{tenant_billing:None,billing_portal:None,execution_publisher:runtime.execution_publisher.clone(),loops:Default::default(),mcp:None,authentication:(),database:runtime.database.clone(),opa:runtime.opa.clone(),roles:runtime.roles.clone(),workers:runtime.workers.clone(),routing:runtime.routing.clone(),local_bearer:None,local_runtime:None};
    let live=Arc::new(AtomicBool::new(true));let identity=Arc::new(Live(live.clone()));
    let report=||Report::parse(br#"{"funnelBrain":{},"adBrain":{}}"#);
    let options=||Options{interval:Duration::from_secs(3600),initial_delay:Duration::ZERO};
    let revoked=live.clone();
    worker_runtime.start_funnel_worker(identity.clone(),options(),move||{revoked.store(false,Ordering::SeqCst);report()}).unwrap();
    for _ in 0..500{if worker_runtime.loops.funnel_status().unwrap().unwrap().halted.is_some(){break;}std::thread::sleep(Duration::from_millis(10));}
    let stopped=worker_runtime.loops.stop_funnel().unwrap().unwrap();
    assert_eq!(stopped.halted,Some(Error::Forbidden));assert_eq!(stopped.saved,0);
    assert!(conn.query("SELECT id FROM funnel_state_snapshots",&[]).unwrap().rows.is_empty());
    assert_eq!(worker_runtime.start_funnel_worker(identity.clone(),options(),report),Err(Error::Forbidden));
    live.store(true,Ordering::SeqCst);
    let calls=Arc::new(AtomicUsize::new(0));let fetched=calls.clone();
    worker_runtime.start_funnel_worker(identity.clone(),options(),move||{fetched.fetch_add(1,Ordering::SeqCst);report()}).unwrap();
    assert_eq!(worker_runtime.start_funnel_worker(identity.clone(),options(),report),Err(Error::Conflict));
    for _ in 0..500{if worker_runtime.loops.funnel_status().unwrap().unwrap().saved==1{break;}std::thread::sleep(Duration::from_millis(10));}
    let began=std::time::Instant::now();let stopped=worker_runtime.loops.stop_funnel().unwrap().unwrap();assert!(began.elapsed()<Duration::from_secs(1));assert_eq!(stopped.saved,1);assert_eq!(calls.load(Ordering::SeqCst),1);
    let saved=stopped.last_snapshot.unwrap();assert_eq!(conn.query("SELECT id FROM funnel_state_snapshots WHERE id=$1",&[Some(&saved)]).unwrap().rows.len(),1);
    worker_runtime.start_funnel_worker(identity,Options{interval:Duration::from_secs(3600),initial_delay:Duration::from_secs(3600)},||panic!("initial delay must be interruptible")).unwrap();
    let began=std::time::Instant::now();worker_runtime.loops.shutdown().unwrap();assert!(began.elapsed()<Duration::from_secs(1));
    conn.query("DELETE FROM funnel_state_snapshots WHERE id=$1",&[Some(&saved)]).unwrap();
    conn.batch("CREATE FUNCTION reject_worker_snapshot() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test snapshot worker commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_worker_snapshot AFTER INSERT ON funnel_state_snapshots DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_worker_snapshot();").unwrap();
    worker_runtime.start_funnel_worker(Arc::new(Live(live)),options(),report).unwrap();
    for _ in 0..500{if worker_runtime.loops.funnel_status().unwrap().unwrap().halted.is_some(){break;}std::thread::sleep(Duration::from_millis(10));}
    let stopped=worker_runtime.loops.stop_funnel().unwrap().unwrap();assert_eq!(stopped.halted,Some(Error::OutcomeUnknown));assert!(stopped.uncertain_snapshot.is_some());assert_eq!(stopped.saved,0);
    conn.batch("DROP TRIGGER reject_worker_snapshot ON funnel_state_snapshots; DROP FUNCTION reject_worker_snapshot();").unwrap();



}

fn exercise_cronjob_history<A: codetether_api::postgres::conversation_runtime::Authenticate>(
    db: &Database, runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>, now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{http::{Header,Request},json::{self,Value}};
    let request=|path:&str|Request{method:"GET".into(),target:path.into(),body:vec![],trailers:vec![],headers:vec![Header{name:"authorization".into(),value:b"Bearer synthetic-test-credential".to_vec()}]};
    let path="/v1/cronjobs/11111111-1111-4111-8111-111111111111/runs";
    let mut conn=db.connect();
    conn.batch("INSERT INTO cronjobs(id,tenant_id,name,cron_expression) VALUES ('11111111-1111-4111-8111-111111111111','t1','History','* * * * *'),('22222222-2222-4222-8222-222222222222','t2','Foreign','* * * * *'); INSERT INTO cronjob_runs(id,cronjob_id,tenant_id,status,started_at,output) VALUES ('history-a','11111111-1111-4111-8111-111111111111','t1','completed','2026-01-01','one'),('history-b','11111111-1111-4111-8111-111111111111','t1','failed','2026-01-01','two'),('history-null','11111111-1111-4111-8111-111111111111','t1','pending',NULL,NULL),('history-mismatch','11111111-1111-4111-8111-111111111111','t2','completed','2027-01-01','secret'),('history-private','22222222-2222-4222-8222-222222222222','t1','completed','2027-01-01','secret');").unwrap();
    conn.batch("INSERT INTO cronjobs(id,tenant_id,name,cron_expression,enabled,created_at) VALUES ('33333333-3333-4333-8333-333333333333','t1','Disabled','@daily',false,'2000-01-01'); UPDATE cronjobs SET created_at='2000-01-01' WHERE id='11111111-1111-4111-8111-111111111111';").unwrap();
    let read_job=|path:&str| {
        let response=runtime.handle(&request(path),now).unwrap();
        assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
        let Value::Object(row)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};row
    };
    let list=read_job("/v1/cronjobs?page=2&page_size=1");
    assert_eq!(list["total"],Value::from(2_i64));
    let Value::Array(items)=&list["items"]else{panic!()};
    let Value::Object(item)=&items[0]else{panic!()};
    assert_eq!(item["name"],Value::String("Disabled".into()));
    assert_eq!(read_job("/v1/cronjobs?enabled_only=true")["total"],Value::from(1_i64));
    let job=read_job("/v1/cronjobs/11111111-1111-4111-8111-111111111111");
    assert_eq!(job["name"],Value::String("History".into()));
    assert_eq!(job["error_count"],Value::from(0_i64));
    assert_eq!(job["scheduler_namespace"],Value::Null);
    assert!(matches!(&job["execution_backend"],Value::String(s) if ["app","knative","disabled"].contains(&s.as_str())));
    for other in ["22222222-2222-4222-8222-222222222222","missing"] {
        assert_eq!(runtime.handle(&request(&format!("/v1/cronjobs/{other}")),now).unwrap().status,404);
    }
    for query in ["enabled_only=bad","page_size=0","page=-1","page=1&page=2","tenant_id=t2"] {
        assert_eq!(runtime.handle(&request(&format!("/v1/cronjobs?{query}")),now).unwrap().status,422);
    }
    let mut anonymous_list=request("/v1/cronjobs");anonymous_list.headers.clear();
    assert_eq!(runtime.handle(&anonymous_list,now).unwrap().status,401);
    conn.batch("UPDATE cronjobs SET task_template=jsonb_build_object('large',repeat('x',1000000)) WHERE id='33333333-3333-4333-8333-333333333333';").unwrap();
    assert_eq!(runtime.handle(&request("/v1/cronjobs"),now).unwrap().status,413);
    conn.batch("DELETE FROM cronjobs WHERE id='33333333-3333-4333-8333-333333333333';").unwrap();
    conn.batch("UPDATE cronjob_runs SET error='legacy failure',error_message=NULL,created_at=NULL WHERE id='history-b';").unwrap();
    conn.batch(include_str!("../migrations/048_cronjob_history_fields.sql")).unwrap();
    assert_eq!(conn.query("SELECT error_message,(created_at=started_at)::text FROM cronjob_runs WHERE id='history-b'",&[]).unwrap().rows,vec![vec![Some("legacy failure".into()),Some("true".into())]]);
    for (page,id) in [(1,"history-a"),(2,"history-b"),(3,"history-null")] {
        let response=runtime.handle(&request(&format!("{path}?page={page}&page_size=1")),now).unwrap();
        assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
        let Value::Object(result)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
        assert_eq!(result["total"],Value::from(3_i64));
        assert_eq!(result["page"],Value::from(page as i64));
        let Value::Array(items)=&result["items"]else{panic!()};
        let Value::Object(item)=&items[0]else{panic!()};
        assert_eq!(item["id"],Value::String(id.into()));
        assert!(!item.contains_key("tenant_id"));
    }
    let beyond=runtime.handle(&request(&format!("{path}?page=9&page_size=1")),now).unwrap();
    assert!(String::from_utf8(beyond.body).unwrap().contains("\"items\":[]"));
    for other in ["22222222-2222-4222-8222-222222222222","missing"] {
        assert_eq!(runtime.handle(&request(&format!("/v1/cronjobs/{other}/runs")),now).unwrap().status,404);
    }
    for query in ["page=0","page_size=101","page=1&page=2","tenant_id=t2","page=-1"] {
        assert_eq!(runtime.handle(&request(&format!("{path}?{query}")),now).unwrap().status,422);
    }
    let mut anonymous=request(path);anonymous.headers.clear();
    assert_eq!(runtime.handle(&anonymous,now).unwrap().status,401);
    let mut post=request(path);post.method="POST".into();
    assert_eq!(runtime.handle(&post,now).unwrap().status,405);
    conn.batch("UPDATE cronjob_runs SET output=repeat('x',1000000) WHERE id='history-a';").unwrap();
    assert_eq!(runtime.handle(&request(path),now).unwrap().status,413);
    conn.batch("DELETE FROM cronjobs WHERE id IN ('11111111-1111-4111-8111-111111111111','22222222-2222-4222-8222-222222222222');").unwrap();
}

fn exercise_cronjob_create<A: codetether_api::postgres::conversation_runtime::Authenticate>(
    db: &Database,runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{http::{Header,Request},json::{self,Value,Object},cron::Driver,postgres::{cronjob_create,loop_http::Services},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError};
    let request=|body:&str|Request{method:"POST".into(),target:"/v1/cronjobs".into(),body:body.as_bytes().to_vec(),trailers:vec![],headers:vec![Header{name:"authorization".into(),value:b"Bearer synthetic-test-credential".to_vec()}]};
    let body=r#"{"name":"Native scheduled job","cron_expression":"0 0 * * *","timezone":"Asia/Kathmandu","task_template":{"codebase_id":"w1","prompt":"Check health"},"enabled":false}"#;
    for invalid in ["{}",r#"{"name":"Bad","cron_expression":"invalid"}"#,r#"{"name":"Bad","cron_expression":"* * * * *","timezone":"Missing/Zone"}"#,r#"{"name":"Bad","cron_expression":"* * * * *","tenant_id":"t2"}"#] {
        assert_eq!(runtime.handle(&request(invalid),now).unwrap().status,422);
    }
    assert_eq!(runtime.handle(&request(&body.replace("w1","w2")),now).unwrap().status,403);
    let mut conn=db.connect();
    conn.batch("CREATE FUNCTION reject_cronjob_create() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.name='Native scheduled job' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_cronjob_create AFTER INSERT ON cronjobs DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_cronjob_create();").unwrap();
    let failed=runtime.handle(&request(body),now).unwrap();
    assert_eq!(failed.status,503);
    assert!(String::from_utf8(failed.body).unwrap().contains("cronjob_create_outcome_unknown"));
    assert_eq!(conn.query("SELECT count(*)::text FROM cronjobs WHERE name='Native scheduled job'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    conn.batch("DROP TRIGGER reject_cronjob_create ON cronjobs; DROP FUNCTION reject_cronjob_create();").unwrap();
    let created=runtime.handle(&request(body),now).unwrap();
    assert_eq!(created.status,201,"{}",String::from_utf8_lossy(&created.body));
    let Value::Object(row)=json::parse(std::str::from_utf8(&created.body).unwrap()).unwrap()else{panic!()};
    assert_eq!(row["enabled"],Value::Bool(false));
    assert_eq!(row["tenant_id"],Value::String("t1".into()));
    assert_eq!(row["user_id"],Value::String("test".into()));
    assert_eq!(row["run_count"],Value::from(0_i64));
    let Value::String(id)=&row["id"]else{panic!()};
    assert_eq!(conn.query("SELECT (next_run_at>$2::timestamptz)::text FROM cronjobs WHERE id::text=$1",&[Some(id),Some(&now.isoformat())]).unwrap().rows,vec![vec![Some("true".into())]]);
    struct Identity(Object);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{Ok(self.0.clone())}}
    let Value::Object(claims)=json::parse(r#"{"user_id":"test","roles":["admin"],"tenant_id":"t1","auth_source":"keycloak","scopes":[]}"#).unwrap()else{panic!()};
    {
        let driver = Driver::Disabled;
        assert_eq!(cronjob_create::handle(&request(body),&Identity(claims.clone()),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},driver,now).status,503);
    }
    assert_eq!(conn.query("SELECT count(*)::text FROM cronjobs WHERE name='Native scheduled job'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    let cluster_created=cronjob_create::handle(&request(body),&Identity(claims.clone()),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},Driver::Knative,now);
    assert_eq!(cluster_created.status,201);
    let Value::Object(cluster_row)=json::parse(std::str::from_utf8(&cluster_created.body).unwrap()).unwrap()else{panic!()};
    assert_eq!(cluster_row["execution_backend"],Value::String("knative".into()));
    assert_eq!(cluster_row["scheduler_last_synced_at"],Value::Null);
    let Value::String(cluster_id)=&cluster_row["id"]else{panic!()};
    conn.query("UPDATE cronjobs SET scheduler_namespace='default',scheduler_resource_name='ct-test',scheduler_last_synced_at=NOW() WHERE id=$1",&[Some(cluster_id)]).unwrap();
    let cluster_edit=|method:&str,suffix:&str,body:&str|{
        let mut r=request(body);r.method=method.into();r.target=format!("/v1/cronjobs/{cluster_id}{suffix}");
        codetether_api::postgres::cronjob_mutation::handle(&r,&Identity(claims.clone()),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},Driver::Knative,now)
    };
    let edited=cluster_edit("PUT","",r#"{"name":"Cluster edited"}"#);assert_eq!(edited.status,200);
    let Value::Object(edited)=json::parse(std::str::from_utf8(&edited.body).unwrap()).unwrap()else{panic!()};
    assert_eq!(edited["scheduler_last_synced_at"],Value::Null);
    assert_eq!(edited["scheduler_namespace"],Value::String("default".into()));
    assert_eq!(cluster_edit("POST","/toggle","").status,200);
    assert_eq!(cluster_edit("DELETE","","").status,202);
    assert_eq!(cluster_edit("DELETE","","").status,202);
    let mut hidden=request("");hidden.method="GET".into();hidden.target=format!("/v1/cronjobs/{cluster_id}");
    assert_eq!(runtime.handle(&hidden,now).unwrap().status,404);
    assert_eq!(cluster_edit("PUT","",r#"{"task_template":{"codebase_id":"w2"}}"#).status,404);
    conn.query("DELETE FROM cronjobs WHERE id=$1",&[Some(cluster_id)]).unwrap();
    let mutate=|method:&str,path:&str,body:&str| {
        let mut r=request(body);r.method=method.into();r.target=path.into();runtime.handle(&r,now).unwrap()
    };
    let detail=format!("/v1/cronjobs/{id}");
    let before=conn.query("SELECT next_run_at::text FROM cronjobs WHERE id::text=$1",&[Some(id)]).unwrap().rows;
    assert_eq!(mutate("PUT",&detail,r#"{"name":"Renamed"}"#).status,200);
    assert_eq!(conn.query("SELECT next_run_at::text FROM cronjobs WHERE id::text=$1",&[Some(id)]).unwrap().rows,before);
    assert_eq!(mutate("PUT",&detail,r#"{"timezone":"UTC"}"#).status,200);
    assert_ne!(conn.query("SELECT next_run_at::text FROM cronjobs WHERE id::text=$1",&[Some(id)]).unwrap().rows,before);
    for enabled in [true,false] {
        let response=mutate("POST",&format!("{detail}/toggle"),"");
        assert_eq!(response.status,200);
        let Value::Object(row)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
        assert_eq!(row["enabled"],Value::Bool(enabled));
    }
    for invalid in ["{}",r#"{"tenant_id":"t2"}"#,r#"{"timezone":"Missing/Zone"}"#,r#"{"cron_expression":"invalid"}"#] {
        assert_eq!(mutate("PUT",&detail,invalid).status,422);
    }
    assert_eq!(mutate("PUT",&detail,r#"{"task_template":{"codebase_id":"w2"}}"#).status,403);
    conn.batch("INSERT INTO cronjobs(id,tenant_id,name,cron_expression) VALUES ('44444444-4444-4444-8444-444444444444','t2','Foreign','* * * * *');").unwrap();
    for (method,suffix,body) in [("PUT","",r#"{"name":"Stolen"}"#),("DELETE","",""),("POST","/toggle","")] {
        assert_eq!(mutate(method,&format!("/v1/cronjobs/44444444-4444-4444-8444-444444444444{suffix}"),body).status,404);
    }
    conn.query("INSERT INTO cronjob_runs(id,cronjob_id,tenant_id,status) VALUES ('mutation-history',$1,'t1','completed')",&[Some(id)]).unwrap();
    conn.batch("CREATE FUNCTION reject_cronjob_mutation() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF OLD.name='Renamed' THEN RAISE EXCEPTION 'test'; END IF; RETURN OLD; END $$; CREATE CONSTRAINT TRIGGER reject_cronjob_mutation AFTER UPDATE OR DELETE ON cronjobs DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_cronjob_mutation();").unwrap();
    assert_eq!(mutate("PUT",&detail,r#"{"name":"Lost"}"#).status,503);
    assert_eq!(mutate("DELETE",&detail,"").status,503);
    assert_eq!(conn.query("SELECT count(*)::text FROM cronjob_runs WHERE id='mutation-history'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    conn.batch("DROP TRIGGER reject_cronjob_mutation ON cronjobs; DROP FUNCTION reject_cronjob_mutation();").unwrap();
    assert_eq!(mutate("DELETE",&detail,"").status,200);
    assert_eq!(mutate("DELETE",&detail,"").status,404);
    assert_eq!(conn.query("SELECT count(*)::text FROM cronjob_runs WHERE id='mutation-history'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    conn.batch("DELETE FROM cronjobs WHERE id='44444444-4444-4444-8444-444444444444';").unwrap();

}

fn exercise_cronjob_dispatch(db:&Database,workspace:&codetether_api::conversations::access::WorkspaceBinding,read_only:&codetether_api::conversations::access::WorkspaceBinding,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{execution::AgentTask,postgres::{usage::Config,cronjob_dispatch::{dispatch,Request,Trigger},execution_claim::Error},routing};
    let config=Config{password:db.password(),endpoint:db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    let mut conn=db.connect();
    let job="55555555-5555-4555-8555-555555555555";
    conn.query("INSERT INTO cronjobs(id,tenant_id,name,cron_expression,next_run_at,task_template) VALUES ($1,'t1','Dispatch test','* * * * *','2000-01-01',jsonb_build_object('codebase_id',$2::text,'prompt','Run scheduled inspection','metadata',jsonb_build_object('tenant_id','forged','user_id','forged','cronjob_id','forged')))",&[Some(job),Some(workspace.id())]).unwrap();
    let calls=std::cell::Cell::new(0);
    let publish=|task:&AgentTask| {
        let mut probe=db.connect();
        let row=probe.query("SELECT t.status,t.metadata->>'tenant_id',t.metadata->>'cronjob_id',t.metadata->>'user_id',r.status FROM tasks t JOIN cronjob_runs r ON r.task_id=t.id WHERE t.id=$1",&[Some(task.id())]).unwrap().rows;
        assert_eq!(row,vec![vec![Some("pending".into()),Some("t1".into()),Some(job.into()),None,Some("completed".into())]]);
        calls.set(calls.get()+1);Err::<(),()>(())
    };
    let run=|workspace,task,run_id,trigger|dispatch(&config,&routing::Config::default(),Request{workspace,job_id:job,run_id,task_id:task,now,trigger,user_id:None},&publish);
    assert!(matches!(run(read_only,"cron-native-readonly","cron-native-r0",Trigger::Manual),Err(Error::Forbidden)));
    let first=run(workspace,"cron-native-first","cron-native-r1",Trigger::Scheduled).unwrap().unwrap();
    assert!(first.publication.is_err());
    assert!(run(workspace,"cron-native-skipped","cron-native-r2",Trigger::Scheduled).unwrap().is_none());
    conn.query("UPDATE cronjobs SET enabled=false,next_run_at='2000-01-01' WHERE id=$1",&[Some(job)]).unwrap();
    assert!(run(workspace,"cron-native-disabled","cron-native-r2",Trigger::Scheduled).unwrap().is_none());
    assert!(run(workspace,"cron-native-manual","cron-native-r2",Trigger::Manual).unwrap().is_some());
    assert_eq!(calls.get(),2);
    assert!(run(workspace,"cron-native-duplicate","cron-native-r2",Trigger::Manual).is_err());
    assert_eq!(conn.query("SELECT count(*)::text FROM tasks WHERE id='cron-native-duplicate'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    conn.batch("CREATE FUNCTION reject_cron_dispatch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.name='Dispatch test' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_cron_dispatch AFTER UPDATE ON cronjobs DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_cron_dispatch();").unwrap();
    assert!(matches!(run(workspace,"cron-native-rollback","cron-native-r3",Trigger::Manual),Err(Error::OutcomeUnknown)));
    assert_eq!(calls.get(),2);
    assert_eq!(conn.query("SELECT count(*)::text FROM tasks WHERE id='cron-native-rollback'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    conn.batch("DROP TRIGGER reject_cron_dispatch ON cronjobs; DROP FUNCTION reject_cron_dispatch();").unwrap();
    assert_eq!(conn.query("SELECT run_count::text FROM cronjobs WHERE id=$1",&[Some(job)]).unwrap().rows,vec![vec![Some("2".into())]]);
    conn.query("DELETE FROM cronjobs WHERE id=$1",&[Some(job)]).unwrap();
    conn.batch("DELETE FROM tasks WHERE id LIKE 'cron-native-%';").unwrap();
    exercise_cronjob_scan(db, workspace, read_only, now);
}

fn exercise_cronjob_trigger<A:codetether_api::postgres::conversation_runtime::Authenticate>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{http::{Header,Request},json::{self,Value}};
    let request=|id:&str|Request{method:"POST".into(),target:format!("/v1/cronjobs/{id}/trigger"),body:vec![],trailers:vec![],headers:vec![Header{name:"authorization".into(),value:b"Bearer synthetic-test-credential".to_vec()}]};
    let job="66666666-6666-4666-8666-666666666666";
    let mut conn=db.connect();
    let old=conn.query("SELECT billing_model,monthly_spend_limit_cents::text FROM tenants WHERE id='t1'",&[]).unwrap().rows.remove(0);
    conn.batch(r#"UPDATE tenants SET billing_model='subscription',monthly_spend_limit_cents=NULL WHERE id='t1'; INSERT INTO users(id,email,password_hash,tenant_id,status,tasks_limit,concurrency_limit) VALUES ('test','cron-test@example.invalid','unused','t1','active',100,100); INSERT INTO cronjobs(id,tenant_id,name,cron_expression,enabled,task_template) VALUES ('66666666-6666-4666-8666-666666666666','t1','HTTP trigger','* * * * *',false,'{"codebase_id":"w1","prompt":"Scheduled task"}');"#).unwrap();
    let created=runtime.handle(&request(job),now).unwrap();
    assert_eq!(created.status,200,"{}",String::from_utf8_lossy(&created.body));
    let Value::Object(row)=json::parse(std::str::from_utf8(&created.body).unwrap()).unwrap()else{panic!()};
    assert_eq!(row["success"],Value::Bool(true));
    let Value::String(task)=&row["task_id"]else{panic!()};
    assert_eq!(conn.query("SELECT metadata->>'user_id',metadata->>'trigger_mode' FROM tasks WHERE id=$1",&[Some(task)]).unwrap().rows,vec![vec![Some("test".into()),Some("manual".into())]]);
    conn.batch("UPDATE tenants SET monthly_spend_limit_cents=0 WHERE id='t1';").unwrap();
    assert_eq!(runtime.handle(&request(job),now).unwrap().status,402);
    conn.batch("UPDATE tenants SET monthly_spend_limit_cents=NULL WHERE id='t1'; UPDATE users SET tasks_limit=0 WHERE id='test';").unwrap();
    assert_eq!(runtime.handle(&request(job),now).unwrap().status,403);
    conn.batch("UPDATE users SET tasks_limit=100 WHERE id='test'; UPDATE cronjobs SET tenant_id='t2' WHERE id='66666666-6666-4666-8666-666666666666';").unwrap();
    assert_eq!(runtime.handle(&request(job),now).unwrap().status,404);
    conn.batch(r#"UPDATE cronjobs SET tenant_id='t1',task_template='{"codebase_id":"w2"}' WHERE id='66666666-6666-4666-8666-666666666666';"#).unwrap();
    assert_eq!(runtime.handle(&request(job),now).unwrap().status,403);
    let mut anonymous=request(job);anonymous.headers.clear();
    assert_eq!(runtime.handle(&anonymous,now).unwrap().status,401);
    assert_eq!(conn.query("SELECT run_count::text FROM cronjobs WHERE id=$1",&[Some(job)]).unwrap().rows,vec![vec![Some("1".into())]]);
    conn.query("UPDATE cronjobs SET task_template=jsonb_build_object('codebase_id','w1') WHERE id=$1",&[Some(job)]).unwrap();
    let mut internal=request(job);internal.target=format!("/v1/cronjobs/internal/{job}/trigger");
    assert_eq!(runtime.handle(&internal,now).unwrap().status,409);
    let mut shared_only=request(job);shared_only.target=internal.target.clone();shared_only.headers=vec![Header{name:"x-cron-signature".into(),value:b"shared-only".to_vec()}];
    assert_eq!(runtime.handle(&shared_only,now).unwrap().status,401);
    conn.query("UPDATE cronjobs SET task_template=jsonb_build_object('codebase_id','w1','prompt','Internal scheduled'),enabled=true,next_run_at='2000-01-01' WHERE id=$1",&[Some(job)]).unwrap();
    let result=runtime.handle(&internal,now).unwrap();assert_eq!(result.status,200,"{}",String::from_utf8_lossy(&result.body));
    let Value::Object(result)=json::parse(std::str::from_utf8(&result.body).unwrap()).unwrap()else{panic!()};
    let Value::String(internal_task)=&result["task_id"]else{panic!()};
    assert_eq!(conn.query("SELECT metadata->>'trigger_mode' FROM tasks WHERE id=$1",&[Some(internal_task)]).unwrap().rows,vec![vec![Some("scheduled".into())]]);
    assert_eq!(runtime.handle(&internal,now).unwrap().status,409);
    conn.query("DELETE FROM cronjob_runs WHERE task_id=$1",&[Some(internal_task)]).unwrap();
    conn.query("DELETE FROM tasks WHERE id=$1",&[Some(internal_task)]).unwrap();
    struct CronIdentity;
    impl codetether_api::policy::access::IdentityVerifier for CronIdentity {
        fn verify(&self)->Result<json::Object,codetether_api::protocol::rpc::tasks::AccessError>{
            let Value::Object(claims)=json::parse(r#"{"user_id":"test","roles":["admin"],"tenant_id":"t1","auth_source":"keycloak","scopes":[]}"#).unwrap()else{panic!()};Ok(claims)
        }
    }
    let page=||codetether_api::postgres::cronjob_runtime::Page{after:None,limit:10,now};
    assert!(runtime.evaluate_cronjob_page(&CronIdentity,"w2",page()).is_err());
    conn.batch("UPDATE tenants SET monthly_spend_limit_cents=0 WHERE id='t1';").unwrap();
    assert!(runtime.evaluate_cronjob_page(&CronIdentity,"w1",page()).is_err());
    conn.batch("UPDATE tenants SET monthly_spend_limit_cents=NULL WHERE id='t1';").unwrap();
    conn.query("UPDATE cronjobs SET enabled=true,next_run_at='2000-01-01',task_template=jsonb_build_object('workspace_id','w1','prompt','Scheduled runtime') WHERE id=$1",&[Some(job)]).unwrap();
    let scheduled=runtime.evaluate_cronjob_page(&CronIdentity,"w1",page()).unwrap();
    assert_eq!(scheduled.evaluation.dispatched,1);
    assert_eq!(runtime.evaluate_cronjob_page(&CronIdentity,"w1",page()).unwrap().evaluation.dispatched,0);
    let scheduled_task=conn.query("SELECT task_id FROM cronjob_runs WHERE cronjob_id=$1 AND task_id<>$2",&[Some(job),Some(task)]).unwrap().rows[0][0].clone().unwrap();
    conn.query("DELETE FROM tasks WHERE id=$1",&[Some(&scheduled_task)]).unwrap();
    conn.query("DELETE FROM cronjobs WHERE id=$1",&[Some(job)]).unwrap();
    conn.query("DELETE FROM tasks WHERE id=$1",&[Some(task)]).unwrap();
    conn.batch("DELETE FROM users WHERE id='test';").unwrap();
    conn.query("UPDATE tenants SET billing_model=$1,monthly_spend_limit_cents=$2::integer WHERE id='t1'",&[old[0].as_deref(),old[1].as_deref()]).unwrap();
}

fn exercise_cronjob_scan(db:&Database,workspace:&codetether_api::conversations::access::WorkspaceBinding,read_only:&codetether_api::conversations::access::WorkspaceBinding,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{execution::AgentTask,postgres::{usage::Config,cronjob_scan::{evaluate,Evaluation},execution_claim::Error},routing};
    let config=Config{password:db.password(),endpoint:db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    let mut conn=db.connect();
    let ids:Vec<String>=(1..=6).map(|n|format!("77777777-7777-4777-8777-{n:012}")).collect();
    for (i,id) in ids.iter().enumerate(){
        conn.query("INSERT INTO cronjobs(id,tenant_id,name,cron_expression,enabled,next_run_at,task_template) VALUES ($1,$2,'Scan test','* * * * *',$3::boolean,$4::timestamptz,jsonb_build_object('workspace_id',$5::text,'prompt','Scheduled scan'))",&[Some(id),Some(if i==2 {"t2"}else{"t1"}),Some(if i==3 {"false"}else{"true"}),Some(if i==4 {"2099-01-01"}else{"2000-01-01"}),Some(if i==5 {"w2"}else{workspace.id()})]).unwrap();
    }
    let published=std::cell::RefCell::new(Vec::<String>::new());
    let publish=|task:&AgentTask|{published.borrow_mut().push(task.id().into());Err::<(),()>(())};
    let scan=|workspace,after,limit|evaluate(&config,&routing::Config::default(),Evaluation{workspace,after,limit,now},&publish);
    assert!(matches!(scan(read_only,None,1),Err(Error::Forbidden)));
    assert!(matches!(scan(workspace,None,0),Err(Error::Invalid)));
    let first=scan(workspace,None,1).unwrap();
    assert_eq!(first.dispatched,1);assert_eq!(first.publication_failed,1);assert_eq!(first.next_cursor.as_deref(),Some(ids[0].as_str()));
    let second=scan(workspace,first.next_cursor.as_deref(),1).unwrap();
    assert_eq!(second.dispatched,1);assert!(second.next_cursor.is_none());
    assert_eq!(scan(workspace,None,100).unwrap().dispatched,0);
    assert_eq!(published.borrow().len(),2);
    conn.query("UPDATE cronjobs SET next_run_at='2000-01-01' WHERE id=$1",&[Some(&ids[0])]).unwrap();
    conn.batch("CREATE FUNCTION reject_cron_scan() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.name='Scan test' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_cron_scan AFTER UPDATE ON cronjobs DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_cron_scan();").unwrap();
    let uncertain=scan(workspace,None,100).unwrap();
    let attempt=uncertain.uncertain.unwrap();assert_eq!(attempt.job_id,ids[0]);assert!(uncertain.next_cursor.is_none());assert_eq!(published.borrow().len(),2);
    assert_eq!(conn.query("SELECT count(*)::text FROM tasks WHERE id=$1",&[Some(&attempt.task_id)]).unwrap().rows,vec![vec![Some("0".into())]]);
    conn.batch("DROP TRIGGER reject_cron_scan ON cronjobs; DROP FUNCTION reject_cron_scan();").unwrap();
    for id in &ids {conn.query("DELETE FROM cronjobs WHERE id=$1",&[Some(id)]).unwrap();}
    for id in published.borrow().iter(){conn.query("DELETE FROM tasks WHERE id=$1",&[Some(id)]).unwrap();}
}

fn exercise_cronjob_worker<A>(db:&Database,runtime:&mut codetether_api::postgres::conversation_runtime::Runtime<A>,identity:&impl codetether_api::policy::access::IdentityVerifier) {
    use codetether_api::{json::{Object,Value},policy::access::IdentityVerifier,postgres::{cronjob_worker::{Options,Status},execution_claim::Error},protocol::rpc::tasks::AccessError};
    use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
    struct Live { claims:Object, revoked:AtomicBool }
    impl IdentityVerifier for Live {
        fn verify(&self)->Result<Object,AccessError>{
            let mut claims=self.claims.clone();
            if self.revoked.load(Ordering::SeqCst) { claims.insert("roles".into(),Value::Array(vec![Value::String("viewer".into())])); }
            Ok(claims)
        }
    }
    let mut claims=identity.verify().unwrap();
    claims.insert("tenant_id".into(),Value::String("cronjob-worker".into()));
    let live=Arc::new(Live{claims,revoked:AtomicBool::new(false)});
    let workspace="cronjob-worker-space";
    let options=||Options{interval:Duration::from_millis(20),page_size:1};
    let wait=|runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,check:&dyn Fn(&Status)->bool| {
        let deadline=std::time::Instant::now()+Duration::from_secs(10);
        loop {
            let status=runtime.loops.cronjob_status(workspace).unwrap().unwrap();
            if check(&status) { return status; }
            assert!(std::time::Instant::now()<deadline,"cron status: {status:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let mut probe=db.connect();
    probe.batch(r#"INSERT INTO tenants(id,realm_name,billing_model) VALUES ('cronjob-worker','cronjob-worker','subscription');
        INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('cronjob-worker-space','Cron','/cronjob-worker','cronjob-worker');
        INSERT INTO cronjobs(id,tenant_id,name,cron_expression,task_template)
        SELECT ('88888888-8888-4888-8888-'||lpad(n::text,12,'0'))::uuid,'cronjob-worker','Job','0 0 1 1 *','{"codebase_id":"cronjob-worker-space","prompt":"Run"}'::jsonb FROM generate_series(1,3) n;"#).unwrap();
    assert!(matches!(runtime.start_cronjob_worker(live.clone(),workspace,Options{page_size:0,..options()}),Err(Error::Invalid)));
    live.revoked.store(true,Ordering::SeqCst);
    assert!(matches!(runtime.start_cronjob_worker(live.clone(),workspace,options()),Err(Error::Forbidden)));
    live.revoked.store(false,Ordering::SeqCst);
    assert!(matches!(runtime.start_cronjob_worker(live.clone(),"w2",options()),Err(Error::Forbidden)));
    runtime.start_cronjob_worker(live.clone(),workspace,options()).unwrap();
    assert!(matches!(runtime.start_cronjob_worker(live.clone(),workspace,options()),Err(Error::Conflict)));
    let status=wait(runtime,&|s|s.dispatched==3 || s.halted.is_some());
    assert!(status.halted.is_none(),"{status:?}");
    let status=runtime.loops.stop_cronjobs(workspace).unwrap().unwrap();
    assert_eq!(status.dispatched,3);
    assert!(status.ticks>=3);
    assert_eq!(status.publication_failed,3);
    assert!(status.cursor.is_none());
    assert_eq!(probe.query("SELECT count(*)::text FROM cronjob_runs WHERE tenant_id='cronjob-worker'",&[]).unwrap().rows,vec![vec![Some("3".into())]]);
    // Live authorization is rechecked even when no rules are due.
    runtime.start_cronjob_worker(live.clone(),workspace,options()).unwrap();
    wait(runtime,&|s|s.ticks>=1);
    live.revoked.store(true,Ordering::SeqCst);
    let status=wait(runtime,&|s|s.halted.is_some());
    assert_eq!(status.halted,Some(Error::Forbidden));
    assert_eq!(status.dispatched,0);
    runtime.loops.stop_cronjobs(workspace).unwrap();
    live.revoked.store(false,Ordering::SeqCst);
    // A failed deferred commit retains the exact rule/task/run IDs and stops.
    probe.batch("UPDATE cronjobs SET next_run_at=NULL WHERE tenant_id='cronjob-worker'; CREATE FUNCTION reject_cronjob_worker() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id::text='88888888-8888-4888-8888-000000000001' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_cronjob_worker AFTER UPDATE ON cronjobs DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_cronjob_worker();").unwrap();
    runtime.start_cronjob_worker(live.clone(),workspace,options()).unwrap();
    let status=wait(runtime,&|s|s.halted.is_some());
    assert_eq!(status.halted,Some(Error::OutcomeUnknown));
    assert_eq!(status.dispatched,0);
    let attempt=status.uncertain.unwrap();
    assert_eq!(attempt.job_id,"88888888-8888-4888-8888-000000000001");
    assert_eq!(probe.query("SELECT count(*)::text FROM tasks WHERE id=$1",&[Some(&attempt.task_id)]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(probe.query("SELECT count(*)::text FROM cronjob_runs WHERE id=$1",&[Some(&attempt.run_id)]).unwrap().rows,vec![vec![Some("0".into())]]);
    runtime.loops.stop_cronjobs(workspace).unwrap();
    probe.batch("DROP TRIGGER reject_cronjob_worker ON cronjobs; DROP FUNCTION reject_cronjob_worker(); UPDATE cronjobs SET next_run_at=NOW()+interval '1 year' WHERE tenant_id='cronjob-worker';").unwrap();
    runtime.start_cronjob_worker(live,workspace,Options{interval:Duration::from_secs(3600),..options()}).unwrap();
    wait(runtime,&|s|s.ticks>=1);
    let start=std::time::Instant::now();
    runtime.loops.shutdown().unwrap();
    assert!(start.elapsed()<Duration::from_secs(2));
    assert!(runtime.loops.cronjob_status(workspace).unwrap().is_none());
    probe.batch("DELETE FROM autonomous_decisions WHERE tenant_id='cronjob-worker'; DELETE FROM cronjobs WHERE tenant_id='cronjob-worker'; DELETE FROM tasks WHERE tenant_id='cronjob-worker'; DELETE FROM workspaces WHERE tenant_id='cronjob-worker'; DELETE FROM tenants WHERE id='cronjob-worker';").unwrap();
}

fn exercise_cronjob_reconcile<A>(db:&Database,runtime:&mut codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{cron::{self,Cluster,ClusterError},json::{self,Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{cronjob_reconcile::{reconcile,Request},loop_http::Services,execution_claim::Error}};
    struct Identity;
    impl IdentityVerifier for Identity {fn verify(&self)->Result<Object,AccessError>{let Value::Object(v)=json::parse(r#"{"user_id":"test","roles":["admin"],"tenant_id":"t1","auth_source":"keycloak","scopes":[]}"#).unwrap()else{panic!()};Ok(v)}}
    struct Fake{writes:usize,fail:bool}
    impl Cluster for Fake {
        fn ready(&self)->bool{true}
        fn namespace_exists(&mut self,ns:&str)->Result<(),ClusterError>{assert_eq!(ns,"default");Ok(())}
        fn cronjob_exists(&mut self,_:&str,_:&str)->Result<(),ClusterError>{Err(ClusterError::NotFound)}
        fn patch(&mut self,_:&str,_:&str,_:&Value)->Result<(),ClusterError>{panic!()}
        fn create(&mut self,ns:&str,body:&Value)->Result<(),ClusterError>{assert_eq!(ns,"default");assert!(json::encode(body).contains("batch/v1"));self.writes+=1;if self.fail{Err(ClusterError::OutcomeUnknown)}else{Ok(())}}
        fn delete(&mut self,_:&str,_:&str)->Result<(),ClusterError>{self.writes+=1;if self.fail{Err(ClusterError::OutcomeUnknown)}else{Ok(())}}
    }
    let backend=cron::Runtime::from_lookup("default",true,|key|if key=="CRON_DRIVER"{Some("knative".into())}else{None});
    let config=cron::Config::from_lookup(|key|if key=="CRON_INTERNAL_TOKEN"{Some("test-only".into())}else{None}).unwrap();
    let job="aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let run=|cluster:&mut Fake|reconcile(Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},&Identity,Request{job_id:job,backend:&backend,config:&config,now},cluster);
    let mut conn=db.connect();
    conn.query("INSERT INTO cronjobs(id,tenant_id,name,cron_expression) VALUES ($1,'t1','Reconcile','* * * * *')",&[Some(job)]).unwrap();
    let mut fake=Fake{writes:0,fail:false};
    let result=run(&mut fake).unwrap();assert_eq!(result.action,cron::Action::Created);assert_eq!(fake.writes,1);
    assert_eq!(conn.query("SELECT scheduler_namespace,scheduler_resource_name,(scheduler_last_synced_at=$2::timestamptz)::text FROM cronjobs WHERE id=$1",&[Some(job),Some(&now.isoformat())]).unwrap().rows,vec![vec![Some("default".into()),Some(cron::resource_name(job)),Some("true".into())]]);
    conn.query("UPDATE cronjobs SET tenant_id='t2' WHERE id=$1",&[Some(job)]).unwrap();
    assert!(matches!(run(&mut fake),Err(Error::Forbidden)));assert_eq!(fake.writes,1);
    conn.query("UPDATE cronjobs SET tenant_id='t1',scheduler_namespace='other' WHERE id=$1",&[Some(job)]).unwrap();
    assert!(matches!(run(&mut fake),Err(Error::Conflict)));assert_eq!(fake.writes,1);
    conn.query("UPDATE cronjobs SET scheduler_namespace=NULL,scheduler_resource_name=NULL,scheduler_last_synced_at=NULL WHERE id=$1",&[Some(job)]).unwrap();
    fake.fail=true;assert!(matches!(run(&mut fake),Err(Error::OutcomeUnknown)));
    assert_eq!(conn.query("SELECT scheduler_namespace FROM cronjobs WHERE id=$1",&[Some(job)]).unwrap().rows,vec![vec![None]]);
    fake.fail=false;
    conn.batch("CREATE FUNCTION reject_cron_metadata() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.name='Reconcile' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER reject_cron_metadata AFTER UPDATE ON cronjobs DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_cron_metadata();").unwrap();
    assert!(matches!(run(&mut fake),Err(Error::OutcomeUnknown)));assert_eq!(fake.writes,3);
    assert_eq!(conn.query("SELECT scheduler_namespace FROM cronjobs WHERE id=$1",&[Some(job)]).unwrap().rows,vec![vec![None]]);
    conn.batch("DROP TRIGGER reject_cron_metadata ON cronjobs; DROP FUNCTION reject_cron_metadata();").unwrap();
    use codetether_api::postgres::cronjob_reconcile::{reconcile_page,Page};
    let other="bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    let foreign="cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    conn.query("INSERT INTO cronjobs(id,tenant_id,name,cron_expression,enabled) VALUES ($1,'t1','Disabled','* * * * *',false),($2,'t2','Foreign','* * * * *',true)",&[Some(other),Some(foreign)]).unwrap();
    let scan=|identity:&Identity,after,limit,cluster:&mut Fake|reconcile_page(Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},identity,Page{backend:&backend,config:&config,now,after,limit},cluster);
    assert!(matches!(scan(&Identity,None,0,&mut fake),Err(Error::Invalid)));
    let first=scan(&Identity,None,1,&mut fake).unwrap();
    assert_eq!(first.reconciled.len(),1);assert_eq!(first.reconciled[0].job_id,job);assert_eq!(first.next_cursor.as_deref(),Some(job));
    let second=scan(&Identity,first.next_cursor.as_deref(),1,&mut fake).unwrap();
    assert_eq!(second.reconciled.len(),1);assert_eq!(second.reconciled[0].job_id,other);assert!(second.next_cursor.is_none());
    let before=fake.writes;fake.fail=true;
    let stopped=scan(&Identity,None,100,&mut fake).unwrap();
    assert_eq!(stopped.halted,Some((job.into(),Error::OutcomeUnknown)));assert!(stopped.next_cursor.is_none());assert_eq!(fake.writes,before+1);
    conn.query("DELETE FROM cronjobs WHERE id=$1 OR id=$2",&[Some(other),Some(foreign)]).unwrap();
    use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
    struct Live(AtomicBool);
    impl IdentityVerifier for Live { fn verify(&self)->Result<Object,AccessError>{
        if self.0.load(Ordering::SeqCst) { Err(AccessError::Unauthenticated) } else { Identity.verify() }
    }}
    let live=Arc::new(Live(AtomicBool::new(false)));
    let options=|interval|codetether_api::postgres::cron_reconcile_worker::Options{
        interval,page_size:1,backend:backend.clone(),config:cron::Config::from_lookup(|key|if key=="CRON_INTERNAL_TOKEN"{Some("test-only".into())}else{None}).unwrap(),
    };
    let wait=|runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,halt:bool|{
        let deadline=std::time::Instant::now()+Duration::from_secs(10);
        loop {
            let status=runtime.loops.cron_reconcile_status("t1").unwrap().unwrap();
            if if halt {status.halted.is_some()} else {status.reconciled>0} {break status;}
            assert!(std::time::Instant::now()<deadline,"{status:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    runtime.start_cron_reconcile_worker(live.clone(),options(Duration::from_millis(20)),Fake{writes:0,fail:false}).unwrap();
    assert!(matches!(runtime.start_cron_reconcile_worker(live.clone(),options(Duration::from_millis(20)),Fake{writes:0,fail:false}),Err(Error::Conflict)));
    wait(runtime,false);
    live.0.store(true,Ordering::SeqCst);
    assert_eq!(wait(runtime,true).halted,Some(Error::Forbidden));
    runtime.loops.stop_cron_reconcile("t1").unwrap();
    live.0.store(false,Ordering::SeqCst);
    runtime.start_cron_reconcile_worker(live.clone(),options(Duration::from_millis(20)),Fake{writes:0,fail:true}).unwrap();
    let halted=wait(runtime,true);assert_eq!(halted.halted,Some(Error::OutcomeUnknown));assert_eq!(halted.halted_job.as_deref(),Some(job));
    runtime.loops.stop_cron_reconcile("t1").unwrap();
    runtime.start_cron_reconcile_worker(live,options(Duration::from_secs(3600)),Fake{writes:0,fail:false}).unwrap();
    wait(runtime,false);
    let started=std::time::Instant::now();runtime.loops.shutdown().unwrap();
    assert!(started.elapsed()<Duration::from_secs(2));assert!(runtime.loops.cron_reconcile_status("t1").unwrap().is_none());
    conn.query("UPDATE cronjobs SET deletion_requested_at=NOW(),enabled=false WHERE id=$1",&[Some(job)]).unwrap();
    conn.query("INSERT INTO cronjob_runs(id,cronjob_id,tenant_id,status) VALUES ('delete-reconcile-history',$1,'t1','completed')",&[Some(job)]).unwrap();
    let run=|cluster:&mut Fake|reconcile(Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},&Identity,Request{job_id:job,backend:&backend,config:&config,now},cluster);
    fake.fail=true;assert!(matches!(run(&mut fake),Err(Error::OutcomeUnknown)));
    assert_eq!(conn.query("SELECT count(*)::text FROM cronjobs WHERE id=$1",&[Some(job)]).unwrap().rows,vec![vec![Some("1".into())]]);
    fake.fail=false;
    conn.batch("CREATE FUNCTION reject_cron_delete() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test'; END $$; CREATE CONSTRAINT TRIGGER reject_cron_delete AFTER DELETE ON cronjobs DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_cron_delete();").unwrap();
    assert!(matches!(run(&mut fake),Err(Error::OutcomeUnknown)));
    assert_eq!(conn.query("SELECT count(*)::text FROM cronjob_runs WHERE id='delete-reconcile-history'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    conn.batch("DROP TRIGGER reject_cron_delete ON cronjobs; DROP FUNCTION reject_cron_delete();").unwrap();
    assert_eq!(run(&mut fake).unwrap().action,cron::Action::Deleted);
    assert_eq!(conn.query("SELECT count(*)::text FROM cronjob_runs WHERE id='delete-reconcile-history'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);

}

fn exercise_conversion_stats<A:codetether_api::postgres::conversation_runtime::Authenticate>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{http::{Header,Request},json::{self,Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError};
    let request=|suffix:&str|Request{method:"GET".into(),target:format!("/v1/proactive/conversions/stats{suffix}"),body:vec![],trailers:vec![],headers:vec![Header{name:"authorization".into(),value:b"Bearer synthetic-test-credential".to_vec()}]};
    let read=|suffix|{let r=runtime.handle(&request(suffix),now).unwrap();assert_eq!(r.status,200,"{}",String::from_utf8_lossy(&r.body));let Value::Object(row)=json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap()else{panic!()};let Value::Object(stats)=row["stats"].clone()else{panic!()};assert_eq!(row["running"],Value::Bool(false));stats};
    assert_eq!(read("")["total_conversions"],Value::from(0_u64));
    let mut conn=db.connect();
    conn.query("INSERT INTO conversion_events(id,event_type,value_dollars,funnel_forwarded,google_forwarded,created_at) VALUES ('stats-a','signup',1.25,true,false,$1::timestamptz),('stats-b','signup',2.75,false,true,$1::timestamptz),('stats-old','subscription',99,false,false,$1::timestamptz-interval '40 days')",&[Some(&now.isoformat())]).unwrap();
    let stats=read("");assert_eq!(stats["total_conversions"],Value::from(2_u64));
    assert_eq!(json::encode(&stats["total_value"]).parse::<f64>().unwrap(),4.0);
    let Value::Array(groups)=&stats["by_type"]else{panic!()};let Value::Object(group)=&groups[0]else{panic!()};
    assert_eq!(group["event_type"],Value::String("signup".into()));assert_eq!(group["funnel_tracked"],Value::from(1_u64));assert_eq!(group["google_tracked"],Value::from(1_u64));
    assert_eq!(read("?days=365")["total_conversions"],Value::from(3_u64));
    for suffix in ["?days=0","?days=366","?days=2&days=3","?tenant_id=t1"]{assert_eq!(runtime.handle(&request(suffix),now).unwrap().status,422);}
    let mut anonymous=request("");anonymous.headers.clear();assert_eq!(runtime.handle(&anonymous,now).unwrap().status,401);
    struct Viewer;
    impl IdentityVerifier for Viewer {fn verify(&self)->Result<Object,AccessError>{let Value::Object(v)=json::parse(r#"{"user_id":"test","roles":["viewer"],"tenant_id":"t1","auth_source":"keycloak","scopes":[]}"#).unwrap()else{panic!()};Ok(v)}}
    assert_eq!(codetether_api::postgres::conversion_stats::handle(&request(""),&Viewer,codetether_api::postgres::loop_http::Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},now).status,403);
    conn.query("INSERT INTO conversion_events(id,event_type,created_at) SELECT 'stats-large-'||n,repeat('x',1800)||n,$1::timestamptz FROM generate_series(1,600) n",&[Some(&now.isoformat())]).unwrap();
    assert_eq!(runtime.handle(&request(""),now).unwrap().status,413);
    conn.batch("DELETE FROM conversion_events WHERE id IN ('stats-a','stats-b','stats-old') OR id LIKE 'stats-large-%';").unwrap();
    use codetether_api::postgres::{conversion_record::{self,Event},execution_claim::Error};
    let mut event=Event{event_type:"signup".into(),email:Some("test@example.invalid".into()),user_id:None,session_id:None,gclid:None,variant_ids:Object::new(),value_cents:None,order_id:Some("same-order".into()),metadata:Object::new()};
    conversion_record::record(&runtime.database,"record-default",&event,now).unwrap();
    assert_eq!(conversion_record::record(&runtime.database,"record-default",&event,now),Err(Error::Conflict));
    event.value_cents=Some(0);
    conversion_record::record(&runtime.database,"record-zero",&event,now).unwrap();
    event.value_cents=Some(123);
    conversion_record::record(&runtime.database,"record-exact",&event,now).unwrap();
    let stored=conn.query("SELECT id,value_dollars::text,funnel_forwarded::text,google_forwarded::text FROM conversion_events WHERE id LIKE 'record-%' ORDER BY id",&[]).unwrap();
    assert_eq!(stored.rows.len(),3);
    for (row,value) in stored.rows.iter().zip(["5.00","1.23","0.00"]){assert_eq!(row[1].as_deref(),Some(value));assert_eq!(row[2].as_deref(),Some("false"));assert_eq!(row[3].as_deref(),Some("false"));}
    use codetether_api::postgres::conversion_delivery::{self,Target,Outcome,Sender};
    struct Probe<'a>{db:&'a Database,calls:usize,outcome:Outcome}
    impl Sender for Probe<'_>{fn send(&mut self,target:Target,body:&Value)->Outcome{
        self.calls+=1;
        let mut c=self.db.connect();
        assert!(!c.query("SELECT conversion_id FROM conversion_deliveries WHERE state='sending'",&[]).unwrap().rows.is_empty());
        let Value::Object(body)=body else{panic!()};
        if target==Target::Google {assert_eq!(body["action"],Value::String("track".into()));assert_eq!(body["orderId"],Value::String("same-order".into()));}
        self.outcome
    }}
    let mut sender=Probe{db,calls:0,outcome:Outcome::Delivered};
    assert_eq!(conversion_delivery::deliver(&runtime.database,"record-exact",Target::Funnel,now,&mut sender),Ok(Outcome::Skipped));
    assert_eq!(sender.calls,0);
    assert_eq!(conversion_delivery::deliver(&runtime.database,"record-exact",Target::Google,now,&mut sender),Ok(Outcome::Delivered));
    assert_eq!(conversion_delivery::deliver(&runtime.database,"record-exact",Target::Google,now,&mut sender),Ok(Outcome::Delivered));
    assert_eq!(sender.calls,1);
    sender.outcome=Outcome::Unknown;
    assert_eq!(conversion_delivery::deliver(&runtime.database,"record-zero",Target::Google,now,&mut sender),Ok(Outcome::Unknown));
    assert_eq!(conversion_delivery::deliver(&runtime.database,"record-zero",Target::Google,now,&mut sender),Ok(Outcome::AlreadyAttempted));
    assert_eq!(sender.calls,2);
    conn.batch("CREATE FUNCTION reject_delivery_finish() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test finish failure'; END $$; CREATE CONSTRAINT TRIGGER reject_delivery_finish AFTER UPDATE ON conversion_deliveries DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_delivery_finish();").unwrap();
    sender.outcome=Outcome::Delivered;
    assert_eq!(conversion_delivery::deliver(&runtime.database,"record-default",Target::Google,now,&mut sender),Err(Error::OutcomeUnknown));
    assert_eq!(conversion_delivery::deliver(&runtime.database,"record-default",Target::Google,now,&mut sender),Ok(Outcome::AlreadyAttempted));
    assert_eq!(sender.calls,3);
    let uncertain=conn.query("SELECT state FROM conversion_deliveries WHERE conversion_id='record-default'",&[]).unwrap();
    assert_eq!(uncertain.rows[0][0].as_deref(),Some("sending"));
    let flags=conn.query("SELECT google_forwarded::text FROM conversion_events WHERE id='record-default'",&[]).unwrap();
    assert_eq!(flags.rows[0][0].as_deref(),Some("false"));
    conn.batch("DROP TRIGGER reject_delivery_finish ON conversion_deliveries; DROP FUNCTION reject_delivery_finish();").unwrap();
    conn.batch("CREATE FUNCTION reject_conversion_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_conversion_commit AFTER INSERT ON conversion_events DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_conversion_commit();").unwrap();
    assert_eq!(conversion_record::record(&runtime.database,"record-uncertain",&event,now),Err(Error::OutcomeUnknown));
    assert!(conn.query("SELECT id FROM conversion_events WHERE id='record-uncertain'",&[]).unwrap().rows.is_empty());
    conn.batch("DROP TRIGGER reject_conversion_commit ON conversion_events; DROP FUNCTION reject_conversion_commit(); DELETE FROM conversion_events WHERE id LIKE 'record-%';").unwrap();
    use codetether_api::postgres::conversion_retry;
    use std::sync::{Arc,atomic::{AtomicUsize,Ordering}};
    struct Admin;
    impl IdentityVerifier for Admin{fn verify(&self)->Result<Object,AccessError>{let Value::Object(v)=json::parse(r#"{"user_id":"test","roles":["admin"],"tenant_id":"t1","auth_source":"keycloak","scopes":[]}"#).unwrap()else{panic!()};Ok(v)}}
    struct RetrySender(Arc<AtomicUsize>,Outcome);
    impl Sender for RetrySender{fn send(&mut self,_:Target,_:&Value)->Outcome{self.0.fetch_add(1,Ordering::SeqCst);self.1}}
    let calls=Arc::new(AtomicUsize::new(0));
    let services=||codetether_api::postgres::loop_http::Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
    let retry_request=Request{method:"POST".into(),target:conversion_retry::PATH.into(),headers:vec![],body:vec![],trailers:vec![]};
    assert_eq!(runtime.handle(&retry_request,now).unwrap().status,401);
    assert_eq!(conversion_retry::handle_with::<RetrySender>(&retry_request,&Viewer,services(),now,||panic!("unauthorized factory")).status,403);
    let bad=Request{method:"GET".into(),target:conversion_retry::PATH.into(),headers:vec![],body:vec![],trailers:vec![]};
    assert_eq!(conversion_retry::handle_with::<RetrySender>(&bad,&Admin,services(),now,||panic!("invalid method factory")).status,405);
    assert_eq!(conversion_retry::handle_with::<RetrySender>(&retry_request,&Admin,services(),now,||None).status,503);
    let run=|outcome|{let response=conversion_retry::handle_with(&retry_request,&Admin,services(),now,||Some(RetrySender(calls.clone(),outcome)));assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));let Value::Object(body)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};body};
    conn.query("INSERT INTO conversion_events(id,event_type,email,session_id,google_forwarded,created_at) VALUES ('retry-a','signup','test@example.invalid','session',false,$1::timestamptz),('retry-b','signup','test@example.invalid','session',true,$1::timestamptz),('retry-old','signup','old@example.invalid',NULL,false,$1::timestamptz-interval '8 days'),('retry-gclid','signup',NULL,NULL,false,$1::timestamptz)",&[Some(&now.isoformat())]).unwrap();
    let report=run(Outcome::Delivered);assert_eq!(report["retried"],Value::from(2_u64));assert_eq!(report["delivered"],Value::from(3_u64));assert_eq!(calls.load(Ordering::SeqCst),3);
    assert_eq!(run(Outcome::Delivered)["retried"],Value::from(0_u64));assert_eq!(calls.load(Ordering::SeqCst),3);
    conn.query("INSERT INTO conversion_events(id,event_type,email,created_at) VALUES ('retry-c','signup','test@example.invalid',$1::timestamptz),('retry-d','signup','test@example.invalid',$1::timestamptz)",&[Some(&now.isoformat())]).unwrap();
    let report=run(Outcome::Unknown);assert_eq!(report["retried"],Value::from(1_u64));assert_ne!(report["halted"],Value::Null);assert_eq!(calls.load(Ordering::SeqCst),4);
    assert_eq!(run(Outcome::Delivered)["retried"],Value::from(1_u64));assert_eq!(calls.load(Ordering::SeqCst),5);
    conn.query("INSERT INTO conversion_events(id,event_type,email,created_at) SELECT 'retry-page-'||n,'signup','test@example.invalid',$1::timestamptz FROM generate_series(1,51) n",&[Some(&now.isoformat())]).unwrap();
    assert_eq!(run(Outcome::Delivered)["retried"],Value::from(50_u64));
    assert_eq!(run(Outcome::Delivered)["retried"],Value::from(1_u64));
    conn.batch("DELETE FROM conversion_events WHERE id LIKE 'retry-%'").unwrap();


}


fn exercise_playbook_admission<A:codetether_api::postgres::conversation_runtime::Authenticate>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{playbook_admission::{self,Admission,Request},execution_claim::Error,loop_http::Services}};
    struct Identity(&'static str);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(v)=json::parse(&format!(r#"{{"user_id":"admin-test","roles":["{}"],"tenant_id":"t1","auth_source":"keycloak","scopes":[]}}"#,self.0)).unwrap()else{panic!()};Ok(v)}}
    let empty=Object::new();
    let services=||Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
    assert_eq!(playbook_admission::admit(services(),&Identity("viewer"),Request{id:"admission-denied",playbook:"roas_recovery",trigger:&empty,now}),Err(Error::Forbidden));
    assert_eq!(playbook_admission::admit(services(),&Identity("admin"),Request{id:"admission-invalid",playbook:"not-a-playbook",trigger:&empty,now}),Err(Error::Invalid));
    let barrier=std::sync::Arc::new(std::sync::Barrier::new(6));
    let results=std::thread::scope(|scope|{
        let mut threads=vec![];
        for n in 0..6{
            let database=runtime.database.clone();let opa=runtime.opa.clone();let roles=runtime.roles.clone();let barrier=barrier.clone();
            threads.push(scope.spawn(move||{barrier.wait();playbook_admission::admit(Services{database:&database,opa:&opa,roles:&roles},&Identity("admin"),Request{id:&format!("admission-{n}"),playbook:"roas_recovery",trigger:&Object::new(),now})}));
        }
        threads.into_iter().map(|t|t.join().unwrap()).collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|r|**r==Ok(Admission::Admitted)).count(),3,"{results:?}");
    assert_eq!(results.iter().filter(|r|**r==Ok(Admission::DailyCapReached)).count(),3,"{results:?}");
    let mut conn=db.connect();
    let rows=conn.query("SELECT id FROM marketing_playbook_runs WHERE playbook='roas_recovery'",&[]).unwrap();assert_eq!(rows.rows.len(),3);
    let id=rows.rows[0][0].as_deref().unwrap();
    assert_eq!(playbook_admission::admit(services(),&Identity("admin"),Request{id,playbook:"roas_recovery",trigger:&empty,now}),Err(Error::Conflict));
    assert_eq!(conn.query("SELECT count(*)::text FROM autonomous_decisions WHERE id LIKE 'playbook-start:admission-%'",&[]).unwrap().rows[0][0].as_deref(),Some("3"));
    conn.batch("UPDATE marketing_playbook_daily_runs SET run_day=run_day-1 WHERE playbook='roas_recovery'").unwrap();
    assert_eq!(playbook_admission::admit(services(),&Identity("admin"),Request{id:"admission-next-day",playbook:"roas_recovery",trigger:&empty,now}),Ok(Admission::Admitted));
    use codetether_api::{marketing::{Executor,Step,Failure},postgres::playbook_execution};
    use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
    struct Live(Arc<AtomicBool>);
    impl IdentityVerifier for Live{fn verify(&self)->Result<Object,AccessError>{Identity(if self.0.load(Ordering::SeqCst){"admin"}else{"viewer"}).verify()}}
    struct Execute<'a>{db:&'a Database,calls:usize,revoke:Option<Arc<AtomicBool>>}
    impl Executor for Execute<'_>{fn execute(&mut self,step:&Step)->Result<Value,Failure>{
        self.calls+=1;
        let mut conn=self.db.connect();
        assert!(!conn.query("SELECT run_id FROM marketing_playbook_steps WHERE step_name=$1 AND status='started'",&[Some(step.name)]).unwrap().rows.is_empty());
        if let Some(live)=&self.revoke{live.store(false,Ordering::SeqCst);}
        Ok(Value::Null)
    }}
    let mut executor=Execute{db,calls:0,revoke:None};
    let completed=playbook_execution::run(services(),&Identity("admin"),id,&mut executor).unwrap();
    let Value::Object(completed)=completed else{panic!()};assert_eq!(completed["success"],Value::Bool(true));assert_eq!(executor.calls,4);
    assert_eq!(playbook_execution::run(services(),&Identity("admin"),id,&mut executor),Err(Error::Conflict));assert_eq!(executor.calls,4);
    let live=Arc::new(AtomicBool::new(true));let mut executor=Execute{db,calls:0,revoke:Some(live.clone())};
    let second=rows.rows[1][0].as_deref().unwrap();
    let halted=playbook_execution::run(services(),&Live(live),second,&mut executor).unwrap();
    let Value::Object(halted)=halted else{panic!()};assert_eq!(halted["halted"],Value::Bool(true));assert_eq!(executor.calls,1);
    assert_eq!(conn.query("SELECT status FROM marketing_playbook_runs WHERE id=$1",&[Some(second)]).unwrap().rows[0][0].as_deref(),Some("unknown"));
    conn.batch("CREATE FUNCTION reject_step_finish() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test step commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_step_finish AFTER UPDATE ON marketing_playbook_steps DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_step_finish();").unwrap();
    let third=rows.rows[2][0].as_deref().unwrap();let mut executor=Execute{db,calls:0,revoke:None};
    let uncertain=playbook_execution::run(services(),&Identity("admin"),third,&mut executor).unwrap();
    let Value::Object(uncertain)=uncertain else{panic!()};assert_eq!(uncertain["halted"],Value::Bool(true));assert_eq!(executor.calls,1);
    assert_eq!(conn.query("SELECT status FROM marketing_playbook_steps WHERE run_id=$1",&[Some(third)]).unwrap().rows[0][0].as_deref(),Some("started"));
    conn.batch("DROP TRIGGER reject_step_finish ON marketing_playbook_steps; DROP FUNCTION reject_step_finish();").unwrap();
    conn.batch("CREATE FUNCTION reject_playbook_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test playbook commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_playbook_commit AFTER INSERT ON autonomous_decisions DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_playbook_commit();").unwrap();
    let mut executor=Execute{db,calls:0,revoke:None};
    assert_eq!(playbook_execution::run(services(),&Identity("admin"),"admission-next-day",&mut executor),Err(Error::OutcomeUnknown));assert_eq!(executor.calls,4);
    assert_eq!(conn.query("SELECT status FROM marketing_playbook_runs WHERE id='admission-next-day'",&[]).unwrap().rows[0][0].as_deref(),Some("running"));
    assert_eq!(playbook_execution::run(services(),&Identity("admin"),"admission-next-day",&mut executor),Err(Error::Conflict));assert_eq!(executor.calls,4);
    assert_eq!(playbook_admission::admit(services(),&Identity("admin"),Request{id:"admission-uncertain",playbook:"creative_refresh",trigger:&empty,now}),Err(Error::OutcomeUnknown));
    assert!(conn.query("SELECT id FROM marketing_playbook_runs WHERE id='admission-uncertain'",&[]).unwrap().rows.is_empty());
    assert!(conn.query("SELECT playbook FROM marketing_playbook_daily_runs WHERE playbook='creative_refresh'",&[]).unwrap().rows.is_empty());
    conn.batch("DROP TRIGGER reject_playbook_commit ON autonomous_decisions; DROP FUNCTION reject_playbook_commit(); DELETE FROM autonomous_decisions WHERE id LIKE 'playbook-start:admission-%' OR id LIKE 'playbook-finish:admission-%'; DELETE FROM marketing_playbook_runs WHERE id LIKE 'admission-%'; DELETE FROM marketing_playbook_daily_runs;").unwrap();
    use codetether_api::{http::{self,Request as HttpRequest},postgres::playbook_http};
    use std::sync::atomic::AtomicUsize;
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let address=listener.local_addr().unwrap();
    let stop=Arc::new(AtomicBool::new(false));let shutdown=stop.clone();let calls=Arc::new(AtomicUsize::new(0));let count=calls.clone();
    let gateway=std::thread::spawn(move||http::serve(listener,Default::default(),shutdown,move|request|{
        assert_eq!(request.headers.iter().find(|h|h.name.eq_ignore_ascii_case("authorization")).map(|h|h.value.as_slice()),Some(b"Bearer gateway-token".as_slice()));
        count.fetch_add(1,Ordering::SeqCst);
        let body=match (request.method.as_str(),request.path()){
            ("GET","/api/optimization/report")=>r#"{"funnelBrain":{"allVariants":[]},"adBrain":{"roas":3}}"#,
            ("POST","/api/google/sync")=>{
                assert_eq!(request.headers.iter().find(|h|h.name.eq_ignore_ascii_case("x-api-key")).map(|h|h.value.as_slice()),Some(b"service-key".as_slice()));
                assert_eq!(json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap(),json::parse(r#"{"dailyBudgetDollars":50,"dryRun":false}"#).unwrap());
                r#"{"mode":"applied","optimizationRun":true,"decisions":[]}"#
            },_=>panic!("unexpected action"),
        };
        http::Response::json(200,&json::parse(body).unwrap())
    }).unwrap());
    let mut request=HttpRequest{method:"POST".into(),target:format!("{}conversion_spike",playbook_http::PREFIX),headers:vec![],body:vec![],trailers:vec![]};
    let status_request=http::Request{method:"GET".into(),target:"/v1/proactive/orchestrator/status".into(),headers:vec![http::Header{name:"authorization".into(),value:b"Bearer synthetic-test-credential".to_vec()}],body:vec![],trailers:vec![]};
    let read_status=||{let response=runtime.handle(&status_request,now).unwrap();assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));let Value::Object(body)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};body};
    let status=read_status();assert_eq!(status["total_executions"],Value::from(0_u64));assert_eq!(status["last_execution"],Value::Null);assert_eq!(status["running"],Value::Bool(false));
    assert_eq!(codetether_api::postgres::playbook_status::handle(&status_request,&Identity("viewer"),services(),now).status,403);
    assert_eq!(runtime.handle(&request,now).unwrap().status,401);
    assert_eq!(playbook_http::handle_with::<playbook_http::LocalExecutor>(&request,&Identity("viewer"),services(),now,|_|panic!("unauthorized factory")).status,403);
    request.method="GET".into();assert_eq!(playbook_http::handle_with::<playbook_http::LocalExecutor>(&request,&Identity("admin"),services(),now,|_|panic!("invalid method factory")).status,405);request.method="POST".into();
    assert_eq!(playbook_http::handle_with::<playbook_http::LocalExecutor>(&request,&Identity("admin"),services(),now,|_|Err(Error::Unavailable)).status,503);
    let client=http::client::LocalClient::new(address,Duration::from_secs(3)).unwrap().with_bearer("gateway-token").unwrap();
    let mut ids=vec![];
    for n in 0..4 {
        let response=playbook_http::handle_with(&request,&Identity("admin"),services(),now,|id|playbook_http::LocalExecutor::new(runtime.database.clone(),client.clone(),"service-key".into(),50,id.into()));
        assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
        let Value::Object(body)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
        assert_eq!(body["success"],Value::Bool(n<3));
        if n<3 {assert_eq!(body["steps_completed"],Value::from(3_u64));let Value::String(id)=&body["id"]else{panic!()};ids.push(id.clone());}
    }
    assert_eq!(calls.load(Ordering::SeqCst),9);
    let status=read_status();assert_eq!(status["total_executions"],Value::from(3_u64));assert_eq!(status["unfinished_runs"],Value::from(0_u64));
    let Value::Object(today)=&status["executions_today"]else{panic!()};assert_eq!(today["conversion_spike"],Value::from(3_u64));
    let Value::Object(last)=&status["last_execution"]else{panic!()};assert_eq!(last["status"],Value::String("completed".into()));assert_eq!(last["success"],Value::Bool(true));
    conn.query("UPDATE marketing_playbook_runs SET status='running',result=NULL,started_at=NOW()+interval '1 day' WHERE id=$1",&[Some(&ids[0])]).unwrap();
    let status=read_status();assert_eq!(status["unfinished_runs"],Value::from(1_u64));let Value::Object(last)=&status["last_execution"]else{panic!()};assert_eq!(last["id"],Value::String(ids[0].clone()));
    conn.query("UPDATE marketing_playbook_runs SET status='completed',result=jsonb_build_object('large',repeat('x',1000000)) WHERE id=$1",&[Some(&ids[0])]).unwrap();
    assert_eq!(runtime.handle(&status_request,now).unwrap().status,413);
    conn.query("UPDATE marketing_playbook_runs SET result=NULL WHERE id=$1",&[Some(&ids[0])]).unwrap();

    assert_eq!(conn.query("SELECT count(*)::text FROM marketing_playbook_runs WHERE playbook='conversion_spike' AND status='completed'",&[]).unwrap().rows[0][0].as_deref(),Some("3"));
    for id in ids{
        let snapshot=format!("playbook:{id}:snapshot_funnel");
        assert_eq!(conn.query("SELECT id FROM funnel_state_snapshots WHERE id=$1",&[Some(&snapshot)]).unwrap().rows.len(),1);
        conn.query("DELETE FROM funnel_state_snapshots WHERE id=$1",&[Some(&snapshot)]).unwrap();
        conn.query("DELETE FROM autonomous_decisions WHERE id=$1 OR id=$2",&[Some(&format!("playbook-start:{id}")),Some(&format!("playbook-finish:{id}"))]).unwrap();
        conn.query("DELETE FROM marketing_playbook_runs WHERE id=$1",&[Some(&id)]).unwrap();
    }
    conn.batch("DELETE FROM marketing_playbook_daily_runs").unwrap();
    stop.store(true,Ordering::SeqCst);gateway.join().unwrap();
    use codetether_api::postgres::playbook_events::{self,Event,Outcome};
    struct EventExec(Arc<AtomicUsize>);
    impl Executor for EventExec{fn execute(&mut self,_:&Step)->Result<Value,Failure>{self.0.fetch_add(1,Ordering::SeqCst);Ok(Value::Null)}}
    let event_calls=Arc::new(AtomicUsize::new(0));
    let data=Object::from([("__event".into(),Value::String("forged".into()))]);
    let event=|source,id|Event{source,id,kind:"marketing.roas_low",data:&data};
    assert!(matches!(playbook_events::dispatch::<EventExec>(services(),&Identity("admin"),event("test","1"),now,false,|_|panic!("disabled")),Ok(Outcome::Disabled)));
    assert!(matches!(playbook_events::dispatch::<EventExec>(services(),&Identity("admin"),Event{source:"test",id:"1",kind:"unknown",data:&data},now,true,|_|panic!("ignored")),Ok(Outcome::Ignored)));
    assert_eq!(playbook_events::dispatch::<EventExec>(services(),&Identity("viewer"),event("test","1"),now,true,|_|panic!("unauthorized")).unwrap_err().cause,Error::Forbidden);
    let dispatch=|source,id|playbook_events::dispatch(services(),&Identity("admin"),event(source,id),now,true,|_|Ok(EventExec(event_calls.clone()))).unwrap();
    let mut event_ids=vec![];
    let Outcome::Completed{run_id,result}=dispatch("test","1")else{panic!()};assert_eq!(event_calls.load(Ordering::SeqCst),4);
    let Value::Object(result)=result else{panic!()};assert_eq!(result["success"],Value::Bool(true));
    let row=conn.query("SELECT trigger_data->'__event'->>'source' FROM marketing_playbook_runs WHERE id=$1",&[Some(&run_id)]).unwrap();assert_eq!(row.rows[0][0].as_deref(),Some("test"));
    event_ids.push(run_id.clone());
    assert!(matches!(dispatch("test","1"),Outcome::Duplicate{run_id:id} if id==run_id));assert_eq!(event_calls.load(Ordering::SeqCst),4);
    for (source,id) in [("other-source","1"),("test","2")] {let Outcome::Completed{run_id,..}=dispatch(source,id)else{panic!()};event_ids.push(run_id);}
    assert_eq!(event_calls.load(Ordering::SeqCst),12);
    assert!(matches!(dispatch("test","3"),Outcome::DailyCap{..}));assert_eq!(event_calls.load(Ordering::SeqCst),12);
    for id in event_ids{
        conn.query("DELETE FROM autonomous_decisions WHERE id=$1 OR id=$2",&[Some(&format!("playbook-start:{id}")),Some(&format!("playbook-finish:{id}"))]).unwrap();
        conn.query("DELETE FROM marketing_playbook_runs WHERE id=$1",&[Some(&id)]).unwrap();
    }
    conn.batch("DELETE FROM marketing_playbook_daily_runs").unwrap();


}


fn exercise_user_subscription(db:&Database,config:&codetether_api::postgres::usage::Config,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Value},postgres::{user_subscription::{self,Event,Applied},execution_claim::Error}};
    let event=|id:&str,kind:&str,customer:&str,start:u64|{
        let Value::Object(body)=json::parse(&format!(r#"{{"id":"sub_native","customer":"{customer}","status":"active","items":{{"data":[{{"price":{{"id":"price_pro_monthly"}},"current_period_start":{start},"current_period_end":{}}}]}}}}"#,start+100)).unwrap()else{panic!()};Event::parse(id,kind,&body).unwrap()
    };
    let mut conn=db.connect();
    conn.batch("INSERT INTO users(id,email,password_hash,tenant_id,status,stripe_customer_id,tasks_used_this_month) VALUES ('billing-native','billing-native@example.invalid','unused','t1','active','cus_native',7)").unwrap();
    let first=event("evt_native_first","customer.subscription.created","cus_native",100);
    assert!(matches!(user_subscription::apply_verified(config,&first,now),Ok(Applied::Updated{conversion_id:Some(_),..})));
    let state=conn.query("SELECT tier_id,tasks_used_this_month::text FROM users WHERE id='billing-native'",&[]).unwrap();assert_eq!(state.rows[0],vec![Some("pro".into()),Some("0".into())]);
    conn.batch("UPDATE users SET tasks_used_this_month=5 WHERE id='billing-native'").unwrap();
    assert_eq!(user_subscription::apply_verified(config,&first,now),Ok(Applied::Duplicate));
    let same=event("evt_native_same","customer.subscription.updated","cus_native",100);
    assert!(matches!(user_subscription::apply_verified(config,&same,now),Ok(Applied::Updated{..})));
    assert_eq!(conn.query("SELECT tasks_used_this_month::text FROM users WHERE id='billing-native'",&[]).unwrap().rows[0][0].as_deref(),Some("5"));
    let missing=event("evt_native_missing","customer.subscription.created","cus_missing",100);
    assert_eq!(user_subscription::apply_verified(config,&missing,now),Ok(Applied::UnknownCustomer));
    assert!(conn.query("SELECT event_id FROM stripe_events WHERE event_id='evt_native_missing'",&[]).unwrap().rows.is_empty());
    conn.batch("CREATE FUNCTION reject_subscription_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test billing commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_subscription_commit AFTER INSERT ON stripe_events DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_subscription_commit();").unwrap();
    let next=event("evt_native_next","customer.subscription.updated","cus_native",300);
    assert_eq!(user_subscription::apply_verified(config,&next,now),Err(Error::OutcomeUnknown));
    assert!(conn.query("SELECT event_id FROM stripe_events WHERE event_id='evt_native_next'",&[]).unwrap().rows.is_empty());
    assert_eq!(conn.query("SELECT tasks_used_this_month::text FROM users WHERE id='billing-native'",&[]).unwrap().rows[0][0].as_deref(),Some("5"));
    assert_eq!(conn.query("SELECT count(*)::text FROM conversion_events WHERE user_id='billing-native'",&[]).unwrap().rows[0][0].as_deref(),Some("2"));
    conn.batch("DROP TRIGGER reject_subscription_commit ON stripe_events; DROP FUNCTION reject_subscription_commit();").unwrap();
    assert!(matches!(user_subscription::apply_verified(config,&next,now),Ok(Applied::Updated{..})));
    assert_eq!(conn.query("SELECT tasks_used_this_month::text FROM users WHERE id='billing-native'",&[]).unwrap().rows[0][0].as_deref(),Some("0"));
    let Value::Object(deleted)=json::parse(r#"{"id":"sub_native","customer":"cus_native"}"#).unwrap()else{panic!()};
    let deleted=Event::parse("evt_native_deleted","customer.subscription.deleted",&deleted).unwrap();
    assert!(matches!(user_subscription::apply_verified(config,&deleted,now),Ok(Applied::Updated{conversion_id:None,..})));
    let state=conn.query("SELECT tier_id,stripe_subscription_status,stripe_subscription_id FROM users WHERE id='billing-native'",&[]).unwrap();assert_eq!(state.rows[0],vec![Some("free".into()),Some("canceled".into()),None]);
    assert_eq!(conn.query("SELECT count(*)::text FROM conversion_events WHERE user_id='billing-native' AND NOT google_forwarded AND NOT funnel_forwarded",&[]).unwrap().rows[0][0].as_deref(),Some("3"));
    conn.batch("DELETE FROM stripe_events WHERE user_id='billing-native'; DELETE FROM conversion_events WHERE user_id='billing-native'; DELETE FROM users WHERE id='billing-native'").unwrap();
}

fn exercise_stripe_inbox(db:&Database,config:&codetether_api::postgres::usage::Config){
    use codetether_api::{http::{Request,Header},identity::stripe::Verifier,postgres::stripe_webhook,timestamp::Timestamp};
    let now=Timestamp::from_epoch_seconds(1700000000.0).unwrap();
    let verifier=Verifier::new(vec!["whsec_native_test_secret".into()]).unwrap();
    let request=|body:&str,signature:&str|Request{method:"POST".into(),target:stripe_webhook::PATH.into(),body:body.as_bytes().to_vec(),headers:vec![Header{name:"Stripe-Signature".into(),value:format!("t=1700000000,v1={signature}").into_bytes()}],trailers:vec![]};
    let original=request(r#"{"id":"evt_inbox","type":"customer.subscription.updated","object":"event","data":{"object":{"id":"sub_test"}}}"#,"b51bc83386b58003e8f2fbb5f7ee85e20fcfce0404bde87719e9e2e3e9149dd9");
    let changed=request(r#"{"id":"evt_inbox","type":"customer.subscription.updated","object":"event","data":{"object":{"id":"sub_changed"}}}"#,"d1fea29faaf4d57268e6f0e60986b0e5f0b8df4c040ed430919c6dbd0c96a0de");
    let mut conn=db.connect();
    conn.batch("CREATE FUNCTION reject_inbox_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'inbox commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_inbox_commit AFTER INSERT ON stripe_webhook_inbox DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_inbox_commit();").unwrap();
    assert_eq!(stripe_webhook::handle(&original,config,&verifier,&now).status,503);
    assert!(conn.query("SELECT event_id FROM stripe_webhook_inbox",&[]).unwrap().rows.is_empty());
    conn.batch("DROP TRIGGER reject_inbox_commit ON stripe_webhook_inbox; DROP FUNCTION reject_inbox_commit();").unwrap();
    assert_eq!(stripe_webhook::handle(&original,config,&verifier,&now).status,200);
    let retry=stripe_webhook::handle(&original,config,&verifier,&now);
    assert_eq!(retry.status,200);assert!(String::from_utf8(retry.body).unwrap().contains("\"duplicate\":true"));
    assert_eq!(stripe_webhook::handle(&changed,config,&verifier,&now).status,409);
    let row=conn.query("SELECT event_id,status,payload->'data'->'object'->>'id' FROM stripe_webhook_inbox",&[]).unwrap();
    assert_eq!(row.rows,vec![vec![Some("evt_inbox".into()),Some("pending".into()),Some("sub_test".into())]]);
    assert!(conn.query("SELECT event_id FROM stripe_events WHERE event_id='evt_inbox'",&[]).unwrap().rows.is_empty());
    conn.batch("DELETE FROM stripe_webhook_inbox").unwrap();
}

fn exercise_stripe_user_stage(db:&Database,config:&codetether_api::postgres::usage::Config,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::postgres::{stripe_processing::{process_user,UserStage},execution_claim::Error};
    let mut conn=db.connect();
    conn.batch("INSERT INTO users(id,email,password_hash,tenant_id,status,stripe_customer_id,tasks_used_this_month) VALUES ('billing-stage','billing-stage@example.invalid','unused','t1','active','cus_stage',7); INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ('evt_stage','customer.subscription.created','{\"id\":\"evt_stage\",\"type\":\"customer.subscription.created\",\"object\":\"event\",\"data\":{\"object\":{\"id\":\"sub_stage\",\"customer\":\"cus_stage\",\"status\":\"active\",\"items\":{\"data\":[{\"price\":{\"id\":\"price_pro_monthly\"},\"current_period_start\":100,\"current_period_end\":200}]}}}}',now(),1700000000)").unwrap();
    conn.batch("CREATE FUNCTION reject_stage_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'stage commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_stage_commit AFTER UPDATE ON stripe_webhook_inbox DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_stage_commit();").unwrap();
    assert_eq!(process_user(config,"evt_stage",now),Err(Error::OutcomeUnknown));
    assert!(conn.query("SELECT event_id FROM stripe_events WHERE event_id='evt_stage'",&[]).unwrap().rows.is_empty());
    assert!(conn.query("SELECT id FROM conversion_events WHERE user_id='billing-stage'",&[]).unwrap().rows.is_empty());
    assert_eq!(conn.query("SELECT tasks_used_this_month::text FROM users WHERE id='billing-stage'",&[]).unwrap().rows[0][0].as_deref(),Some("7"));
    conn.batch("DROP TRIGGER reject_stage_commit ON stripe_webhook_inbox; DROP FUNCTION reject_stage_commit();").unwrap();
    std::thread::scope(|scope|{
        let a=scope.spawn(||process_user(config,"evt_stage",now));
        let b=scope.spawn(||process_user(config,"evt_stage",now));
        let results=[a.join().unwrap().unwrap(),b.join().unwrap().unwrap()];
        assert_eq!(results.iter().filter(|s|**s==UserStage::Applied).count(),1);
        assert_eq!(results.iter().filter(|s|**s==UserStage::AlreadyApplied).count(),1);
    });
    assert_eq!(conn.query("SELECT status,user_processed_at IS NOT NULL FROM stripe_webhook_inbox WHERE event_id='evt_stage'",&[]).unwrap().rows[0],vec![Some("pending".into()),Some("t".into())]);
    assert_eq!(conn.query("SELECT tier_id,tasks_used_this_month::text FROM users WHERE id='billing-stage'",&[]).unwrap().rows[0],vec![Some("pro".into()),Some("0".into())]);
    assert_eq!(conn.query("SELECT count(*)::text FROM conversion_events WHERE user_id='billing-stage'",&[]).unwrap().rows[0][0].as_deref(),Some("1"));
    assert_eq!(process_user(config,"evt_stage_missing",now),Ok(UserStage::Missing));
    conn.batch("INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) SELECT 'evt_stage_unlinked',event_type,jsonb_set(jsonb_set(payload,'{id}','\"evt_stage_unlinked\"'),'{data,object,customer}','\"cus_unlinked\"'),received_at,signing_timestamp FROM stripe_webhook_inbox WHERE event_id='evt_stage'").unwrap();
    assert_eq!(process_user(config,"evt_stage_unlinked",now),Ok(UserStage::UnknownCustomer));
    assert!(conn.query("SELECT event_id FROM stripe_events WHERE event_id='evt_stage_unlinked'",&[]).unwrap().rows.is_empty());
    assert_eq!(conn.query("SELECT user_processed_at IS NULL FROM stripe_webhook_inbox WHERE event_id='evt_stage_unlinked'",&[]).unwrap().rows[0][0].as_deref(),Some("t"));
    conn.batch("DELETE FROM stripe_webhook_inbox WHERE event_id LIKE 'evt_stage%'; DELETE FROM stripe_events WHERE user_id='billing-stage'; DELETE FROM conversion_events WHERE user_id='billing-stage'; DELETE FROM users WHERE id='billing-stage'").unwrap();
}

fn exercise_stripe_tenant_stage(db:&Database,config:&codetether_api::postgres::usage::Config,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::postgres::{tenant_subscription::{process,Applied},execution_claim::Error};
    let mut conn=db.connect();
    conn.batch("INSERT INTO tenants(id,realm_name,plan,stripe_customer_id,k8s_namespace) VALUES ('tenant-billing','tenant-billing','free','cus_tenant_billing','tenant-billing-ns')").unwrap();
    let seed=|id:&str,kind:&str,status:&str,price:&str|{
        let mut c=db.connect();
        let body=format!(r#"{{"id":"{id}","type":"{kind}","object":"event","data":{{"object":{{"id":"sub_tenant","customer":"cus_tenant_billing","status":"{status}","items":{{"data":[{{"price":{{"id":"{price}"}}}}]}}}}}}}}"#);
        c.query("INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ($1,$2,$3::jsonb,now(),1700000000)",&[Some(id),Some(kind),Some(&body)]).unwrap();
    };
    seed("evt_tenant_created","customer.subscription.created","active","price_1SoawKE8yr4fu4JjkHQA2Y2c");
    assert_eq!(process(config,"evt_tenant_created",now,true),Ok(Applied::Updated));
    assert_eq!(conn.query("SELECT plan,stripe_subscription_id FROM tenants WHERE id='tenant-billing'",&[]).unwrap().rows[0],vec![Some("pro".into()),Some("sub_tenant".into())]);
    assert!(conn.query("SELECT event_id FROM stripe_instance_actions",&[]).unwrap().rows.is_empty());
    seed("evt_tenant_updated","customer.subscription.updated","active","price_1SoawKE8yr4fu4Jj7iDEjsk6");
    conn.batch("CREATE FUNCTION reject_tenant_stage() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'tenant stage commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_tenant_stage AFTER UPDATE ON stripe_webhook_inbox DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_tenant_stage();").unwrap();
    assert_eq!(process(config,"evt_tenant_updated",now,true),Err(Error::OutcomeUnknown));
    assert_eq!(conn.query("SELECT plan FROM tenants WHERE id='tenant-billing'",&[]).unwrap().rows[0][0].as_deref(),Some("pro"));
    assert!(conn.query("SELECT event_id FROM stripe_instance_actions",&[]).unwrap().rows.is_empty());
    conn.batch("DROP TRIGGER reject_tenant_stage ON stripe_webhook_inbox; DROP FUNCTION reject_tenant_stage();").unwrap();
    assert_eq!(process(config,"evt_tenant_updated",now,true),Ok(Applied::Updated));
    assert_eq!(process(config,"evt_tenant_updated",now,true),Ok(Applied::Duplicate));
    assert_eq!(conn.query("SELECT action,plan,namespace,status FROM stripe_instance_actions",&[]).unwrap().rows[0],vec![Some("scale".into()),Some("enterprise".into()),Some("tenant-billing-ns".into()),Some("pending".into())]);
    seed("evt_tenant_empty","customer.subscription.updated","active","price_unused");
    conn.batch("UPDATE stripe_webhook_inbox SET payload=jsonb_set(payload,'{data,object,items,data}','[]') WHERE event_id='evt_tenant_empty'").unwrap();
    assert_eq!(process(config,"evt_tenant_empty",now,false),Ok(Applied::Updated));
    assert_eq!(conn.query("SELECT plan FROM tenants WHERE id='tenant-billing'",&[]).unwrap().rows[0][0].as_deref(),Some("enterprise"));
    seed("evt_tenant_no_price","customer.subscription.updated","active","price_unused");
    conn.batch("UPDATE stripe_webhook_inbox SET payload=payload #- '{data,object,items,data,0,price}' WHERE event_id='evt_tenant_no_price'").unwrap();
    assert_eq!(process(config,"evt_tenant_no_price",now,false),Ok(Applied::Updated));
    assert_eq!(conn.query("SELECT plan FROM tenants WHERE id='tenant-billing'",&[]).unwrap().rows[0][0].as_deref(),Some("free"));
    seed("evt_tenant_unpaid","customer.subscription.updated","unpaid","price_1SoawKE8yr4fu4Jj7iDEjsk6");
    assert_eq!(process(config,"evt_tenant_unpaid",now,true),Ok(Applied::Updated));
    assert_eq!(conn.query("SELECT action,plan FROM stripe_instance_actions WHERE event_id='evt_tenant_unpaid'",&[]).unwrap().rows[0],vec![Some("suspend".into()),Some("free".into())]);
    seed("evt_tenant_deleted","customer.subscription.deleted","canceled","price_1SoawKE8yr4fu4Jj7iDEjsk6");
    assert_eq!(process(config,"evt_tenant_deleted",now,true),Ok(Applied::Updated));
    assert_eq!(conn.query("SELECT plan,stripe_subscription_id FROM tenants WHERE id='tenant-billing'",&[]).unwrap().rows[0],vec![Some("free".into()),Some("".into())]);
    assert_eq!(conn.query("SELECT count(*)::text FROM stripe_instance_actions",&[]).unwrap().rows[0][0].as_deref(),Some("2"));
    assert_eq!(conn.query("SELECT status,user_processed_at IS NULL,tenant_processed_at IS NOT NULL FROM stripe_webhook_inbox WHERE event_id='evt_tenant_updated'",&[]).unwrap().rows[0],vec![Some("pending".into()),Some("t".into()),Some("t".into())]);
    seed("evt_tenant_disabled","customer.subscription.updated","active","price_unknown");
    assert_eq!(process(config,"evt_tenant_disabled",now,false),Ok(Applied::Updated));
    assert_eq!(conn.query("SELECT count(*)::text FROM stripe_instance_actions",&[]).unwrap().rows[0][0].as_deref(),Some("2"));
    seed("evt_tenant_unlinked","customer.subscription.created","active","price_unknown");
    conn.batch("UPDATE tenants SET stripe_customer_id=NULL WHERE id='tenant-billing'").unwrap();
    assert_eq!(process(config,"evt_tenant_unlinked",now,true),Ok(Applied::UnknownCustomer));
    assert_eq!(conn.query("SELECT tenant_processed_at IS NULL FROM stripe_webhook_inbox WHERE event_id='evt_tenant_unlinked'",&[]).unwrap().rows[0][0].as_deref(),Some("t"));
    conn.batch(r#"INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ('evt_tenant_checkout','checkout.session.completed','{"id":"evt_tenant_checkout","type":"checkout.session.completed","data":{"object":{"mode":"subscription","client_reference_id":"tenant-billing","customer":"cus_checkout","subscription":"sub_checkout"}}}',now(),1700000000)"#).unwrap();
    assert_eq!(process(config,"evt_tenant_checkout",now,true),Ok(Applied::Updated));
    assert_eq!(process(config,"evt_tenant_checkout",now,true),Ok(Applied::Duplicate));
    assert_eq!(conn.query("SELECT plan,stripe_customer_id,stripe_subscription_id FROM tenants WHERE id='tenant-billing'",&[]).unwrap().rows[0],vec![Some("free".into()),Some("cus_checkout".into()),Some("sub_checkout".into())]);
    conn.batch(r#"INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ('evt_tenant_fallback','checkout.session.completed','{"id":"evt_tenant_fallback","type":"checkout.session.completed","data":{"object":{"mode":"subscription","client_reference_id":"missing-tenant","customer":"cus_checkout","subscription":"sub_fallback"}}}',now(),1700000000)"#).unwrap();
    assert_eq!(process(config,"evt_tenant_fallback",now,false),Ok(Applied::Updated));
    assert_eq!(conn.query("SELECT stripe_subscription_id FROM tenants WHERE id='tenant-billing'",&[]).unwrap().rows[0][0].as_deref(),Some("sub_fallback"));
    conn.batch("DELETE FROM stripe_instance_actions; DELETE FROM stripe_webhook_inbox WHERE event_id LIKE 'evt_tenant%'; DELETE FROM tenants WHERE id='tenant-billing'").unwrap();
}

fn exercise_stripe_invoice(db:&Database,config:&codetether_api::postgres::usage::Config,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::postgres::{stripe_invoice::{process,Applied},execution_claim::Error};
    let mut conn=db.connect();
    conn.batch(r#"INSERT INTO tenants(id,realm_name,plan,stripe_customer_id) VALUES ('invoice-tenant','invoice-tenant','pro','cus_invoice');
    INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES
    ('evt_invoice_paid','invoice.paid','{"id":"evt_invoice_paid","type":"invoice.paid","data":{"object":{"id":"in_paid","customer":"cus_invoice","currency":"usd","amount_paid":4900,"attempt_count":1}}}',now(),1700000000),
    ('evt_invoice_failed','invoice.payment_failed','{"id":"evt_invoice_failed","type":"invoice.payment_failed","data":{"object":{"id":"in_failed","customer":"cus_missing","currency":"eur","amount_due":1234,"attempt_count":3}}}',now(),1700000000)"#).unwrap();
    conn.batch("CREATE FUNCTION reject_invoice_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'invoice commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_invoice_commit AFTER UPDATE ON stripe_webhook_inbox DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_invoice_commit();").unwrap();
    assert_eq!(process(config,"evt_invoice_paid",now),Err(Error::OutcomeUnknown));
    assert!(conn.query("SELECT event_id FROM stripe_invoice_receipts",&[]).unwrap().rows.is_empty());
    assert_eq!(conn.query("SELECT status FROM stripe_webhook_inbox WHERE event_id='evt_invoice_paid'",&[]).unwrap().rows[0][0].as_deref(),Some("pending"));
    conn.batch("DROP TRIGGER reject_invoice_commit ON stripe_webhook_inbox; DROP FUNCTION reject_invoice_commit();").unwrap();
    assert_eq!(process(config,"evt_invoice_paid",now),Ok(Applied::Recorded));
    assert_eq!(process(config,"evt_invoice_paid",now),Ok(Applied::Duplicate));
    assert_eq!(process(config,"evt_invoice_failed",now),Ok(Applied::Recorded));
    let rows=conn.query("SELECT invoice_id,tenant_id,amount_cents::text,currency,attempt_count::text FROM stripe_invoice_receipts ORDER BY event_id",&[]).unwrap().rows;
    assert_eq!(rows,vec![vec![Some("in_failed".into()),None,Some("1234".into()),Some("eur".into()),Some("3".into())],vec![Some("in_paid".into()),Some("invoice-tenant".into()),Some("4900".into()),Some("usd".into()),Some("1".into())]]);
    assert_eq!(conn.query("SELECT count(*)::text FROM stripe_webhook_inbox WHERE event_id LIKE 'evt_invoice%' AND status='completed' AND completed_at IS NOT NULL",&[]).unwrap().rows[0][0].as_deref(),Some("2"));
    assert_eq!(conn.query("SELECT plan FROM tenants WHERE id='invoice-tenant'",&[]).unwrap().rows[0][0].as_deref(),Some("pro"));
    conn.batch("DELETE FROM stripe_invoice_receipts; DELETE FROM stripe_webhook_inbox WHERE event_id LIKE 'evt_invoice%'; DELETE FROM tenants WHERE id='invoice-tenant'").unwrap();
}

fn exercise_user_checkout(db:&Database,config:&codetether_api::postgres::usage::Config,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Value},postgres::{user_checkout::{process,Outcome},execution_claim::Error}};
    let mut conn=db.connect();
    conn.batch(r#"INSERT INTO users(id,email,password_hash,tenant_id,status,tasks_used_this_month) VALUES ('checkout-user','checkout@example.invalid','unused','t1','active',9);
    INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ('evt_checkout_user','checkout.session.completed','{"id":"evt_checkout_user","type":"checkout.session.completed","data":{"object":{"mode":"subscription","client_reference_id":"checkout-user","customer":"cus_checkout_user","subscription":"sub_checkout_user"}}}',now(),1700000000)"#).unwrap();
    let lookup=|id:&str|{
        assert_eq!(id,"sub_checkout_user");
        let mut probe=db.connect();probe.batch("BEGIN; SELECT event_id FROM stripe_webhook_inbox WHERE event_id='evt_checkout_user' FOR UPDATE NOWAIT; ROLLBACK").unwrap();
        let Value::Object(body)=json::parse(r#"{"id":"sub_checkout_user","object":"subscription","customer":"cus_checkout_user","status":"active","items":{"data":[{"price":{"id":"price_pro_monthly"},"current_period_start":100,"current_period_end":200}]}}"#).unwrap()else{panic!()};Ok(body)
    };
    assert_eq!(process(config,"evt_checkout_user",now,|_|Err(Error::Unavailable)),Err(Error::Unavailable));
    assert_eq!(process(config,"evt_checkout_user",now,|id|{let mut body=lookup(id)?;body.insert("customer".into(),Value::String("cus_other".into()));Ok(body)}),Err(Error::Conflict));
    conn.batch("CREATE FUNCTION reject_user_checkout() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'checkout commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_user_checkout AFTER UPDATE ON stripe_webhook_inbox DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_user_checkout();").unwrap();
    assert_eq!(process(config,"evt_checkout_user",now,lookup),Err(Error::OutcomeUnknown));
    assert_eq!(conn.query("SELECT stripe_customer_id,tasks_used_this_month::text FROM users WHERE id='checkout-user'",&[]).unwrap().rows[0],vec![None,Some("9".into())]);
    assert!(conn.query("SELECT event_id FROM stripe_events WHERE event_id='evt_checkout_user'",&[]).unwrap().rows.is_empty());
    assert!(conn.query("SELECT id FROM conversion_events WHERE user_id='checkout-user'",&[]).unwrap().rows.is_empty());
    conn.batch("DROP TRIGGER reject_user_checkout ON stripe_webhook_inbox; DROP FUNCTION reject_user_checkout();").unwrap();
    assert_eq!(process(config,"evt_checkout_user",now,lookup),Ok(Outcome::Updated));
    assert_eq!(process(config,"evt_checkout_user",now,|_|panic!("duplicate must not fetch")),Ok(Outcome::Duplicate));
    assert_eq!(conn.query("SELECT stripe_customer_id,tier_id,tasks_used_this_month::text FROM users WHERE id='checkout-user'",&[]).unwrap().rows[0],vec![Some("cus_checkout_user".into()),Some("pro".into()),Some("0".into())]);
    assert_eq!(conn.query("SELECT event_type,user_id FROM stripe_events WHERE event_id='evt_checkout_user'",&[]).unwrap().rows[0],vec![Some("checkout.session.completed".into()),Some("checkout-user".into())]);
    assert_eq!(conn.query("SELECT count(*)::text FROM conversion_events WHERE user_id='checkout-user'",&[]).unwrap().rows[0][0].as_deref(),Some("1"));
    conn.batch(r#"UPDATE users SET stripe_customer_id=NULL WHERE id='checkout-user'; INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ('evt_checkout_email','checkout.session.completed','{"id":"evt_checkout_email","type":"checkout.session.completed","data":{"object":{"mode":"subscription","client_reference_id":"missing-user","customer_email":"CHECKOUT@EXAMPLE.INVALID","customer":"cus_checkout_user","subscription":"sub_checkout_user"}}}',now(),1700000000)"#).unwrap();
    assert_eq!(process(config,"evt_checkout_email",now,lookup),Ok(Outcome::Updated));
    assert_eq!(conn.query("SELECT stripe_customer_id FROM users WHERE id='checkout-user'",&[]).unwrap().rows[0][0].as_deref(),Some("cus_checkout_user"));
    conn.batch("DELETE FROM stripe_webhook_inbox WHERE event_id IN ('evt_checkout_user','evt_checkout_email'); DELETE FROM stripe_events WHERE user_id='checkout-user'; DELETE FROM conversion_events WHERE user_id='checkout-user'; DELETE FROM users WHERE id='checkout-user'").unwrap();
}

fn exercise_stripe_dispatch(db:&Database,config:&codetether_api::postgres::usage::Config,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::postgres::{stripe_dispatch::{process,Outcome},execution_claim::Error};
    let mut conn=db.connect();
    conn.batch("INSERT INTO tenants(id,realm_name,stripe_customer_id,k8s_namespace) VALUES ('dispatch-dual','dispatch-dual','cus_dual','dispatch-dual'),('dispatch-tenant','dispatch-tenant','cus_only_tenant','dispatch-tenant'); INSERT INTO users(id,email,password_hash,tenant_id,status,stripe_customer_id) VALUES ('dispatch-dual-user','dual@example.invalid','unused','t1','active','cus_dual'),('dispatch-only-user','only@example.invalid','unused','t1','active','cus_only_user')").unwrap();
    for (id,customer) in [("evt_dispatch_dual","cus_dual"),("evt_dispatch_user","cus_only_user"),("evt_dispatch_tenant","cus_only_tenant"),("evt_dispatch_unknown","cus_nobody")] {
        let body=format!(r#"{{"id":"{id}","type":"customer.subscription.updated","data":{{"object":{{"id":"sub_dispatch","customer":"{customer}","status":"active","items":{{"data":[{{"price":{{"id":"price_pro_monthly"}}}}]}}}}}}}}"#);
        conn.query("INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ($1,'customer.subscription.updated',$2::jsonb,now(),1700000000)",&[Some(id),Some(&body)]).unwrap();
    }
    let no_lookup=|_:&str|panic!("non-checkout event must not fetch");
    conn.batch("CREATE FUNCTION reject_dispatch_complete() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'dispatch completion failure'; END $$; CREATE CONSTRAINT TRIGGER reject_dispatch_complete AFTER UPDATE ON stripe_webhook_inbox DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.event_id='evt_dispatch_dual' AND NEW.status='completed') EXECUTE FUNCTION reject_dispatch_complete();").unwrap();
    assert_eq!(process(config,"evt_dispatch_dual",now,false,no_lookup),Err(Error::OutcomeUnknown));
    assert_eq!(conn.query("SELECT status,user_processed_at IS NOT NULL,tenant_processed_at IS NOT NULL FROM stripe_webhook_inbox WHERE event_id='evt_dispatch_dual'",&[]).unwrap().rows[0],vec![Some("pending".into()),Some("t".into()),Some("t".into())]);
    conn.batch("DROP TRIGGER reject_dispatch_complete ON stripe_webhook_inbox; DROP FUNCTION reject_dispatch_complete(); UPDATE users SET tasks_used_this_month=7 WHERE id='dispatch-dual-user'").unwrap();
    assert_eq!(process(config,"evt_dispatch_dual",now,false,no_lookup),Ok(Outcome::Completed));
    assert_eq!(process(config,"evt_dispatch_dual",now,false,no_lookup),Ok(Outcome::Duplicate));
    assert_eq!(conn.query("SELECT tasks_used_this_month::text FROM users WHERE id='dispatch-dual-user'",&[]).unwrap().rows[0][0].as_deref(),Some("7"));
    assert_eq!(process(config,"evt_dispatch_user",now,false,no_lookup),Ok(Outcome::Completed));
    assert_eq!(process(config,"evt_dispatch_tenant",now,true,no_lookup),Ok(Outcome::PendingActions));
    conn.batch("UPDATE stripe_instance_actions SET status='completed',completed_at=now() WHERE event_id='evt_dispatch_tenant'").unwrap();
    assert_eq!(process(config,"evt_dispatch_tenant",now,true,no_lookup),Ok(Outcome::Completed));
    assert_eq!(process(config,"evt_dispatch_unknown",now,false,no_lookup),Ok(Outcome::PendingOwnership));
    conn.batch(r#"INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ('evt_dispatch_ignored','test.unhandled','{"id":"evt_dispatch_ignored","type":"test.unhandled","data":{"object":{}}}',now(),1700000000)"#).unwrap();
    assert_eq!(process(config,"evt_dispatch_ignored",now,false,no_lookup),Ok(Outcome::Ignored));
    assert_eq!(conn.query("SELECT processing_result->>'outcome' FROM stripe_webhook_inbox WHERE event_id='evt_dispatch_ignored'",&[]).unwrap().rows[0][0].as_deref(),Some("ignored"));
    assert_eq!(conn.query("SELECT processing_result->>'user_applied',processing_result->>'tenant_applied' FROM stripe_webhook_inbox WHERE event_id='evt_dispatch_user'",&[]).unwrap().rows[0],vec![Some("true".into()),Some("false".into())]);
    conn.batch("DELETE FROM stripe_instance_actions WHERE event_id LIKE 'evt_dispatch%'; DELETE FROM stripe_webhook_inbox WHERE event_id LIKE 'evt_dispatch%'; DELETE FROM stripe_events WHERE event_id LIKE 'evt_dispatch%'; DELETE FROM conversion_events WHERE user_id IN ('dispatch-dual-user','dispatch-only-user'); DELETE FROM users WHERE id IN ('dispatch-dual-user','dispatch-only-user'); DELETE FROM tenants WHERE id IN ('dispatch-dual','dispatch-tenant')").unwrap();
}

fn exercise_stripe_instance<A:codetether_api::postgres::conversation_runtime::Authenticate>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{stripe_instance::{run_with,Outcome},execution_claim::Error,loop_http::Services}};
    struct Identity(&'static str);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(v)=json::parse(&format!(r#"{{"user_id":"instance-admin","roles":["{}"],"tenant_id":"t1","auth_source":"keycloak","scopes":[]}}"#,self.0)).unwrap()else{panic!()};Ok(v)}}
    let services=Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
    let mut conn=db.connect();conn.batch("INSERT INTO tenants(id,realm_name,plan,k8s_namespace) VALUES ('instance-actions','instance-actions','pro','instance-actions')").unwrap();
    let seed=|id:&str|{let mut c=db.connect();c.query("INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ($1,'customer.subscription.updated','{}',now(),1700000000)",&[Some(id)]).unwrap();c.query("INSERT INTO stripe_instance_actions(event_id,tenant_id,namespace,action,plan,created_at) VALUES ($1,'instance-actions','instance-actions','scale','pro',now())",&[Some(id)]).unwrap();};
    seed("evt_instance_a");
    assert_eq!(run_with(&services,&Identity("viewer"),"evt_instance_a",now,|_,_,_|panic!("denied")),Err(Error::Forbidden));
    assert_eq!(run_with(&services,&Identity("admin"),"evt_instance_a",now,|namespace,_,guard|{
        assert_eq!(namespace,"instance-actions");guard()?;
        let mut c=db.connect();assert_eq!(c.query("SELECT status FROM stripe_instance_actions WHERE event_id='evt_instance_a'",&[]).unwrap().rows[0][0].as_deref(),Some("running"));
        Ok(1)
    }),Ok(Outcome::Completed));
    assert_eq!(run_with(&services,&Identity("admin"),"evt_instance_a",now,|_,_,_|panic!("duplicate")),Ok(Outcome::Duplicate));
    seed("evt_instance_b");seed("evt_instance_c");
    assert_eq!(run_with(&services,&Identity("admin"),"evt_instance_c",now,|_,_,_|panic!("out of order")),Ok(Outcome::Busy));
    assert_eq!(run_with(&services,&Identity("admin"),"evt_instance_b",now,|_,_,_|Err(Error::Unavailable)),Err(Error::OutcomeUnknown));
    assert_eq!(conn.query("SELECT status FROM stripe_instance_actions WHERE event_id='evt_instance_b'",&[]).unwrap().rows[0][0].as_deref(),Some("unknown"));
    assert_eq!(run_with(&services,&Identity("admin"),"evt_instance_b",now,|_,_,_|panic!("uncertain replay")),Ok(Outcome::Busy));
    assert_eq!(run_with(&services,&Identity("admin"),"evt_instance_c",now,|_,_,_|panic!("uncertain predecessor")),Ok(Outcome::Busy));
    conn.batch("UPDATE stripe_instance_actions SET status='completed' WHERE event_id='evt_instance_b'; UPDATE tenants SET k8s_namespace='replacement' WHERE id='instance-actions'").unwrap();
    assert_eq!(run_with(&services,&Identity("admin"),"evt_instance_c",now,|_,_,_|panic!("stale namespace")),Ok(Outcome::Superseded));
    conn.batch("UPDATE tenants SET k8s_namespace='instance-actions' WHERE id='instance-actions'").unwrap();seed("evt_instance_d");
    conn.batch("CREATE FUNCTION reject_instance_finish() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'instance finish failure'; END $$; CREATE CONSTRAINT TRIGGER reject_instance_finish AFTER UPDATE ON stripe_instance_actions DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.status='completed') EXECUTE FUNCTION reject_instance_finish();").unwrap();
    assert_eq!(run_with(&services,&Identity("admin"),"evt_instance_d",now,|_,_,guard|{guard()?;Ok(1)}),Err(Error::OutcomeUnknown));
    assert_eq!(conn.query("SELECT status FROM stripe_instance_actions WHERE event_id='evt_instance_d'",&[]).unwrap().rows[0][0].as_deref(),Some("running"));
    assert_eq!(run_with(&services,&Identity("admin"),"evt_instance_d",now,|_,_,_|panic!("unknown commit replay")),Ok(Outcome::Busy));
    conn.batch("DROP TRIGGER reject_instance_finish ON stripe_instance_actions; DROP FUNCTION reject_instance_finish(); UPDATE stripe_instance_actions SET status='completed' WHERE event_id='evt_instance_d'").unwrap();
    seed("evt_instance_e");
    assert_eq!(run_with(&services,&Identity("admin"),"evt_instance_e",now,|_,_,guard|{let mut c=db.connect();c.batch("UPDATE tenants SET plan='free' WHERE id='instance-actions'").unwrap();assert_eq!(guard(),Err(Error::Conflict));Err(Error::Conflict)}),Err(Error::OutcomeUnknown));
    conn.batch("DELETE FROM stripe_instance_actions WHERE tenant_id='instance-actions'; DELETE FROM stripe_webhook_inbox WHERE event_id LIKE 'evt_instance%'; DELETE FROM tenants WHERE id='instance-actions'").unwrap();
}

fn exercise_billing_worker<A:codetether_api::postgres::conversation_runtime::Authenticate>(db:&Database,runtime:&mut codetether_api::postgres::conversation_runtime::Runtime<A>){
    use codetether_api::{json::{self,Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,http::client::LocalClient,postgres::{billing_worker::Options,execution_claim::Error}};
    use std::{sync::{Arc,atomic::{AtomicBool,Ordering}},time::{Duration,Instant}};
    struct Identity(AtomicBool);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{if !self.0.load(Ordering::SeqCst){return Err(AccessError::Unauthenticated);}let Value::Object(o)=json::parse(r#"{"user_id":"billing-worker","roles":["admin"],"tenant_id":"t1","auth_source":"keycloak","scopes":[]}"#).unwrap()else{panic!()};Ok(o)}}
    let mut conn=db.connect();
    conn.batch(r#"INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ('evt_worker_pending','customer.subscription.updated','{"id":"evt_worker_pending","type":"customer.subscription.updated","data":{"object":{"id":"sub_worker","customer":"cus_nobody","status":"active","items":{"data":[]}}}}','2000-01-01',1700000000)"#).unwrap();
    for n in 0..3 {let id=format!("evt_worker_ignored_{n}");conn.query("INSERT INTO stripe_webhook_inbox(event_id,event_type,payload,received_at,signing_timestamp) VALUES ($1,'unhandled.event',jsonb_build_object('id',$1::text,'type','unhandled.event','data',jsonb_build_object('object','{}'::jsonb)),'2001-01-01',1700000000)",&[Some(&id)]).unwrap();}
    let options=|interval|Options{interval,initial_delay:Duration::ZERO,batch_size:1,scaling_enabled:false};
    let client=||LocalClient::new("127.0.0.1:9".parse().unwrap(),Duration::from_secs(1)).unwrap();
    let identity=Arc::new(Identity(AtomicBool::new(true)));
    runtime.start_billing_worker(identity.clone(),options(Duration::from_millis(10)),client(),None,None).unwrap();
    assert_eq!(runtime.start_billing_worker(identity.clone(),options(Duration::from_millis(10)),client(),None,None),Err(Error::Conflict));
    let deadline=Instant::now()+Duration::from_secs(15);
    loop {let status=runtime.loops.billing_status().unwrap().unwrap();assert!(status.halted.is_none(),"{status:?}");if status.completed>=3 {break;}assert!(Instant::now()<deadline,"{status:?}");std::thread::sleep(Duration::from_millis(10));}
    assert_eq!(conn.query("SELECT status FROM stripe_webhook_inbox WHERE event_id='evt_worker_pending'",&[]).unwrap().rows[0][0].as_deref(),Some("pending"));
    identity.0.store(false,Ordering::SeqCst);
    loop {let status=runtime.loops.billing_status().unwrap().unwrap();if let Some(error)=status.halted{assert_eq!(error,Error::Forbidden);break;}assert!(Instant::now()<deadline,"{status:?}");std::thread::sleep(Duration::from_millis(10));}
    runtime.loops.stop_billing().unwrap();
    assert_eq!(runtime.start_billing_worker(identity.clone(),options(Duration::from_millis(10)),client(),None,None),Err(Error::Forbidden));
    identity.0.store(true,Ordering::SeqCst);
    runtime.start_billing_worker(identity,options(Duration::from_secs(3600)),client(),None,None).unwrap();
    let deadline=Instant::now()+Duration::from_secs(10);
    while runtime.loops.billing_status().unwrap().unwrap().ticks==0 {assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(10));}
    let started=Instant::now();runtime.loops.stop_billing().unwrap();assert!(started.elapsed()<Duration::from_secs(2));
    conn.batch("DELETE FROM stripe_webhook_inbox WHERE event_id LIKE 'evt_worker%'").unwrap();
}

fn exercise_conversion_forward(db:&Database,config:&codetether_api::postgres::usage::Config,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::Value,postgres::{conversion_forward::batch,conversion_delivery::{Sender,Target,Outcome},execution_claim::Error}};
    struct Fake(usize,Outcome);
    impl Sender for Fake{fn send(&mut self,target:Target,_:&Value)->Outcome{assert_eq!(target,Target::Google);self.0+=1;self.1}}
    let mut conn=db.connect();
    conn.query("INSERT INTO conversion_events(id,event_type,email,value_dollars,created_at) VALUES ('automatic-one','subscription','one@example.invalid',29.00,$1::timestamptz)",&[Some(&now.isoformat())]).unwrap();
    let mut sender=Fake(0,Outcome::Delivered);
    assert!(matches!(batch(config,now,&mut sender,||Err(Error::Forbidden)),Err(Error::Forbidden)));assert_eq!(sender.0,0);
    assert_eq!(batch(config,now,&mut sender,||Ok(())).unwrap().delivered,1);assert_eq!(sender.0,1);
    assert_eq!(batch(config,now,&mut sender,||Ok(())).unwrap().delivered,0);assert_eq!(sender.0,1);
    conn.query("INSERT INTO conversion_events(id,event_type,email,value_dollars,created_at) VALUES ('automatic-two','subscription','two@example.invalid',29.00,$1::timestamptz)",&[Some(&now.isoformat())]).unwrap();
    let mut checks=0;
    assert!(matches!(batch(config,now,&mut sender,||{checks+=1;if checks==3{Err(Error::Forbidden)}else{Ok(())}}),Err(Error::Forbidden)));assert_eq!(sender.0,1);
    assert_eq!(conn.query("SELECT state FROM conversion_deliveries WHERE conversion_id='automatic-two'",&[]).unwrap().rows[0][0].as_deref(),Some("unknown"));
    assert_eq!(batch(config,now,&mut sender,||Ok(())).unwrap().delivered,0);assert_eq!(sender.0,1);
    conn.batch("DELETE FROM conversion_deliveries WHERE conversion_id IN ('automatic-one','automatic-two'); DELETE FROM conversion_events WHERE id IN ('automatic-one','automatic-two')").unwrap();
}

fn exercise_rule_event_receipts(db:&Database,workspace:&codetether_api::conversations::access::WorkspaceBinding,read_only:&codetether_api::conversations::access::WorkspaceBinding,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{execution::AgentTask,json::{self,Value},postgres::{usage::Config,rule_dispatch::{dispatch_event_once,Request,Trigger},execution_claim::Error},routing};
    let config=Config{password:db.password(),endpoint:db.endpoint(),user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    let mut conn=db.connect();
    conn.batch(r#"INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action,cooldown_seconds) VALUES ('receipt-rule','t1','Conversion receipt','event','{"event_type":"conversion.subscription","filter":{"value_dollars":29}}','{"codebase_id":"create-workspace","prompt":"Inspect conversion"}',0)"#).unwrap();
    let data=json::parse(r#"{"value_dollars":29,"user_id":"test"}"#).unwrap();
    let publisher=|_:&AgentTask|Ok::<(),()>(());
    let run=|source:&str,event:&str,task:&str,data:&Value|dispatch_event_once(&config,&routing::Config::default(),Request{workspace,rule_id:"receipt-rule",run_id:&format!("{task}-run"),task_id:task,now,trigger:Trigger::Event{tenant:"t1",kind:"conversion.subscription",data}},&publisher,source,event);
    conn.batch("CREATE FUNCTION reject_event_receipt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'receipt commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_event_receipt AFTER INSERT ON rule_event_receipts DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_event_receipt();").unwrap();
    assert!(matches!(run("conversion","rollback","receipt-rollback",&data),Err(Error::OutcomeUnknown)));
    assert!(conn.query("SELECT id FROM tasks WHERE id='receipt-rollback'",&[]).unwrap().rows.is_empty());
    assert!(conn.query("SELECT event_id FROM rule_event_receipts WHERE rule_id='receipt-rule'",&[]).unwrap().rows.is_empty());
    conn.batch("DROP TRIGGER reject_event_receipt ON rule_event_receipts; DROP FUNCTION reject_event_receipt();").unwrap();
    let count=std::thread::scope(|scope|{
        let a=scope.spawn(||run("conversion","one","receipt-a",&data).unwrap().is_some());
        let b=scope.spawn(||run("conversion","one","receipt-b",&data).unwrap().is_some());
        usize::from(a.join().unwrap())+usize::from(b.join().unwrap())
    });assert_eq!(count,1);
    assert!(run("conversion","one","receipt-duplicate",&data).unwrap().is_none());
    assert!(run("another-source","one","receipt-other-source",&data).unwrap().is_some());
    assert!(run("conversion","filtered","receipt-filtered",&Value::Null).unwrap().is_none());
    assert!(run("conversion","filtered","receipt-filtered-retry",&data).unwrap().is_none());
    assert!(matches!(dispatch_event_once(&config,&routing::Config::default(),Request{workspace:read_only,rule_id:"receipt-rule",run_id:"receipt-denied-run",task_id:"receipt-denied",now,trigger:Trigger::Event{tenant:"t1",kind:"conversion.subscription",data:&data}},&publisher,"conversion","denied"),Err(Error::Forbidden)));
    assert_eq!(conn.query("SELECT count(*)::text FROM tasks WHERE metadata->>'rule_id'='receipt-rule'",&[]).unwrap().rows[0][0].as_deref(),Some("2"));
    assert_eq!(conn.query("SELECT count(*)::text FROM rule_event_receipts WHERE rule_id='receipt-rule'",&[]).unwrap().rows[0][0].as_deref(),Some("3"));
    conn.batch(r#"UPDATE agent_rules SET enabled=false,action='{"codebase_id":"other-workspace","prompt":"Not here"}' WHERE id='receipt-rule'"#).unwrap();
    assert!(matches!(run("conversion","wrong-workspace","receipt-wrong-workspace",&data),Err(Error::Forbidden)));
    assert!(conn.query("SELECT event_id FROM rule_event_receipts WHERE event_id='wrong-workspace'",&[]).unwrap().rows.is_empty());
    conn.batch("DELETE FROM autonomous_decisions WHERE task_id IN (SELECT id FROM tasks WHERE metadata->>'rule_id'='receipt-rule'); DELETE FROM tasks WHERE metadata->>'rule_id'='receipt-rule'; DELETE FROM agent_rule_runs WHERE rule_id='receipt-rule'; DELETE FROM rule_event_receipts WHERE rule_id='receipt-rule'; DELETE FROM agent_rules WHERE id='receipt-rule'").unwrap();
}

fn exercise_conversion_rules<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{conversion_rules::{batch,Cursor},execution_claim::Error}};
    struct Identity(&'static str);
    impl IdentityVerifier for Identity {
        fn verify(&self)->Result<Object,AccessError>{
            let Value::Object(mut value)=json::parse(r#"{"user_id":"conversion-service","roles":[],"tenant_id":"t2","auth_source":"keycloak","scopes":[]}"#).unwrap() else {panic!()};
            value.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(value)
        }
    }
    let mut conn=db.connect();
    conn.batch(r#"INSERT INTO users(id,email,password_hash,tenant_id,status) VALUES ('conversion-owner','conversion-owner@example.invalid','unused','t1','active');
    INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action,cooldown_seconds) VALUES
    ('conversion-owned','t1','Owned','event','{"event_type":"conversion.subscription","filter":{"value_dollars":29}}','{"codebase_id":"w1","prompt":"Inspect conversion"}',0),
    ('conversion-foreign','t2','Foreign','event','{"event_type":"conversion.subscription"}','{"codebase_id":"w2","prompt":"Must not run"}',0),
    ('conversion-mismatch','t1','Wrong workspace','event','{"event_type":"conversion.subscription"}','{"codebase_id":"w2","prompt":"Must not run"}',0);"#).unwrap();
    conn.query("INSERT INTO conversion_events(id,user_id,event_type,email,value_dollars,created_at) VALUES ('conversion-rule-event','conversion-owner','subscription','owner@example.invalid',29.00,$1::timestamptz)",&[Some(&now.isoformat())]).unwrap();
    let mut cursor=Cursor::default();
    assert!(matches!(batch(runtime,&Identity("viewer"),now,&mut cursor),Err(Error::Forbidden)));
    let report=batch(runtime,&Identity("admin"),now,&mut cursor).unwrap();
    assert_eq!(report.evaluated,1);assert_eq!(report.created,1);assert_eq!(report.failed,0);
    assert_eq!(batch(runtime,&Identity("admin"),now,&mut cursor).unwrap().created,0);
    assert_eq!(batch(runtime,&Identity("admin"),now,&mut cursor).unwrap().created,0);
    assert_eq!(conn.query("SELECT rule_id FROM rule_event_receipts WHERE event_id='conversion-rule-event'",&[]).unwrap().rows,vec![vec![Some("conversion-owned".into())]]);
    conn.batch("DELETE FROM autonomous_decisions WHERE task_id IN (SELECT id FROM tasks WHERE metadata->>'rule_id'='conversion-owned'); DELETE FROM tasks WHERE metadata->>'rule_id'='conversion-owned'; DELETE FROM agent_rule_runs WHERE rule_id='conversion-owned'; DELETE FROM rule_event_receipts WHERE event_id='conversion-rule-event'; DELETE FROM agent_rules WHERE id IN ('conversion-owned','conversion-foreign','conversion-mismatch'); DELETE FROM conversion_events WHERE id='conversion-rule-event'; DELETE FROM users WHERE id='conversion-owner'").unwrap();
}

fn exercise_stripe_creation(db:&Database,config:&codetether_api::postgres::usage::Config,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},postgres::{stripe_creation::{self as ops,Operation,Kind,Claim},execution_claim::Error}};
    fn obj(s:&str)->Object {let Value::Object(o)=json::parse(s).unwrap() else {panic!()};o}
    let mut c=db.connect();
    c.batch("INSERT INTO users(id,email,password_hash,tenant_id,status) VALUES ('creation-user','creation@example.invalid','unused','t1','active')").unwrap();
    let request=obj(r#"{"email":"creation@example.invalid"}"#);
    let customer=||Operation{id:"creation-customer",user:"creation-user",tenant:"t1",kind:Kind::Customer,expected_customer:None,request:&request};
    c.batch("CREATE FUNCTION reject_creation() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'creation commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_creation AFTER INSERT ON stripe_creation_operations DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_creation();").unwrap();
    assert!(matches!(ops::claim(config,customer(),now),Err(Error::OutcomeUnknown)));
    assert!(c.query("SELECT id FROM stripe_creation_operations WHERE id='creation-customer'",&[]).unwrap().rows.is_empty());
    c.batch("DROP TRIGGER reject_creation ON stripe_creation_operations; DROP FUNCTION reject_creation();").unwrap();
    let count=std::thread::scope(|scope|{
        let a=scope.spawn(||matches!(ops::claim(config,customer(),now).unwrap(),Claim::Acquired));
        let b=scope.spawn(||matches!(ops::claim(config,customer(),now).unwrap(),Claim::Acquired));
        usize::from(a.join().unwrap())+usize::from(b.join().unwrap())
    });assert_eq!(count,1);
    let changed=obj(r#"{"email":"changed@example.invalid"}"#);
    assert!(matches!(ops::claim(config,Operation{request:&changed,..customer()},now),Err(Error::Conflict)));
    assert!(matches!(ops::claim(config,Operation{id:"creation-second",..customer()},now).unwrap(),Claim::AlreadyAttempted));
    let result=obj(r#"{"id":"cus_created"}"#);
    c.batch("CREATE FUNCTION reject_creation() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'creation commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_creation AFTER UPDATE ON stripe_creation_operations DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_creation();").unwrap();
    assert_eq!(ops::complete(config,customer(),&result,now),Err(Error::OutcomeUnknown));
    assert_eq!(c.query("SELECT stripe_customer_id FROM users WHERE id='creation-user'",&[]).unwrap().rows,vec![vec![None]]);
    c.batch("DROP TRIGGER reject_creation ON stripe_creation_operations; DROP FUNCTION reject_creation();").unwrap();
    ops::complete(config,customer(),&result,now).unwrap();
    assert!(matches!(ops::claim(config,customer(),now).unwrap(),Claim::Completed(ref o) if o==&result));
    assert_eq!(c.query("SELECT stripe_customer_id FROM users WHERE id='creation-user'",&[]).unwrap().rows[0][0].as_deref(),Some("cus_created"));
    let session_request=obj(r#"{"return_url":"https://app.example/account"}"#);
    let portal=||Operation{id:"creation-portal",user:"creation-user",tenant:"t1",kind:Kind::Portal,expected_customer:Some("cus_created"),request:&session_request};
    assert!(matches!(ops::claim(config,portal(),now).unwrap(),Claim::Acquired));
    ops::failed(config,"creation-portal","creation-user","t1",false,now).unwrap();
    assert!(matches!(ops::claim(config,portal(),now).unwrap(),Claim::AlreadyAttempted));
    assert_eq!(ops::complete(config,portal(),&obj(r#"{"id":"bps_one","url":"https://billing.stripe.com/test"}"#),now),Err(Error::Conflict));
    let completed=||Operation{id:"creation-portal-ok",..portal()};
    assert!(matches!(ops::claim(config,completed(),now).unwrap(),Claim::Acquired));
    let result=obj(r#"{"id":"bps_one","url":"https://billing.stripe.com/test"}"#);
    ops::complete(config,completed(),&result,now).unwrap();
    c.batch("UPDATE users SET stripe_customer_id='cus_replaced' WHERE id='creation-user'").unwrap();
    assert!(matches!(ops::claim(config,completed(),now),Err(Error::Conflict)));
    c.batch("UPDATE users SET tenant_id='t2' WHERE id='creation-user'").unwrap();
    assert!(matches!(ops::claim(config,completed(),now),Err(Error::Forbidden)));
    c.batch("DELETE FROM stripe_creation_operations WHERE user_id='creation-user'; DELETE FROM users WHERE id='creation-user'").unwrap();
}

fn exercise_billing_portal<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,billing::stripe_sessions::{Session,Error as RemoteError},postgres::{billing_portal::{create_with,Request},loop_http::Services,execution_claim::Error}};
    use std::cell::Cell;
    struct Identity{checks:Cell<usize>,revoke:usize}
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
        self.checks.set(self.checks.get()+1);if self.checks.get()==self.revoke{return Err(AccessError::Unauthenticated)}
        let Value::Object(o)=json::parse(r#"{"user_id":"portal-native","tenant_id":"t1","auth_source":"keycloak","roles":["viewer"],"scopes":[]}"#).unwrap() else{panic!()};Ok(o)
    }}
    let services=Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
    let identity=Identity{checks:Cell::new(0),revoke:usize::MAX};
    let mut c=db.connect();
    c.batch("INSERT INTO users(id,email,password_hash,tenant_id,status,stripe_customer_id) VALUES ('portal-native','portal@example.invalid','unused','t1','active','cus_portal')").unwrap();
    let request=|id|Request{operation:id,return_url:"https://app.example/account",allowed_origins:&["https://app.example"]};
    let sent=Cell::new(0);
    let response=create_with(&services,&identity,request("portal-native-1"),now,|key,customer,url|{
        assert_eq!((key,customer,url),("portal-native-1","cus_portal","https://app.example/account"));
        let mut probe=db.connect();assert_eq!(probe.query("SELECT status FROM stripe_creation_operations WHERE id='portal-native-1'",&[]).unwrap().rows[0][0].as_deref(),Some("running"));
        sent.set(sent.get()+1);Ok(Session{id:"bps_native".into(),url:"https://billing.stripe.com/test".into()})
    }).unwrap();assert_eq!(response.id,"bps_native");assert_eq!(sent.get(),1);
    assert_eq!(create_with(&services,&identity,request("portal-native-1"),now,|_,_,_|panic!("duplicate send")).unwrap().id,"bps_native");
    assert!(matches!(create_with(&services,&identity,Request{return_url:"https://app.example.evil/account",..request("portal-invalid")},now,|_,_,_|panic!("invalid redirect")),Err(Error::Invalid)));
    assert!(matches!(create_with(&services,&identity,request("portal-unknown"),now,|_,_,_|Err(RemoteError::OutcomeUnknown)),Err(Error::OutcomeUnknown)));
    assert!(matches!(create_with(&services,&identity,request("portal-unknown"),now,|_,_,_|panic!("uncertain replay")),Err(Error::Conflict)));
    let revoked=Identity{checks:Cell::new(0),revoke:2};
    assert!(matches!(create_with(&services,&revoked,request("portal-revoked"),now,|_,_,_|panic!("revoked before send")),Err(Error::Forbidden)));
    assert!(matches!(create_with(&services,&identity,request("portal-reassigned"),now,|_,_,_|{
        let mut probe=db.connect();probe.batch("UPDATE users SET stripe_customer_id='cus_changed' WHERE id='portal-native'").unwrap();
        Ok(Session{id:"bps_stale".into(),url:"https://billing.stripe.com/stale".into()})
    }),Err(Error::Conflict)));
    assert!(matches!(create_with(&services,&identity,request("portal-native-1"),now,|_,_,_|panic!("stale cached result")),Err(Error::Conflict)));
    // Exercise the actual HTTP handler and wire adapter, including response replay.
    {
        use codetether_api::{http::{self,Header,client::LocalClient},postgres::billing_portal_http::{self,Config}};
        use std::io::{BufReader,Write};
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let config=Config::new(LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(5)).unwrap().with_bearer("test-gateway").unwrap(),vec!["https://app.example".into()]).unwrap();
        let gateway=std::thread::spawn(move||{
            let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let req=http::read_request(&mut BufReader::new(&mut socket)).unwrap();
            assert_eq!(req.target,"/v1/billing_portal/sessions");assert!(String::from_utf8(req.body).unwrap().contains("customer=cus_changed"));
            let body=r#"{"id":"bps_http","object":"billing_portal.session","customer":"cus_changed","url":"https://billing.stripe.com/session/http"}"#;
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
        });
        let mut req=http::Request{method:"POST".into(),target:billing_portal_http::PATH.into(),headers:vec![Header{name:"Idempotency-Key".into(),value:b"portal-http".to_vec()}],trailers:vec![],body:br#"{"return_url":"https://app.example/account"}"#.to_vec()};
        let run=|req:&http::Request|billing_portal_http::handle(req,&identity,Services{database:services.database,opa:services.opa,roles:services.roles},now,Some(&config));
        let first=run(&req);assert_eq!(first.status,200);assert_eq!(json::parse(std::str::from_utf8(&first.body).unwrap()).unwrap(),json::parse(r#"{"portal_url":"https://billing.stripe.com/session/http"}"#).unwrap());
        gateway.join().unwrap();
        assert_eq!(run(&req).status,200); // Gateway is gone: cache must serve the result.
        req.headers.push(Header{name:"idempotency-key".into(),value:b"duplicate".to_vec()});assert_eq!(run(&req).status,422);
        req.method="GET".into();assert_eq!(run(&req).status,405);
    }
    c.batch("DELETE FROM stripe_creation_operations WHERE user_id='portal-native'; DELETE FROM users WHERE id='portal-native'").unwrap();
}

fn exercise_billing_checkout<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,billing::stripe_sessions::{Session,Checkout,Error as RemoteError},postgres::{billing_checkout::{create_with,Request,Sender},loop_http::Services,execution_claim::Error}};
    struct Identity;
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(o)=json::parse(r#"{"user_id":"checkout-native","tenant_id":"t1","auth_source":"keycloak","roles":["viewer"],"scopes":[]}"#).unwrap() else{panic!()};Ok(o)}}
    struct Fake<'a>{db:&'a Database,customers:usize,sessions:usize,fail:bool}
    impl Sender for Fake<'_>{
        fn customer(&mut self,key:&str,user:&str,email:&str,name:Option<&str>)->Result<String,RemoteError>{
            self.customers+=1;assert!(key.starts_with("customer-"));assert_eq!(user,"checkout-native");assert_eq!(email,"checkout-native@example.invalid");assert_eq!(name,Some("Native Buyer"));
            if self.fail{return Err(RemoteError::OutcomeUnknown)}
            Ok("cus_checkout_native".into())
        }
        fn checkout(&mut self,key:&str,request:Checkout<'_>)->Result<Session,RemoteError>{
            self.sessions+=1;assert_eq!(key,"checkout-native-session");assert_eq!(request.user,"checkout-native");assert_eq!(request.customer,"cus_checkout_native");assert_eq!(request.price,"price_pro_monthly");
            let mut c=self.db.connect();assert_eq!(c.query("SELECT stripe_customer_id FROM users WHERE id='checkout-native'",&[]).unwrap().rows[0][0].as_deref(),Some("cus_checkout_native"));
            Ok(Session{id:"cs_native".into(),url:"https://checkout.stripe.com/native".into()})
        }
    }
    let services=Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};let identity=Identity;
    let mut c=db.connect();c.batch("INSERT INTO users(id,email,password_hash,tenant_id,status,first_name,last_name) VALUES ('checkout-native','checkout-native@example.invalid','unused','t1','active','Native','Buyer')").unwrap();
    let request=||Request{operation:"checkout-native-session",tier:"pro",success_url:"https://app.example/success",cancel_url:"https://app.example/cancel",allowed_origins:&["https://app.example"]};
    let mut sender=Fake{db,customers:0,sessions:0,fail:false};
    assert!(matches!(create_with(&services,&identity,Request{tier:"invalid",..request()},now,&mut sender),Err(Error::Invalid)));
    let result=create_with(&services,&identity,request(),now,&mut sender).unwrap();assert_eq!(result.id,"cs_native");assert_eq!((sender.customers,sender.sessions),(1,1));
    assert_eq!(create_with(&services,&identity,request(),now,&mut sender).unwrap().id,"cs_native");assert_eq!((sender.customers,sender.sessions),(1,1));
    assert!(matches!(create_with(&services,&identity,Request{success_url:"https://app.example/different",..request()},now,&mut sender),Err(Error::Conflict)));
    c.batch("DELETE FROM stripe_creation_operations WHERE user_id='checkout-native'; UPDATE users SET stripe_customer_id=NULL WHERE id='checkout-native'").unwrap();
    sender.fail=true;
    assert!(matches!(create_with(&services,&identity,request(),now,&mut sender),Err(Error::OutcomeUnknown)));
    assert!(matches!(create_with(&services,&identity,Request{operation:"another-checkout-key",..request()},now,&mut sender),Err(Error::Conflict)));
    assert_eq!((sender.customers,sender.sessions),(2,1));
    c.batch("DELETE FROM stripe_creation_operations WHERE user_id='checkout-native'").unwrap();
    struct Revoked(std::cell::Cell<usize>);
    impl IdentityVerifier for Revoked {fn verify(&self)->Result<Object,AccessError>{self.0.set(self.0.get()+1);if self.0.get()>=3{Err(AccessError::Unauthenticated)}else{Identity.verify()}}}
    sender.fail=false;
    assert!(matches!(create_with(&services,&Revoked(std::cell::Cell::new(0)),request(),now,&mut sender),Err(Error::Forbidden)));
    assert_eq!((sender.customers,sender.sessions),(3,1));
    assert_eq!(c.query("SELECT stripe_customer_id FROM users WHERE id='checkout-native'",&[]).unwrap().rows,vec![vec![None]]);
    c.batch("DELETE FROM stripe_creation_operations WHERE user_id='checkout-native'").unwrap();
    {
        use codetether_api::{http::{self,Header,client::LocalClient},postgres::billing_portal_http::{self,Config}};
        use std::io::{BufReader,Write};
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let config=Config::new(LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(5)).unwrap().with_bearer("test-gateway").unwrap(),vec!["https://app.example".into()]).unwrap().with_routes(false,true);
        let gateway=std::thread::spawn(move||{
            for (path,body) in [
                ("/v1/customers",r#"{"id":"cus_http_checkout","object":"customer","email":"checkout-native@example.invalid","metadata":{"user_id":"checkout-native"}}"#),
                ("/v1/checkout/sessions",r#"{"id":"cs_http_checkout","object":"checkout.session","customer":"cus_http_checkout","client_reference_id":"checkout-native","mode":"subscription","url":"https://checkout.stripe.com/session/http"}"#)
            ] {
                let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let req=http::read_request(&mut BufReader::new(&mut socket)).unwrap();assert_eq!(req.target,path);
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let mut req=http::Request{method:"POST".into(),target:billing_portal_http::CHECKOUT_PATH.into(),headers:vec![Header{name:"Idempotency-Key".into(),value:b"checkout-http".to_vec()}],trailers:vec![],body:br#"{"tier":"pro","success_url":"https://app.example/success","cancel_url":"https://app.example/cancel"}"#.to_vec()};
        let run=|req:&http::Request|billing_portal_http::handle(req,&identity,Services{database:services.database,opa:services.opa,roles:services.roles},now,Some(&config));
        let first=run(&req);assert_eq!(first.status,200);assert_eq!(json::parse(std::str::from_utf8(&first.body).unwrap()).unwrap(),json::parse(r#"{"checkout_url":"https://checkout.stripe.com/session/http"}"#).unwrap());
        gateway.join().unwrap();assert_eq!(run(&req).status,200);
        req.body=br#"{"tier":"invalid","success_url":"https://app.example/success","cancel_url":"https://app.example/cancel"}"#.to_vec();assert_eq!(run(&req).status,400);
        req.target=billing_portal_http::PATH.into();req.body=br#"{"return_url":"https://app.example/account"}"#.to_vec();assert_eq!(run(&req).status,503);
    }
    c.batch("DELETE FROM stripe_creation_operations WHERE user_id='checkout-native'; DELETE FROM users WHERE id='checkout-native'").unwrap();
}

fn exercise_user_billing_status<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
    use codetether_api::{json::{self,Object,Value},http::Request,policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{user_billing_status::{handle,PATH},loop_http::Services}};
    struct Identity(&'static str,&'static str,&'static str);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
        let Value::Object(mut o)=json::parse(r#"{"user_id":"billing-status-user","tenant_id":"t1","auth_source":"keycloak","roles":["viewer"],"scopes":[]}"#).unwrap() else{panic!()};
        o.insert("tenant_id".into(),Value::String(self.0.into()));o.insert("auth_source".into(),Value::String(self.1.into()));o.insert("scopes".into(),Value::Array(vec![Value::String(self.2.into())]));Ok(o)
    }}
    let mut c=db.connect();c.batch("INSERT INTO users(id,email,password_hash,tenant_id,status,tier_id,tasks_used_this_month,tasks_limit,concurrency_limit,max_runtime_seconds,stripe_subscription_status,stripe_current_period_end) VALUES ('billing-status-user','status@example.invalid','unused','t1','active','pro',12,99,7,3600,'active','2026-11-23T10:20:30.123456+02:00')").unwrap();
    let mut req=Request{method:"GET".into(),target:PATH.into(),headers:vec![],trailers:vec![],body:vec![]};
    let run=|req:&Request,identity:&Identity|handle(req,identity,Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles});
    let response=run(&req,&Identity("t1","keycloak",""));assert_eq!(response.status,200);
    let Value::Object(result)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else{panic!()};
    assert_eq!(result.len(),8);assert_eq!(result.get("tier"),Some(&Value::String("pro".into())));assert_eq!(result.get("tasks_used"),Some(&Value::from(12_u64)));assert_eq!(result.get("tasks_limit"),Some(&Value::from(99_u64)));assert_eq!(result.get("current_period_end"),Some(&Value::String("2026-11-23T08:20:30.123456+00:00".into())));
    assert_eq!(run(&req,&Identity("t1","api_key","billing:read")).status,200);
    assert_eq!(run(&req,&Identity("t1","api_key","billing:write")).status,403);
    assert_eq!(run(&req,&Identity("t2","keycloak","")).status,404);
    req.target.push_str("?user_id=somebody-else");assert_eq!(run(&req,&Identity("t1","keycloak","")).status,422);req.target=PATH.into();
    req.method="POST".into();assert_eq!(run(&req,&Identity("t1","keycloak","")).status,405);req.method="GET".into();
    c.batch("UPDATE users SET tier_id=NULL,tasks_used_this_month=0,tasks_limit=0,concurrency_limit=0,max_runtime_seconds=0,stripe_subscription_status=NULL,stripe_current_period_end=NULL WHERE id='billing-status-user'").unwrap();
    let response=run(&req,&Identity("t1","keycloak",""));assert_eq!(response.status,200);
    assert_eq!(json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),json::parse(r#"{"tier":"free","tier_name":"Free","stripe_subscription_status":null,"current_period_end":null,"tasks_used":0,"tasks_limit":10,"concurrency_limit":1,"max_runtime_seconds":600}"#).unwrap());
    c.batch("DELETE FROM users WHERE id='billing-status-user'").unwrap();
}

fn exercise_tenant_invoices<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
    use codetether_api::{json::{self,Object,Value},http::{self,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{tenant_invoices::{handle,PATH},loop_http::Services}};
    use std::io::{BufReader,Write};
    struct Identity(&'static str);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(mut o)=json::parse(r#"{"user_id":"invoice-reader","tenant_id":"invoice-native","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap() else{panic!()};o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)}}
    let mut c=db.connect();c.batch("INSERT INTO tenants(id,realm_name,stripe_customer_id) VALUES ('invoice-native','invoice-native','cus_invoice')").unwrap();
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(5)).unwrap().with_bearer("test-gateway").unwrap();
    let mut req=http::Request{method:"GET".into(),target:PATH.into(),headers:vec![],trailers:vec![],body:vec![]};
    let run=|req:&http::Request,role|handle(req,&Identity(role),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},Some(&client));
    assert_eq!(run(&req,"viewer").status,403);
    req.target=format!("{PATH}?limit=101");assert_eq!(run(&req,"admin").status,422);req.target=PATH.into();
    std::thread::scope(|scope|{
        let gateway=scope.spawn(||{
            for index in 0..3 {
                let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();let request=http::read_request(&mut BufReader::new(&mut socket)).unwrap();assert_eq!(request.target,"/v1/invoices?customer=cus_invoice&limit=10");
                if index==2{let mut c=db.connect();c.batch("UPDATE tenants SET stripe_customer_id='cus_replaced' WHERE id='invoice-native'").unwrap();}
                let customer=if index==1{"cus_foreign"}else{"cus_invoice"};
                let body=format!(r#"{{"object":"list","data":[{{"id":"in_one","object":"invoice","customer":"{customer}","status":"paid","amount_due":2900,"amount_paid":2900,"currency":"usd","created":0,"period_start":0,"period_end":86400,"number":null,"invoice_pdf":null,"hosted_invoice_url":null}}]}}"#);
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let response=run(&req,"admin");assert_eq!(response.status,200);let value=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap();assert!(json::encode(&value).contains("1970-01-02T00:00:00"));assert!(!json::encode(&value).contains("cus_invoice"));
        assert_eq!(run(&req,"admin").status,503);assert_eq!(run(&req,"admin").status,409);gateway.join().unwrap();
    });
    c.batch("UPDATE tenants SET stripe_customer_id=NULL WHERE id='invoice-native'").unwrap();assert_eq!(run(&req,"admin").body,br#"{"invoices":[]}"#);
    c.batch("DELETE FROM tenants WHERE id='invoice-native'").unwrap();
}

fn exercise_tenant_subscription_read<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
    use codetether_api::{json::{self,Object,Value},http::{self,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{tenant_subscription_read::{handle,PATH},loop_http::Services}};
    use std::io::{BufReader,Write};
    struct Identity;
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(o)=json::parse(r#"{"user_id":"subscription-reader","tenant_id":"subscription-native","auth_source":"keycloak","roles":["admin"],"scopes":[]}"#).unwrap() else{panic!()};Ok(o)}}
    let mut c=db.connect();c.batch("INSERT INTO tenants(id,realm_name,stripe_customer_id,stripe_subscription_id,plan) VALUES ('subscription-native','subscription-native','cus_subscription','sub_native','free')").unwrap();
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(5)).unwrap().with_bearer("test-gateway").unwrap();
    let req=http::Request{method:"GET".into(),target:PATH.into(),headers:vec![],trailers:vec![],body:vec![]};
    let run=||handle(&req,&Identity,Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},Some(&client));
    std::thread::scope(|scope|{
        let gateway=scope.spawn(||{
            for index in 0..4 {
                let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();let request=http::read_request(&mut BufReader::new(&mut socket)).unwrap();assert_eq!(request.target,"/v1/subscriptions/sub_native");
                if index==3{let mut c=db.connect();c.batch("UPDATE tenants SET stripe_subscription_id='sub_replaced' WHERE id='subscription-native'").unwrap();}
                let customer=if index==2{"cus_foreign"}else{"cus_subscription"};
                let body=if index==1{r#"{"error":{"code":"resource_missing"}}"#.to_owned()}else{format!(r#"{{"id":"sub_native","object":"subscription","customer":"{customer}","status":"active","cancel_at_period_end":true,"items":{{"data":[{{"price":{{"id":"price_1SoawKE8yr4fu4JjkHQA2Y2c"}},"current_period_end":86400}}]}}}}"#)};
                let status=if index==1{404}else{200};write!(socket,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let response=run();assert_eq!(response.status,200);assert_eq!(json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),json::parse(r#"{"plan":"pro","status":"active","current_period_end":"1970-01-02T00:00:00","cancel_at_period_end":true}"#).unwrap());
        let response=run();assert_eq!(response.status,200);assert!(std::str::from_utf8(&response.body).unwrap().contains("free"));
        assert_eq!(run().status,503);assert_eq!(run().status,409);gateway.join().unwrap();
    });
    c.batch("UPDATE tenants SET stripe_subscription_id=NULL WHERE id='subscription-native'").unwrap();assert_eq!(run().status,200);
    c.batch("DELETE FROM tenants WHERE id='subscription-native'").unwrap();
}

fn exercise_tenant_billing_operations(db:&Database,config:&codetether_api::postgres::usage::Config,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},postgres::{tenant_billing_operations::{self as ops,Operation,Kind,Claim},execution_claim::Error}};
    fn obj(s:&str)->Object {let Value::Object(o)=json::parse(s).unwrap() else{panic!()};o}
    let mut c=db.connect();c.batch("INSERT INTO tenants(id,realm_name) VALUES ('billing-ops','billing-ops')").unwrap();
    let request=obj(r#"{"email":"billing@example.invalid"}"#);
    let customer=||Operation{id:"tenant-customer",actor:"admin-one",tenant:"billing-ops",kind:Kind::Customer,expected_customer:None,expected_subscription:None,request:&request};
    c.batch("CREATE FUNCTION reject_tenant_billing() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test'; END $$; CREATE CONSTRAINT TRIGGER reject_tenant_billing AFTER INSERT ON tenant_billing_operations DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_tenant_billing();").unwrap();
    assert!(matches!(ops::claim(config,customer(),now),Err(Error::OutcomeUnknown)));
    assert!(c.query("SELECT id FROM tenant_billing_operations WHERE tenant_id='billing-ops'",&[]).unwrap().rows.is_empty());
    c.batch("DROP TRIGGER reject_tenant_billing ON tenant_billing_operations; DROP FUNCTION reject_tenant_billing();").unwrap();
    let count=std::thread::scope(|scope|{let a=scope.spawn(||matches!(ops::claim(config,customer(),now).unwrap(),Claim::Acquired));let b=scope.spawn(||matches!(ops::claim(config,customer(),now).unwrap(),Claim::Acquired));usize::from(a.join().unwrap())+usize::from(b.join().unwrap())});assert_eq!(count,1);
    assert!(matches!(ops::claim(config,Operation{actor:"admin-two",..customer()},now),Err(Error::Forbidden)));
    let changed=obj(r#"{"email":"changed@example.invalid"}"#);assert!(matches!(ops::claim(config,Operation{request:&changed,..customer()},now),Err(Error::Conflict)));
    let result=obj(r#"{"id":"cus_tenant"}"#);
    c.batch("CREATE FUNCTION reject_tenant_billing() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test'; END $$; CREATE CONSTRAINT TRIGGER reject_tenant_billing AFTER UPDATE ON tenant_billing_operations DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_tenant_billing();").unwrap();
    assert_eq!(ops::complete(config,customer(),&result,now),Err(Error::OutcomeUnknown));assert_eq!(c.query("SELECT stripe_customer_id FROM tenants WHERE id='billing-ops'",&[]).unwrap().rows,vec![vec![None]]);
    c.batch("DROP TRIGGER reject_tenant_billing ON tenant_billing_operations; DROP FUNCTION reject_tenant_billing();").unwrap();
    ops::complete(config,customer(),&result,now).unwrap();assert!(matches!(ops::claim(config,customer(),now).unwrap(),Claim::Completed(_)));
    c.batch("UPDATE tenants SET stripe_subscription_id='sub_tenant' WHERE id='billing-ops'").unwrap();
    let cancel=||Operation{id:"tenant-cancel",actor:"admin-one",tenant:"billing-ops",kind:Kind::Cancel,expected_customer:Some("cus_tenant"),expected_subscription:Some("sub_tenant"),request:&request};
    assert!(matches!(ops::claim(config,cancel(),now).unwrap(),Claim::Acquired));
    assert!(matches!(ops::claim(config,Operation{id:"tenant-change",kind:Kind::Change,..cancel()},now).unwrap(),Claim::AlreadyAttempted));
    ops::failed(config,"tenant-cancel","admin-one","billing-ops",false,now).unwrap();
    assert!(matches!(ops::claim(config,Operation{id:"tenant-change",kind:Kind::Change,..cancel()},now).unwrap(),Claim::AlreadyAttempted));
    assert_eq!(ops::complete(config,cancel(),&result,now),Err(Error::Conflict));
    // Explicit test reconciliation clears the unknown barrier; a stale link still fails.
    c.batch("UPDATE tenant_billing_operations SET status='rejected' WHERE id='tenant-cancel'").unwrap();
    let change=||Operation{id:"tenant-change",kind:Kind::Change,..cancel()};assert!(matches!(ops::claim(config,change(),now).unwrap(),Claim::Acquired));
    c.batch("UPDATE tenants SET stripe_subscription_id='sub_replaced' WHERE id='billing-ops'").unwrap();assert_eq!(ops::complete(config,change(),&result,now),Err(Error::Conflict));
    c.batch("DELETE FROM tenant_billing_operations WHERE tenant_id='billing-ops'; DELETE FROM tenants WHERE id='billing-ops'").unwrap();
}

fn exercise_tenant_portal<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},http::{self,Header,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{billing_portal_http::{handle,Config},tenant_portal::PATH,loop_http::Services}};
    use std::io::{BufReader,Write};
    struct Identity(&'static str);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(mut o)=json::parse(r#"{"user_id":"tenant-portal-admin","tenant_id":"tenant-portal","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap() else{panic!()};o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)}}
    let mut c=db.connect();c.batch("INSERT INTO tenants(id,realm_name,stripe_customer_id,stripe_subscription_id) VALUES ('tenant-portal','tenant-portal','cus_tenant_portal','sub_tenant_portal')").unwrap();
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let config=Config::new(LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(5)).unwrap().with_bearer("test-gateway").unwrap(),vec!["https://app.example".into()]).unwrap().with_routes(false,false).with_tenant_portal(true);
    let mut req=http::Request{method:"POST".into(),target:PATH.into(),headers:vec![Header{name:"idempotency-key".into(),value:b"tenant-portal-one".to_vec()}],trailers:vec![],body:br#"{"return_url":"https://app.example/account"}"#.to_vec()};
    let run=|req:&http::Request,role|handle(req,&Identity(role),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},now,Some(&config));
    assert_eq!(run(&req,"viewer").status,403);
    let gateway=std::thread::spawn(move||{
        for index in 0..2 {
            let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();let request=http::read_request(&mut BufReader::new(&mut socket)).unwrap();assert_eq!(request.target,"/v1/billing_portal/sessions");assert!(String::from_utf8(request.body).unwrap().contains("customer=cus_tenant_portal"));
            let (status,body)=if index==0{(200,r#"{"id":"bps_tenant_portal","object":"billing_portal.session","customer":"cus_tenant_portal","url":"https://billing.stripe.com/session/tenant"}"#)}else{(500,r#"{"error":{}}"#)};
            write!(socket,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    let response=run(&req,"admin");assert_eq!(response.status,200);assert_eq!(json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),json::parse(r#"{"portal_url":"https://billing.stripe.com/session/tenant"}"#).unwrap());
    assert_eq!(run(&req,"admin").status,200);
    req.headers[0].value=b"tenant-portal-two".to_vec();assert_eq!(run(&req,"admin").status,503);gateway.join().unwrap();
    req.headers[0].value=b"tenant-portal-three".to_vec();assert_eq!(run(&req,"admin").status,409);
    c.batch("UPDATE tenants SET stripe_customer_id='cus_other' WHERE id='tenant-portal'").unwrap();req.headers[0].value=b"tenant-portal-one".to_vec();assert_eq!(run(&req,"admin").status,409);
    c.batch("DELETE FROM tenant_billing_operations WHERE tenant_id='tenant-portal'; DELETE FROM tenants WHERE id='tenant-portal'").unwrap();
}

fn exercise_tenant_checkout<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},http::{self,Header,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{billing_portal_http::{handle,Config},tenant_checkout::PATH,loop_http::Services}};
    use std::io::{BufReader,Write};
    struct Identity(&'static str);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(mut o)=json::parse(r#"{"user_id":"tenant-checkout-admin","tenant_id":"tenant-checkout","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap() else{panic!()};o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)}}
    let mut c=db.connect();c.batch("INSERT INTO tenants(id,realm_name) VALUES ('tenant-checkout','tenant-checkout')").unwrap();
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let config=Config::new(LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(5)).unwrap().with_bearer("test-gateway").unwrap(),vec!["https://app.example".into()]).unwrap().with_routes(false,false).with_tenant_checkout(true);
    let mut req=http::Request{method:"POST".into(),target:PATH.into(),headers:vec![Header{name:"idempotency-key".into(),value:b"tenant-checkout-one".to_vec()}],trailers:vec![],body:br#"{"plan":"PRO","success_url":"https://app.example/success","cancel_url":"https://app.example/cancel"}"#.to_vec()};
    let run=|req:&http::Request,role|handle(req,&Identity(role),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},now,Some(&config));
    assert_eq!(run(&req,"viewer").status,403);assert_eq!(run(&req,"admin").status,409);
    c.batch("UPDATE tenants SET stripe_customer_id='cus_tenant_checkout' WHERE id='tenant-checkout'").unwrap();
    let gateway=std::thread::spawn(move||{
        let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();let request=http::read_request(&mut BufReader::new(&mut socket)).unwrap();assert_eq!(request.target,"/v1/checkout/sessions");let body=String::from_utf8(request.body).unwrap();assert!(body.contains("customer=cus_tenant_checkout"));assert!(body.contains("price_1SoawKE8yr4fu4JjkHQA2Y2c"));assert!(!body.contains("client_reference_id"));assert!(!body.contains("metadata"));
        let body=r#"{"id":"cs_tenant_checkout","object":"checkout.session","customer":"cus_tenant_checkout","mode":"subscription","url":"https://checkout.stripe.com/session/tenant"}"#;
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
    });
    let response=run(&req,"admin");assert_eq!(response.status,200);assert_eq!(json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),json::parse(r#"{"checkout_url":"https://checkout.stripe.com/session/tenant"}"#).unwrap());gateway.join().unwrap();
    assert_eq!(run(&req,"admin").status,200);
    req.body=br#"{"plan":"enterprise","success_url":"https://app.example/success","cancel_url":"https://app.example/cancel"}"#.to_vec();assert_eq!(run(&req,"admin").status,409);
    req.body=br#"{"plan":"free","success_url":"https://app.example/success","cancel_url":"https://app.example/cancel"}"#.to_vec();assert_eq!(run(&req,"admin").status,400);
    c.batch("DELETE FROM tenant_billing_operations WHERE tenant_id='tenant-checkout'; DELETE FROM tenants WHERE id='tenant-checkout'").unwrap();
}

fn exercise_tenant_setup<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},http::{self,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{tenant_setup::{handle,PATH},loop_http::Services}};
    use std::io::{BufReader,Write};
    struct Identity(&'static str);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(mut o)=json::parse(r#"{"user_id":"tenant-setup-admin","tenant_id":"tenant-setup","email":"setup@example.invalid","name":"Setup Admin","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap() else{panic!()};o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)}}
    let mut c=db.connect();c.batch("INSERT INTO tenants(id,realm_name,display_name) VALUES ('tenant-setup','tenant-setup','Setup Tenant')").unwrap();
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(5)).unwrap();
    let req=http::Request{method:"POST".into(),target:PATH.into(),headers:vec![],trailers:vec![],body:vec![]};
    let run=|role|handle(&req,&Identity(role),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},now,Some(&client));
    assert_eq!(run("viewer").status,403);
    let gateway=std::thread::spawn(move||{
        for step in 0..5 {
            let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();let request=http::read_request(&mut BufReader::new(&mut socket)).unwrap();
            let body=match step {
                0|3=>{assert_eq!(request.method,"POST");assert_eq!(request.target,"/v1/customers");let form=String::from_utf8(request.body.clone()).unwrap();assert!(form.contains("metadata%5Btenant_id%5D=tenant-setup"));assert!(form.contains("name=Setup%20Tenant"));assert_eq!(request.header_values("Idempotency-Key").count(),1);
                    if step==0 {r#"{"id":"cus_setup","object":"customer","email":"setup@example.invalid","metadata":{"tenant_id":"tenant-setup"}}"#}else{r#"{"id":"cus_replaced","object":"customer","email":"setup@example.invalid","metadata":{"tenant_id":"tenant-setup"}}"#}}
                1=>{assert_eq!(request.method,"GET");assert_eq!(request.target,"/v1/customers/cus_setup");r#"{"id":"cus_setup","object":"customer","metadata":{"tenant_id":"tenant-setup"},"default_source":"card_one"}"#}
                2=>r#"{"id":"cus_setup","object":"customer","deleted":true}"#,
                _=>r#"{"id":"cus_replaced","object":"customer","metadata":{"tenant_id":"wrong"}}"#,
            };
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    for expected in [r#"{"customer_id":"cus_setup","has_payment_method":false}"#,r#"{"customer_id":"cus_setup","has_payment_method":true}"#,r#"{"customer_id":"cus_replaced","has_payment_method":false}"#] {
        let response=run("admin");assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));assert_eq!(json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),json::parse(expected).unwrap());
    }
    assert_eq!(run("admin").status,503);gateway.join().unwrap();
    c.batch("DO $$ BEGIN IF (SELECT stripe_customer_id FROM tenants WHERE id='tenant-setup') != 'cus_replaced' OR (SELECT count(*) FROM tenant_billing_operations WHERE tenant_id='tenant-setup' AND status='completed') != 2 THEN RAISE EXCEPTION 'customer setup not committed'; END IF; END $$; DELETE FROM tenant_billing_operations WHERE tenant_id='tenant-setup'; DELETE FROM tenants WHERE id='tenant-setup'").unwrap();
}

fn exercise_tenant_subscription_write<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},http::{self,Header,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{tenant_subscription_write::{handle,CANCEL,CHANGE},loop_http::Services}};
    use std::io::{BufReader,Write};
    struct Identity(&'static str);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(mut o)=json::parse(r#"{"user_id":"tenant-sub-admin","tenant_id":"tenant-sub-write","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap() else{panic!()};o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)}}
    let mut c=db.connect();c.batch("INSERT INTO tenants(id,realm_name,stripe_customer_id,stripe_subscription_id,plan) VALUES ('tenant-sub-write','tenant-sub-write','cus_subwrite','sub_subwrite','pro')").unwrap();
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(5)).unwrap();
    let run=|path:&str,body:&str,key:&str,role|handle(&http::Request{method:"POST".into(),target:path.into(),headers:vec![Header{name:"idempotency-key".into(),value:key.as_bytes().to_vec()}],trailers:vec![],body:body.as_bytes().to_vec()},&Identity(role),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},now,Some(&client));
    assert_eq!(run(CANCEL,"{}","deny","viewer").status,403);
    assert_eq!(run(CHANGE,r#"{"new_plan":"free"}"#,"bad","admin").status,400);
    let gateway=std::thread::spawn(move||{
        for step in 0..8 {
            let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();let request=http::read_request(&mut BufReader::new(&mut socket)).unwrap();assert_eq!(request.target,"/v1/subscriptions/sub_subwrite");
            if step%2==0 {assert_eq!(request.method,"GET");}else if step==5{assert_eq!(request.method,"DELETE");assert!(request.body.is_empty());}else{assert_eq!(request.method,"POST");assert_eq!(request.header_values("Idempotency-Key").count(),1);let form=String::from_utf8(request.body).unwrap();if step==3 {assert_eq!(form,"items%5B0%5D%5Bid%5D=si_one&items%5B0%5D%5Bprice%5D=price_1SoawKE8yr4fu4Jj7iDEjsk6&proration_behavior=create_prorations");}else{assert_eq!(form,"cancel_at_period_end=true");}}
            let status=if step==7{500}else{200};
            let body=if step==7{"{}".into()}else{format!(r#"{{"id":"sub_subwrite","object":"subscription","customer":"cus_subwrite","status":"{}","cancel_at_period_end":{},"items":{{"data":[{{"id":"si_one","price":"{}","current_period_end":86400}}]}}}}"#,if step==5{"canceled"}else{"active"},step==1,if step==3{"price_1SoawKE8yr4fu4Jj7iDEjsk6"}else{"price_1SoawKE8yr4fu4JjkHQA2Y2c"})};
            write!(socket,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    for (path,body,key,plan,status,cancel) in [(CANCEL,"{}","cancel-later","pro","active",true),(CHANGE,r#"{"new_plan":"enterprise"}"#,"change","enterprise","active",false),(CANCEL,r#"{"at_period_end":false}"#,"cancel-now","pro","canceled",false)] {
        let response=run(path,body,key,"admin");assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));let Value::Object(o)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};assert_eq!(o.get("plan"),Some(&Value::String(plan.into())));assert_eq!(o.get("status"),Some(&Value::String(status.into())));assert_eq!(o.get("cancel_at_period_end"),Some(&Value::Bool(cancel)));assert_eq!(o.get("current_period_end"),Some(&Value::String("1970-01-02T00:00:00".into())));
        assert_eq!(run(path,body,key,"admin").body,response.body);
    }
    assert_eq!(run(CANCEL,"{}","unknown","admin").status,503);gateway.join().unwrap();
    assert_eq!(run(CANCEL,"{}","unknown","admin").status,409);
    assert_eq!(run(CANCEL,"{}","another","admin").status,409);
    c.batch("DELETE FROM tenant_billing_operations WHERE tenant_id='tenant-sub-write'; DELETE FROM tenants WHERE id='tenant-sub-write'").unwrap();
}

fn exercise_meter_report_command(db:&Database){
    use codetether_api::{billing::meter,http};
    use std::io::{BufReader,Write};
    let mut c=db.connect();c.batch("INSERT INTO tenants(id,realm_name,billing_model,stripe_customer_id) VALUES ('meter-cli','meter-cli','metered','cus_cli'); INSERT INTO token_usage(tenant_id,provider,model,cost_micro_cents,created_at,stripe_reported) VALUES ('meter-cli','meter-cli','fractional',12345,now(),false)").unwrap();
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let address=listener.local_addr().unwrap();
    let url=format!("postgresql://postgres@{}/postgres",db.dir.to_str().unwrap().replace('/',"%2F"));
    let run=||Command::new(env!("CARGO_BIN_EXE_codetether-meter")).env_clear().env("DATABASE_URL",&url).env("CODETETHER_STRIPE_GATEWAY_ADDR",address.to_string()).env("CODETETHER_STRIPE_GATEWAY_TOKEN","gateway-test").args(["report","meter-cli","token_cents"]).output().unwrap();
    std::thread::scope(|scope|{
        let server=scope.spawn(||{
            for step in 0..2 {
                let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();let request=http::read_request(&mut BufReader::new(&mut socket)).unwrap();assert_eq!(request.method,"POST");assert_eq!(request.target,meter::PATH);assert_eq!(request.header_values("Stripe-Version").collect::<Vec<_>>(),vec![meter::API_VERSION.as_bytes()]);assert_eq!(request.header_values("Authorization").collect::<Vec<_>>(),vec![b"Bearer gateway-test".as_slice()]);
                let form=std::str::from_utf8(&request.body).unwrap();let field=|key:&str|form.split('&').find_map(|s|s.strip_prefix(key)).unwrap();assert_eq!(field("event_name="),"token_cents");assert_eq!(field("payload%5Bstripe_customer_id%5D="),"cus_cli");assert_eq!(request.header_values("Idempotency-Key").collect::<Vec<_>>(),vec![field("identifier=").as_bytes()]);
                let body=if step==0 {
                    assert_eq!(field("payload%5Bvalue%5D="),"1.2345");
                    db.connect().batch("INSERT INTO token_usage(tenant_id,provider,model,cost_micro_cents,created_at,stripe_reported) VALUES ('meter-cli','meter-cli','concurrent',1,now(),false)").unwrap();
                    format!(r#"{{"object":"billing.meter_event","event_name":"token_cents","identifier":"{}","timestamp":{},"payload":{{"stripe_customer_id":"cus_cli","value":"1.2345"}}}}"#,field("identifier="),field("timestamp="))
                }else{assert_eq!(field("payload%5Bvalue%5D="),"0.0001");"{}".into()};
                let status=if step==0{200}else{500};write!(socket,"HTTP/1.1 {status} Result\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let first=run();assert!(first.status.success(),"{}",String::from_utf8_lossy(&first.stderr));assert_eq!(String::from_utf8(first.stdout).unwrap().trim(),r#"{"prepared":1,"accepted":1}"#);
        assert_eq!(c.query("SELECT count(*)::text FROM token_usage WHERE tenant_id='meter-cli' AND stripe_reported",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
        let second=run();assert!(!second.status.success());server.join().unwrap();
    });
    drop(listener);
    let retry=run();assert!(!retry.status.success());assert!(String::from_utf8_lossy(&retry.stderr).contains("reconciliation"));
    assert_eq!(c.query("SELECT attempt_count::text FROM stripe_meter_outbox WHERE tenant_id='meter-cli' AND state='reconcile'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    c.batch("DELETE FROM stripe_meter_outbox WHERE tenant_id='meter-cli'; DELETE FROM token_usage WHERE tenant_id='meter-cli'; DELETE FROM tenants WHERE id='meter-cli'").unwrap();
}

fn exercise_marketing_automation<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},marketing::{Action,Executor,Failure,Step},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{marketing_automation::run,loop_http::Services,execution_claim::Error}};
    struct Identity(&'static str);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(mut o)=json::parse(r#"{"user_id":"automation-admin","tenant_id":"t1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)}}
    struct Fake<'a>{db:&'a Database,actions:Vec<Action>,unknown:bool}
    impl Executor for Fake<'_>{fn execute(&mut self,step:&Step)->Result<Value,Failure>{
        self.actions.push(step.action);
        let mut c=self.db.connect();assert_eq!(c.query("SELECT count(*)::text FROM marketing_automation_actions WHERE status='started'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
        if self.unknown && matches!(step.action,Action::AdSync{..}){return Err(Failure::Unknown("timeout".into()));}
        Ok(json::parse(match step.action{Action::AdSync{..}=>r#"{"overallRoas":1,"totalConversions":10}"#,_=>r#"{}"#}).unwrap())
    }}
    let services=||Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
    let mut fake=Fake{db,actions:vec![],unknown:false};
    assert_eq!(run(services(),&Identity("viewer"),"auto-denied",1,now,&mut fake),Err(Error::Forbidden));assert!(fake.actions.is_empty());
    assert!(run(services(),&Identity("admin"),"auto-one",1,now,&mut fake).is_ok());assert_eq!(fake.actions.len(),3);
    assert_eq!(run(services(),&Identity("admin"),"auto-one",1,now,&mut fake),Err(Error::Conflict));
    assert!(run(services(),&Identity("admin"),"auto-cap",1,now,&mut fake).is_ok());assert_eq!(fake.actions.len(),5);
    let mut c=db.connect();assert_eq!(c.query("SELECT reserved::text FROM marketing_automation_quota",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    assert_eq!(c.query("SELECT count(*)::text FROM autonomous_decisions WHERE source='marketing_automation' AND id LIKE 'automation:auto-%'",&[]).unwrap().rows,vec![vec![Some("5".into())]]);
    c.batch("UPDATE marketing_automation_quota SET week_start='2000-01-01'").unwrap();
    assert!(run(services(),&Identity("admin"),"auto-next-week",1,now,&mut fake).is_ok());assert_eq!(fake.actions.len(),8);
    assert_eq!(c.query("SELECT reserved::text FROM marketing_automation_quota",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    let request=codetether_api::http::Request{method:"GET".into(),target:codetether_api::postgres::marketing_status::PATH.into(),headers:vec![],trailers:vec![],body:vec![]};
    let response=codetether_api::postgres::marketing_status::handle(&request,&Identity("admin"),services(),&runtime.loops,now);
    assert_eq!(response.status,200);let Value::Object(status)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
    assert_eq!(status.get("videos_this_week"),Some(&Value::from(1u64)));assert_eq!(status.get("running"),Some(&Value::Bool(false)));assert_eq!(status.get("unresolved_runs"),Some(&Value::from(0u64)));
    assert_eq!(codetether_api::postgres::marketing_status::handle(&request,&Identity("viewer"),services(),&runtime.loops,now).status,403);
    fake.unknown=true;
    assert!(run(services(),&Identity("admin"),"auto-unknown",1,now,&mut fake).is_ok());let count=fake.actions.len();
    assert_eq!(run(services(),&Identity("admin"),"auto-blocked",1,now,&mut fake),Err(Error::Conflict));assert_eq!(fake.actions.len(),count);
    assert_eq!(c.query("SELECT status FROM marketing_automation_runs WHERE id='auto-unknown'",&[]).unwrap().rows,vec![vec![Some("unknown".into())]]);
    c.batch("DELETE FROM marketing_automation_actions; DELETE FROM marketing_automation_runs; DELETE FROM marketing_automation_quota; DELETE FROM autonomous_decisions WHERE source='marketing_automation' AND id LIKE 'automation:auto-%'").unwrap();
}

fn exercise_marketing_worker<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
    use codetether_api::{json::{self,Object,Value},marketing::{Action,Executor,Failure,Step},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{conversation_runtime::Runtime,marketing_worker::Options,execution_claim::Error}};
    struct Identity(&'static str);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(mut o)=json::parse(r#"{"user_id":"marketing-worker-admin","tenant_id":"t1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)}}
    struct Fake(std::sync::Arc<std::sync::atomic::AtomicUsize>);
    impl Executor for Fake{fn execute(&mut self,step:&Step)->Result<Value,Failure>{self.0.fetch_add(1,std::sync::atomic::Ordering::SeqCst);if matches!(step.action,Action::AdSync{..}){Err(Failure::Unknown("timeout".into()))}else{Ok(Value::Object(Object::new()))}}}
    let mut local=Runtime{tenant_billing:None,billing_portal:None,execution_publisher:runtime.execution_publisher.clone(),loops:Default::default(),mcp:None,authentication:(),database:runtime.database.clone(),opa:runtime.opa.clone(),roles:runtime.roles.clone(),workers:runtime.workers.clone(),routing:runtime.routing.clone(),local_bearer:None,local_runtime:None};
    let calls=std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let options=||Options{interval:Duration::from_secs(3600),initial_delay:Duration::ZERO,max_videos:3};
    assert_eq!(local.start_marketing_worker(std::sync::Arc::new(Identity("viewer")),options(),Fake(calls.clone())),Err(Error::Forbidden));
    local.start_marketing_worker(std::sync::Arc::new(Identity("admin")),options(),Fake(calls.clone())).unwrap();
    let deadline=std::time::Instant::now()+Duration::from_secs(5);
    loop{let state=local.loops.marketing_status().unwrap().unwrap();if state.halted.is_some(){assert_eq!(state.halted,Some(Error::OutcomeUnknown));assert_eq!(state.cycles,1);assert!(state.last_run.is_some());break;}assert!(std::time::Instant::now()<deadline,"marketing worker did not halt");std::thread::sleep(Duration::from_millis(10));}
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),2);
    let request=codetether_api::http::Request{method:"GET".into(),target:codetether_api::postgres::marketing_status::PATH.into(),headers:vec![],trailers:vec![],body:vec![]};
    let now=codetether_api::timestamp::Timestamp::now_naive_utc().unwrap();
    let response=codetether_api::postgres::marketing_status::handle(&request,&Identity("admin"),codetether_api::postgres::loop_http::Services{database:&local.database,opa:&local.opa,roles:&local.roles},&local.loops,&now);
    assert_eq!(response.status,200);let Value::Object(status)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};assert_eq!(status.get("halted"),Some(&Value::Bool(true)));assert_eq!(status.get("enabled"),Some(&Value::Bool(true)));assert_eq!(status.get("max_videos_per_week"),Some(&Value::from(3u64)));assert_eq!(status.get("poll_interval_seconds"),Some(&Value::from(3600u64)));
    assert_eq!(local.loops.stop_marketing().unwrap().unwrap().halted,Some(Error::OutcomeUnknown));
    assert!(local.loops.marketing_status().unwrap().is_none());
    db.connect().batch("DELETE FROM marketing_automation_actions WHERE run_id IN (SELECT id FROM marketing_automation_runs WHERE actor_id='marketing-worker-admin'); DELETE FROM marketing_automation_runs WHERE actor_id='marketing-worker-admin'; DELETE FROM autonomous_decisions WHERE source='marketing_automation' AND user_id='marketing-worker-admin'; DELETE FROM marketing_automation_quota").unwrap();
}

fn exercise_marketing_rules<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{marketing_rules::{batch,Cursor},execution_claim::Error}};
    struct Identity(&'static str);
    impl IdentityVerifier for Identity {
        fn verify(&self)->Result<Object,AccessError>{
            let Value::Object(mut value)=json::parse(r#"{"user_id":"marketing-service","roles":[],"tenant_id":"t2","auth_source":"keycloak","scopes":[]}"#).unwrap() else {panic!()};
            value.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(value)
        }
    }
    let mut conn=db.connect();
    conn.batch(r#"INSERT INTO agent_rules(id,tenant_id,name,trigger_type,trigger_config,action,cooldown_seconds) VALUES
    ('marketing-owned','t1','Owned','event','{"event_type":"marketing.roas_low","filter":{"roas":1}}','{"codebase_id":"w1","prompt":"Inspect conversion"}',0),
    ('marketing-foreign','t2','Foreign','event','{"event_type":"marketing.roas_low"}','{"codebase_id":"w2","prompt":"Must not run"}',0),
    ('marketing-mismatch','t1','Wrong workspace','event','{"event_type":"marketing.roas_low"}','{"codebase_id":"w2","prompt":"Must not run"}',0);"#).unwrap();
    conn.query("INSERT INTO marketing_automation_runs(id,tenant_id,actor_id,started_at,status,result) VALUES ('marketing-rule-event','t1','marketing-service',$1::timestamptz,'completed','{\"low_roas_event\":{\"roas\":1.00,\"conversions\":10,\"spend_dollars\":50,\"campaigns_synced\":2}}')",&[Some(&now.isoformat())]).unwrap();
    let mut cursor=Cursor::default();
    assert!(matches!(batch(runtime,&Identity("viewer"),now,&mut cursor),Err(Error::Forbidden)));
    let report=batch(runtime,&Identity("admin"),now,&mut cursor).unwrap();
    assert_eq!(report.evaluated,1);assert_eq!(report.created,1);assert_eq!(report.failed,0);
    assert_eq!(batch(runtime,&Identity("admin"),now,&mut cursor).unwrap().created,0);
    assert_eq!(batch(runtime,&Identity("admin"),now,&mut cursor).unwrap().created,0);
    assert_eq!(conn.query("SELECT rule_id FROM rule_event_receipts WHERE event_id='marketing-rule-event'",&[]).unwrap().rows,vec![vec![Some("marketing-owned".into())]]);
    conn.batch("DELETE FROM autonomous_decisions WHERE task_id IN (SELECT id FROM tasks WHERE metadata->>'rule_id'='marketing-owned'); DELETE FROM tasks WHERE metadata->>'rule_id'='marketing-owned'; DELETE FROM agent_rule_runs WHERE rule_id='marketing-owned'; DELETE FROM rule_event_receipts WHERE event_id='marketing-rule-event'; DELETE FROM agent_rules WHERE id IN ('marketing-owned','marketing-foreign','marketing-mismatch'); DELETE FROM marketing_automation_runs WHERE id='marketing-rule-event'").unwrap();
}

fn exercise_marketing_loop<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{self,Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{marketing_loop::{ensure,Options,ID},loop_http::Services,execution_claim::Error}};
    struct Identity;
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(o)=json::parse(r#"{"user_id":"marketing-loop-admin","tenant_id":"t1","auth_source":"keycloak","roles":["admin"],"scopes":[]}"#).unwrap()else{panic!()};Ok(o)}}
    let services=||Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
    let options=Options{interval:86400,max_daily:2,cost_ceiling:200};
    assert_eq!(ensure(services(),&Identity,"w2",&options,now),Err(Error::Forbidden));
    let mut c=db.connect();
    c.batch("CREATE FUNCTION reject_marketing_bootstrap() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.source='marketing_loop' THEN RAISE EXCEPTION 'audit unavailable'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_marketing_bootstrap BEFORE INSERT ON autonomous_decisions FOR EACH ROW EXECUTE FUNCTION reject_marketing_bootstrap()").unwrap();
    assert!(ensure(services(),&Identity,"w1",&options,now).is_err());
    assert!(c.query("SELECT id FROM perpetual_loops WHERE id=$1",&[Some(ID)]).unwrap().rows.is_empty());
    c.batch("DROP TRIGGER reject_marketing_bootstrap ON autonomous_decisions; DROP FUNCTION reject_marketing_bootstrap()").unwrap();
    assert_eq!(ensure(services(),&Identity,"w1",&options,now),Ok(true));
    assert_eq!(ensure(services(),&Identity,"w1",&options,now),Ok(false));
    let row=c.query("SELECT tenant_id,workspace_id,persona_slug,iteration_interval_seconds::text,max_iterations_per_day::text,daily_cost_ceiling_cents::text,state->'kpis'->>'target_roas' FROM perpetual_loops WHERE id=$1",&[Some(ID)]).unwrap().rows.remove(0);
    assert_eq!(row,vec![Some("t1".into()),Some("w1".into()),Some("marketer".into()),Some("86400".into()),Some("2".into()),Some("200".into()),Some("3.0".into())]);
    for status in ["paused","budget_exhausted","stopped"]{
        c.query("UPDATE perpetual_loops SET status=$2 WHERE id=$1",&[Some(ID),Some(status)]).unwrap();
        assert_eq!(ensure(services(),&Identity,"w1",&options,now),Ok(false));
        assert_eq!(c.query("SELECT status FROM perpetual_loops WHERE id=$1",&[Some(ID)]).unwrap().rows[0][0].as_deref(),Some(status));
    }
    assert_eq!(c.query("SELECT count(*)::text FROM autonomous_decisions WHERE source='marketing_loop'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
    c.batch("DELETE FROM perpetual_loops WHERE id='loop-marketing-strategist'; DELETE FROM autonomous_decisions WHERE source='marketing_loop'").unwrap();
}


fn exercise_admin_directory<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
    use codetether_api::{json::{self,Object,Value},http::Request,policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{admin_directory::handle,loop_http::Services}};
    struct Identity(&'static str);
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
        let Value::Object(mut o)=json::parse(r#"{"user_id":"directory-admin","tenant_id":"t1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};
        o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)
    }}
    let mut c=db.connect();
    c.batch("INSERT INTO tenants(id,realm_name,plan,k8s_namespace) VALUES ('directory-a','directory-a','directory-test','directory-ns'),('directory-b','directory-b','directory-test',NULL);
        INSERT INTO users(id,email,password_hash,password_reset_token,tenant_id,status,tier_id,created_at) VALUES
        ('directory-1','directory1@example.invalid','SECRET_HASH','SECRET_RESET','directory-a','active','pro','2026-01-01'),
        ('directory-2','directory2@example.invalid','SECRET_HASH','SECRET_RESET','directory-a','active','pro','2026-01-02'),
        ('directory-3','directory3@example.invalid','SECRET_HASH','SECRET_RESET','directory-b','active','free','2026-01-03'),
        ('directory-4','directory4@example.invalid','SECRET_HASH','SECRET_RESET','directory-b','suspended','pro','2026-01-04')").unwrap();
    let call=|path:&str,role|handle(&Request{method:"GET".into(),target:path.into(),headers:vec![],trailers:vec![],body:vec![]},&Identity(role),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles});
    let response=call("/v1/admin/users?status=active&tier=pro&limit=1&offset=1","admin");
    assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
    let body=std::str::from_utf8(&response.body).unwrap();
    assert!(!body.contains("SECRET"));assert!(!body.contains("password"));assert!(!body.contains("verification_token"));
    let Value::Object(data)=json::parse(body).unwrap()else{panic!()};
    assert_eq!(data.get("total"),Some(&Value::from(2u64)));
    let Some(Value::Array(users))=data.get("users")else{panic!()};assert_eq!(users.len(),1);
    let Value::Object(user)=&users[0]else{panic!()};assert_eq!(user.get("id"),Some(&Value::String("directory-1".into())));
    for (filter,id) in [("true","directory-a"),("false","directory-b")]{
        let response=call(&format!("/v1/admin/tenants?plan=directory-test&has_k8s={filter}"),"admin");assert_eq!(response.status,200);
        let Value::Object(data)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
        let Some(Value::Array(tenants))=data.get("tenants")else{panic!()};assert_eq!(tenants.len(),1);
        let Value::Object(tenant)=&tenants[0]else{panic!()};assert_eq!(tenant.get("id"),Some(&Value::String(id.into())));assert_eq!(tenant.get("user_count"),Some(&Value::from(2u64)));
    }
    for path in ["/v1/admin/users","/v1/admin/tenants"]{assert_eq!(call(path,"viewer").status,403);}
    for query in ["limit=0","limit=501","offset=-1","limit=1&limit=2","unknown=x","status=%00"]{assert_eq!(call(&format!("/v1/admin/users?{query}"),"admin").status,422);}
    assert_eq!(call("/v1/admin/tenants?has_k8s=maybe","admin").status,422);
    c.batch("DELETE FROM users WHERE id LIKE 'directory-%'; DELETE FROM tenants WHERE id IN ('directory-a','directory-b')").unwrap();
}

fn exercise_admin_email<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
 use codetether_api::{json::{self,Object,Value},http::Request,policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{admin_email::handle,loop_http::Services}};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
  let Value::Object(mut o)=json::parse(r#"{"user_id":"email-admin","tenant_id":"t1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};
  o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)
 }}
 let call=|method:&str,path:&str,body:&str,role|handle(&Request{method:method.into(),target:path.into(),headers:vec![],trailers:vec![],body:body.as_bytes().to_vec()},&Identity(role),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles});
 let path="/v1/admin/tenants/t1/email-settings";
 let body=r#"{"api_key":"synthetic-email-secret","from_email":"sender@example.invalid","daily_limit":20}"#;
 assert_eq!(call("GET",path,"","admin").status,404);
 assert_eq!(call("POST",path,body,"viewer").status,403);
 assert_eq!(call("POST",path,body,"admin").status,503);
 let mut c=db.connect();
 assert!(c.query("SELECT tenant_id FROM tenant_email_settings WHERE tenant_id='t1'",&[]).unwrap().rows.is_empty());
 c.batch("ALTER DATABASE postgres SET app.encryption_key='synthetic-at-rest-key'").unwrap();
 let response=call("POST",path,body,"admin");assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
 let output=String::from_utf8(response.body).unwrap();assert!(!output.contains("synthetic-email-secret"));assert!(!output.contains("api_key"));
 assert_eq!(c.query("SELECT pgp_sym_decrypt(decode(api_key_encrypted,'base64'),'synthetic-at-rest-key') FROM tenant_email_settings WHERE tenant_id='t1'",&[]).unwrap().rows,vec![vec![Some("synthetic-email-secret".into())]]);
 c.batch("UPDATE tenant_email_settings SET emails_sent_today=5 WHERE tenant_id='t1';
 INSERT INTO outbound_emails(id,to_email,from_email,subject,status,tenant_id,created_at) VALUES
 ('email-stat-new','to@example.invalid','from@example.invalid','test','sent','t1',NOW()),
 ('email-stat-failed','to@example.invalid','from@example.invalid','test','failed','t1',NOW()-INTERVAL '2 days'),
 ('email-stat-old','to@example.invalid','from@example.invalid','test','sent','t1',NOW()-INTERVAL '40 days'),
 ('email-stat-foreign','to@example.invalid','from@example.invalid','test','sent','t2',NOW())").unwrap();
 let response=call("GET","/v1/admin/tenants/t1/email-stats?days=30","","admin");assert_eq!(response.status,200);
 let Value::Object(stats)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
 for (key,count) in [("total_sent",2),("total_failed",1),("sent_last_24h",1),("sent_last_7d",2),("sent_last_30d",2)]{assert_eq!(stats.get(key),Some(&Value::from(count as u64)));}
 let Some(Value::Number(percent))=stats.get("quota_usage_percent")else{panic!()};assert_eq!(percent.as_str().parse::<f64>().unwrap(),25.0);
 assert_eq!(call("POST",path,&body.replace("synthetic-email-secret","replacement-secret"),"admin").status,200);
 assert_eq!(c.query("SELECT emails_sent_today::text,pgp_sym_decrypt(decode(api_key_encrypted,'base64'),'synthetic-at-rest-key') FROM tenant_email_settings WHERE tenant_id='t1'",&[]).unwrap().rows,vec![vec![Some("5".into()),Some("replacement-secret".into())]]);
 for invalid in [r#"{"api_key":"x","from_email":"bad"}"#,r#"{"api_key":"x","from_email":"a@b","daily_limit":-1}"#,r#"{"api_key":"x","from_email":"a@b","unknown":true}"#]{assert_eq!(call("POST",path,invalid,"admin").status,422);}
 assert_eq!(call("GET","/v1/admin/tenants/t1/email-stats?days=0","","admin").status,422);
 assert_eq!(call("GET","/v1/admin/tenants/t2/email-settings","","admin").status,404);
 assert_eq!(call("POST","/v1/admin/tenants/missing/email-settings",body,"admin").status,404);
 c.batch("ALTER DATABASE postgres RESET app.encryption_key; DELETE FROM tenant_email_settings WHERE tenant_id='t1'; DELETE FROM outbound_emails WHERE id LIKE 'email-stat-%'").unwrap();
}

fn exercise_admin_metrics<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
 use codetether_api::{json::{self,Object,Value},http::Request,policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{admin_metrics::{snapshot,alerts,ALERTS},loop_http::Services,execution_claim::Error},timestamp::Timestamp};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
  let Value::Object(mut o)=json::parse(r#"{"user_id":"metrics-admin","tenant_id":"t1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};
  o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)
 }}
 let services=||Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
 let now=Timestamp::from_value(&Value::String("2100-01-15T12:00:00Z".into())).unwrap();
 assert_eq!(snapshot(&Identity("viewer"),services(),&now),Err(Error::Forbidden));
 let before=snapshot(&Identity("admin"),services(),&now).unwrap();
 let number=|data:&Object,group:&str,key:&str|->u64{let Some(Value::Object(o))=data.get(group)else{panic!()};let Some(Value::Number(n))=o.get(key)else{panic!()};n.as_str().parse().unwrap()};
 let mut c=db.connect();
 c.batch("INSERT INTO tenants(id,realm_name,plan,stripe_subscription_id,k8s_namespace,created_at) VALUES ('metrics-tenant','metrics-tenant','enterprise','sub_metrics','metrics-ns','2100-01-15');
 INSERT INTO users(id,email,password_hash,tenant_id,status,tier_id,stripe_subscription_status,created_at,updated_at) VALUES
 ('metrics-pro','metrics-pro@example.invalid','MUST_NOT_LEAK','metrics-tenant','active','pro','past_due','2100-01-15','2100-01-15'),
 ('metrics-free','metrics-free@example.invalid','MUST_NOT_LEAK',NULL,'active','free',NULL,'2100-01-13','2100-01-13'),
 ('metrics-agency','metrics-agency@example.invalid','MUST_NOT_LEAK','metrics-tenant','suspended','agency','canceled','2100-01-01','2100-01-14');
 INSERT INTO tasks(id,title,prompt,tenant_id,status,created_at,updated_at)
 SELECT 'metrics-failure-'||n,'Metric test','test','metrics-tenant','failed','2100-01-15T11:30:00Z','2100-01-15T11:30:00Z' FROM generate_series(1,11) n;").unwrap();
 let after=snapshot(&Identity("admin"),services(),&now).unwrap();
 for (group,key,delta) in [("users","total_users",3),("users","active_users",2),("users","suspended",1),("users","users_last_24h",1),("users","users_last_7d",2),("users","users_last_30d",3),("tenants","total_tenants",1),("tenants","tenants_with_k8s",1),("subscriptions","total_subscriptions",4),("subscriptions","active_subscriptions",3),("subscriptions","mrr_estimate",1791),("subscriptions","past_due",1),("subscriptions","canceled_last_30d",1)]{
  assert_eq!(number(&after,group,key),number(&before,group,key)+delta,"{group}.{key}");
 }
 let Some(Value::Array(signups))=after.get("recent_signups")else{panic!()};
 let Value::Object(first)=&signups[0]else{panic!()};assert_eq!(first.get("id"),Some(&Value::String("metrics-pro".into())));assert_eq!(first.get("name"),Some(&Value::String("Unknown".into())));assert_eq!(first.get("has_k8s"),Some(&Value::Bool(true)));
 assert_eq!(number(&after,"recent_tasks","failed"),11);
 let request=Request{method:"GET".into(),target:ALERTS.into(),headers:vec![],trailers:vec![],body:vec![]};
 let response=alerts(&request,&Identity("admin"),services(),&now);assert_eq!(response.status,200);
 let text=std::str::from_utf8(&response.body).unwrap();assert!(text.contains("11 tasks failed in the last hour"));assert!(text.contains("past due subscriptions"));assert!(text.contains("without tenant assignment"));assert!(!text.contains("MUST_NOT_LEAK"));
 assert_eq!(alerts(&request,&Identity("viewer"),services(),&now).status,403);
 c.batch("DELETE FROM tasks WHERE id='metrics-failure-11'").unwrap();
 let response=alerts(&request,&Identity("admin"),services(),&now);assert_eq!(response.status,200);assert!(!String::from_utf8(response.body).unwrap().contains("tasks failed in the last hour"));
 let mut bad=request;bad.target.push_str("?unexpected=true");assert_eq!(alerts(&bad,&Identity("admin"),services(),&now).status,422);
 c.batch("DELETE FROM tasks WHERE id LIKE 'metrics-failure-%'; DELETE FROM users WHERE id IN ('metrics-pro','metrics-free','metrics-agency'); DELETE FROM tenants WHERE id='metrics-tenant'").unwrap();
}

fn exercise_admin_health<A>(runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
 use codetether_api::{json::{self,Object,Value},http::Request,policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{admin_health::{handle,snapshot,Config,PATH},loop_http::Services,usage::Endpoint}};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
  let Value::Object(mut o)=json::parse(r#"{"user_id":"health-admin","tenant_id":"t1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};
  o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)
 }}
 let services=||Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
 let config=Config::default();
 let mut request=Request{method:"GET".into(),target:PATH.into(),headers:vec![],trailers:vec![],body:vec![]};
 let response=handle(&request,&Identity("admin"),services(),&config);assert_eq!(response.status,200);
 let Value::Object(data)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
 for (key,value) in [("database","healthy"),("keycloak","not_configured"),("stripe","not_configured"),("kubernetes","disabled"),("redis","disabled")]{
  assert_eq!(data.get(key),Some(&Value::String(value.into())));
 }
 assert_eq!(handle(&request,&Identity("viewer"),services(),&config).status,403);
 request.method="POST".into();assert_eq!(handle(&request,&Identity("admin"),services(),&config).status,405);
 request.method="GET".into();request.target.push_str("?unexpected=1");assert_eq!(handle(&request,&Identity("admin"),services(),&config).status,422);
 let mut missing=runtime.database.clone();missing.endpoint=Endpoint::Unix("/nonexistent/codetether-test-health".into());
 let data=snapshot(&Identity("admin"),Services{database:&missing,opa:&runtime.opa,roles:&runtime.roles},&config).unwrap();
 assert_eq!(data.get("database"),Some(&Value::String("down".into())));
}

fn exercise_admin_dashboard<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
 use codetether_api::{json::{self,Object,Value},http::{Request,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{admin_dashboard::{handle,DASHBOARD,INSTANCES},admin_health::Config,loop_http::Services}};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
  let Value::Object(mut o)=json::parse(r#"{"user_id":"dashboard-admin","tenant_id":"t1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};
  o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)
 }}
 let services=||Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
 let request=|path:&str|Request{method:"GET".into(),target:path.into(),headers:vec![],trailers:vec![],body:vec![]};
 let response=handle(&request(DASHBOARD),&Identity("admin"),services(),now,&Config::default());assert_eq!(response.status,200);
 let Value::Object(data)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
 for key in ["generated_at","users","tenants","subscriptions","alerts","recent_signups","recent_tasks","k8s_cluster","system_health"]{assert!(data.contains_key(key),"{key}");}
 assert_eq!(data.get("k8s_cluster"),Some(&Value::Null));
 assert_eq!(handle(&request(DASHBOARD),&Identity("viewer"),services(),now,&Config::default()).status,403);
 let response=handle(&request(INSTANCES),&Identity("admin"),services(),now,&Config::default());assert_eq!(response.status,200);assert!(String::from_utf8(response.body).unwrap().contains(r#""available":false"#));
 let mut c=db.connect();
 c.batch("INSERT INTO tenants(id,realm_name,k8s_namespace) VALUES ('dashboard-tenant','dashboard-tenant','dashboard-test');
 INSERT INTO users(id,email,password_hash,tenant_id) VALUES ('dashboard-u1','dash1@example.invalid','SECRET','dashboard-tenant'),('dashboard-u2','dash2@example.invalid','SECRET','dashboard-tenant')").unwrap();
 let namespaces:Vec<String>=c.query("SELECT k8s_namespace FROM tenants WHERE k8s_namespace IS NOT NULL ORDER BY id",&[]).unwrap().rows.into_iter().map(|r|r[0].clone().unwrap()).collect();
 let count=namespaces.len();
 for path in [DASHBOARD,INSTANCES]{
  let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
  let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
  let names=namespaces.clone();
  let server=std::thread::spawn(move||{
   let mut responses=Vec::new();
   for ns in names{
    responses.push((format!("/api/v1/namespaces/{ns}"),format!(r#"{{"metadata":{{"name":"{ns}"}}}}"#)));
    responses.push((format!("/api/v1/namespaces/{ns}/pods?limit=500"),format!(r#"{{"kind":"PodList","metadata":{{"resourceVersion":"5"}},"items":[{{"metadata":{{"namespace":"{ns}","uid":"pod-a"}},"status":{{"conditions":[{{"type":"Ready","status":"True"}}]}}}},{{"metadata":{{"namespace":"{ns}","uid":"pod-b"}},"status":{{"phase":"Pending"}}}}]}}"#)));
   }
   if path==DASHBOARD{responses.push(("/version".into(),r#"{"gitVersion":"v1.36.0"}"#.into()));}
   for (expected,body) in responses{
    let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut bytes=Vec::new();while !bytes.ends_with(b"\r\n\r\n"){let mut b=[0];socket.read_exact(&mut b).unwrap();bytes.push(b[0]);}
    assert!(String::from_utf8(bytes).unwrap().starts_with(&format!("GET {expected} HTTP/1.1")));
    write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
   }
  });
  let config=Config{kubernetes:Some(client),..Config::default()};
  let response=handle(&request(path),&Identity("admin"),services(),now,&config);assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));server.join().unwrap();
  let Value::Object(data)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
  let (summary,items)=if path==DASHBOARD{
   let Some(Value::Object(cluster))=data.get("k8s_cluster")else{panic!()};
   assert_eq!(cluster.get("total_namespaces"),Some(&Value::from(count as u64)));
   (cluster,cluster.get("instances").unwrap())
  }else{let Some(Value::Object(summary))=data.get("summary")else{panic!()};assert_eq!(summary.get("total"),Some(&Value::from(count as u64)));(summary,data.get("instances").unwrap())};
  assert_eq!(summary.get("total_pods"),Some(&Value::from((count*2) as u64)));assert_eq!(summary.get("healthy_pods"),Some(&Value::from(count as u64)));
  let Value::Array(items)=items else{panic!()};assert_eq!(items.len(),count);
  let owned:Vec<_>=items.iter().filter(|v|matches!(v,Value::Object(o) if o.get("tenant_id")==Some(&Value::String("dashboard-tenant".into())))).collect();assert_eq!(owned.len(),1);
 }
 c.batch("DELETE FROM users WHERE id IN ('dashboard-u1','dashboard-u2'); DELETE FROM tenants WHERE id='dashboard-tenant'").unwrap();
}

fn exercise_admin_instance_control<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
 use codetether_api::{json::{self,Object,Value},http::{Request,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{admin_instance_control::handle,loop_http::Services}};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
  let Value::Object(mut o)=json::parse(r#"{"user_id":"instance-admin","tenant_id":"t1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};
  o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)
 }}
 let services=||Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
 let mut c=db.connect();c.batch("INSERT INTO tenants(id,realm_name,k8s_namespace) VALUES ('control-tenant','control-tenant','control-test')").unwrap();
 let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
 listener.set_nonblocking(true).unwrap();
 let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
 let call=|suffix:&str,key:&str,role|handle(&Request{method:"POST".into(),target:format!("/v1/admin/instances/control-test/{suffix}"),headers:vec![codetether_api::http::Header{name:"idempotency-key".into(),value:key.as_bytes().to_vec()}],trailers:vec![],body:vec![]},&Identity(role),services(),&client);
 assert_eq!(call("scale?tier=agency","control-denied","viewer").status,403);
 assert_eq!(call("scale?tier=invalid","control-invalid","admin").status,422);
 std::thread::scope(|scope|{
  let server=scope.spawn(||{
   let mut c=db.connect();
   for step in 0..8{
    let deadline=Instant::now()+Duration::from_secs(10);
    let (mut socket,_)=loop{match listener.accept(){Ok(s)=>break s,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{assert!(Instant::now()<deadline,"missing Kubernetes request");std::thread::sleep(Duration::from_millis(5));},Err(e)=>panic!("{e}")}};socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let request=codetether_api::http::read_request(&mut std::io::BufReader::new(&socket)).unwrap();
    let running=c.query("SELECT count(*)::text FROM admin_instance_operations WHERE namespace='control-test' AND status='running'",&[]).unwrap();
    assert_eq!(running.rows,vec![vec![Some("1".into())]]);
    if step%2==0{
     assert_eq!(request.method,"GET");
     assert_eq!(request.target,"/apis/apps/v1/namespaces/control-test/deployments?limit=100");
     let body=json::parse(r#"{"kind":"DeploymentList","apiVersion":"apps/v1","metadata":{},"items":[{"metadata":{"name":"api","namespace":"control-test","uid":"uid-api","resourceVersion":"7"},"spec":{"replicas":1,"template":{"spec":{"containers":[{"name":"a2a-server"}]}}}}]}"#).unwrap();
     codetether_api::http::write_response(&mut socket,&codetether_api::http::Response::json(200,&body),false).unwrap();
    }else{
     assert_eq!(request.method,"PATCH");
     let Value::Object(mut patch)=json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()else{panic!()};
     let Some(Value::Object(spec))=patch.get("spec")else{panic!()};
     assert_eq!(spec.get("replicas"),Some(&Value::from(match step{1=>2,3=>0,_=>1} as u64)));
     patch.insert("metadata".into(),json::parse(r#"{"name":"api","namespace":"control-test","uid":"uid-api","resourceVersion":"8"}"#).unwrap());
     codetether_api::http::write_response(&mut socket,&codetether_api::http::Response::json(if step==7{500}else{200},&Value::Object(patch)),false).unwrap();
    }
   }
  });
  for (suffix,key) in [("scale?tier=agency","control-scale"),("suspend","control-suspend"),("resume","control-resume")]{
   let response=call(suffix,key,"admin");assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
   let cached=call(suffix,key,"admin");assert_eq!(cached.status,200);assert_eq!(json::parse(std::str::from_utf8(&cached.body).unwrap()).unwrap(),json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap());
  }
  assert_eq!(call("scale?tier=free","control-unknown","admin").status,503);
  server.join().unwrap();
 });
 assert_eq!(call("scale?tier=free","control-unknown","admin").status,409);
 assert_eq!(call("resume","control-new-key","admin").status,409);
 assert_eq!(call("resume","control-scale","admin").status,409);
 assert_eq!(c.query("SELECT status FROM admin_instance_operations WHERE id='control-unknown'",&[]).unwrap().rows,vec![vec![Some("unknown".into())]]);
 c.batch("DELETE FROM admin_instance_operations WHERE namespace='control-test'; DELETE FROM tenants WHERE id='control-tenant'").unwrap();
}

fn exercise_admin_instance_delete<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
 use codetether_api::{json::{self,Object,Value},http::{Request,Header,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{admin_instance_control::handle,loop_http::Services}};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
  let Value::Object(mut o)=json::parse(r#"{"user_id":"delete-admin","tenant_id":"t1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};
  o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)
 }}
 let services=||Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
 let mut c=db.connect();
 for mode in ["accepted","mismatch","absent","proxy404"]{
  let ns=format!("delete-{mode}");let key=format!("operation-{ns}");
  c.query("INSERT INTO tenants(id,realm_name,k8s_namespace,k8s_external_url,k8s_internal_url) VALUES($1::text,$1::text,$1::text,'https://external','http://internal')",&[Some(&ns)]).unwrap();
  let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();
  let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
  let request=|key:&str|Request{method:"DELETE".into(),target:format!("/v1/admin/instances/{ns}"),headers:vec![Header{name:"idempotency-key".into(),value:key.as_bytes().to_vec()}],trailers:vec![],body:vec![]};
  assert_eq!(handle(&request(&key),&Identity("viewer"),services(),&client).status,403);
  std::thread::scope(|scope|{
   let server=scope.spawn(||{
    for step in 0..if matches!(mode,"absent"|"proxy404"){1}else{2}{
     let deadline=Instant::now()+Duration::from_secs(10);
     let (mut socket,_)=loop{match listener.accept(){Ok(s)=>break s,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{assert!(Instant::now()<deadline,"missing delete request");std::thread::sleep(Duration::from_millis(5));},Err(e)=>panic!("{e}")}};
     socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
     let req=codetether_api::http::read_request(&mut std::io::BufReader::new(&socket)).unwrap();
     assert_eq!(req.target,format!("/api/v1/namespaces/{ns}"));
     let (status,body)=if step==0{
      assert_eq!(req.method,"GET");
      if mode=="absent"{(404,format!(r#"{{"kind":"Status","reason":"NotFound","details":{{"name":"{ns}","kind":"namespaces"}}}}"#))}
      else if mode=="proxy404"{(404,r#"{"message":"route not found"}"#.into())}
      else{(200,format!(r#"{{"kind":"Namespace","apiVersion":"v1","metadata":{{"name":"{ns}","uid":"original-uid"}}}}"#))}
     }else{
      assert_eq!(req.method,"DELETE");
      let body=json::parse(std::str::from_utf8(&req.body).unwrap()).unwrap();
      assert_eq!(body,json::parse(r#"{"apiVersion":"v1","kind":"DeleteOptions","propagationPolicy":"Foreground","preconditions":{"uid":"original-uid"}}"#).unwrap());
      let mut check=db.connect();
      assert_eq!(check.query("SELECT namespace_uid,status FROM admin_instance_operations WHERE id=$1",&[Some(&key)]).unwrap().rows,vec![vec![Some("original-uid".into()),Some("running".into())]]);
      (202,format!(r#"{{"kind":"Namespace","metadata":{{"name":"{ns}","uid":"{}","deletionTimestamp":"2026-11-23T00:00:00Z"}}}}"#,if mode=="mismatch"{"replacement-uid"}else{"original-uid"}))
     };
     let body=json::parse(&body).unwrap();codetether_api::http::write_response(&mut socket,&codetether_api::http::Response::json(status,&body),false).unwrap();
    }
   });
   let response=handle(&request(&key),&Identity("admin"),services(),&client);
   server.join().unwrap();
   assert_eq!(response.status,if matches!(mode,"accepted"|"absent"){200}else{503},"{mode}: {}",String::from_utf8_lossy(&response.body));
  });
  let row=c.query("SELECT k8s_namespace,k8s_external_url,k8s_internal_url FROM tenants WHERE id=$1",&[Some(&ns)]).unwrap().rows.remove(0);
  if matches!(mode,"accepted"|"absent"){
   assert_eq!(row,vec![None,None,None]);
   assert_eq!(handle(&request(&key),&Identity("admin"),services(),&client).status,200);
  }else{
   assert_eq!(row[0],Some(ns.clone()));assert!(row[1].is_some());assert!(row[2].is_some());
   assert_eq!(handle(&request(&format!("{key}-retry")),&Identity("admin"),services(),&client).status,409);
  }
  c.query("DELETE FROM admin_instance_operations WHERE id=$1",&[Some(&key)]).unwrap();
  c.query("DELETE FROM tenants WHERE id=$1",&[Some(&ns)]).unwrap();
 }
}

fn exercise_admin_policy<A>(runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
 use codetether_api::{json::{self,Object,Value},http::Request,policy::{access::IdentityVerifier,input::RoleConfig},protocol::rpc::tasks::AccessError,postgres::{admin_policy::{handle,CATALOG},loop_http::Services}};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
  let Value::Object(mut o)=json::parse(r#"{"user_id":"policy-admin","tenant_id":"t1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};
  o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)
 }}
 let services=||Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
 let dir=directory("policy-editor");let path=dir.join("data.json");
 fs::copy(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies/data.json"),&path).unwrap();
 let call=|method:&str,target:&str,body:&str,role|handle(&Request{method:method.into(),target:target.into(),headers:vec![],trailers:vec![],body:body.as_bytes().to_vec()},&Identity(role),services(),&path);
 let before=fs::read(&path).unwrap();
 assert_eq!(call("GET",CATALOG,"","viewer").status,403);
 assert_eq!(call("PUT","/v1/admin/policy/roles/rust-auditor",r#"{"permissions":["tasks:read"]}"#,"operator").status,403);
 assert_eq!(fs::read(&path).unwrap(),before);
 let response=call("GET",CATALOG,"","admin");assert_eq!(response.status,200);
 let Value::Object(data)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};
 for key in ["roles","permissions","permissions_by_resource","metadata"]{assert!(data.contains_key(key));}
 let Some(Value::Object(meta))=data.get("metadata")else{panic!()};assert_eq!(meta.get("reload_required"),Some(&Value::Bool(true)));
 assert_eq!(call("PUT","/v1/admin/policy/roles/rust-auditor",r#"{"description":"Audit","permissions":["tasks:read","tasks:read"]}"#,"admin").status,200);
 let loaded=RoleConfig::load(&path,"editor".into(),"editor".into()).unwrap();assert!(loaded.known_roles.contains("rust-auditor"));
 let updated=fs::read(&path).unwrap();
 assert_eq!(call("PUT","/v1/admin/policy/roles/rust-auditor",r#"{"inherits":"rust-auditor"}"#,"admin").status,422);
 assert_eq!(fs::read(&path).unwrap(),updated);
 let response=call("GET",CATALOG,"","admin");assert_eq!(response.status,200);assert!(String::from_utf8(response.body).unwrap().contains("rust-auditor"));
 fs::remove_dir_all(dir).unwrap();
}

fn exercise_admin_rbac<A>(runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
 use codetether_api::{json::{self,Object,Value},http::{Request,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{admin_rbac::{handle,ROLES},loop_http::Services}};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
  let Value::Object(mut o)=json::parse(r#"{"user_id":"rbac-admin","tenant_id":"t1","realm_name":"r1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};
  o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)
 }}
 let services=||Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
 let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();
 let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
 let policy=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies/data.json");
 let call=|target:&str,role|handle(&Request{method:"GET".into(),target:target.into(),headers:vec![],trailers:vec![],body:vec![]},&Identity(role),services(),&client,"r2",&policy);
 assert_eq!(call(ROLES,"viewer").status,403);
 assert_eq!(call("/v1/admin/rbac/roles?realm_name=r1&realm_name=r2","admin").status,422);
 assert_eq!(call("/v1/admin/rbac/roles?realm_name=..","admin").status,422);
 std::thread::scope(|scope|{
  let server=scope.spawn(||{
   for realm in ["r1","r2","unmapped","r1","r1"]{
    let deadline=Instant::now()+Duration::from_secs(10);
    let (mut socket,_)=loop{match listener.accept(){Ok(s)=>break s,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(5));},Err(e)=>panic!("{e}")}};
    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let request=codetether_api::http::read_request(&mut std::io::BufReader::new(&socket)).unwrap();
    assert_eq!(request.target,format!("/admin/realms/{realm}/roles?first=0&max=200&briefRepresentation=true"));
    let body=json::parse(r#"[{"id":"id-admin","name":"admin","clientRole":false,"attributes":{"private":"do-not-return"}},{"id":"id-extra","name":"realm-extra","clientRole":false}]"#).unwrap();
    codetether_api::http::write_response(&mut socket,&codetether_api::http::Response::json(200,&body),false).unwrap();
   }
  });
  for (target,realm,tenant) in [(ROLES,"r1",Some("t1")),("/v1/admin/rbac/roles?realm_name=r2","r2",Some("t2")),("/v1/admin/rbac/roles?realm_name=unmapped","unmapped",None)]{
   let response=call(target,"admin");assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
   let source=std::str::from_utf8(&response.body).unwrap();assert!(!source.contains("do-not-return"));
   let Value::Object(data)=json::parse(source).unwrap()else{panic!()};
   assert_eq!(data.get("realm_name"),Some(&Value::String(realm.into())));
   assert_eq!(data.get("keycloak_roles"),Some(&json::parse(r#"["admin","realm-extra"]"#).unwrap()));
   let Some(Value::Array(missing))=data.get("missing_in_keycloak")else{panic!()};assert!(missing.contains(&Value::String("viewer".into())));assert!(!missing.contains(&Value::String("admin".into())));
   let Some(Value::Object(meta))=data.get("metadata")else{panic!()};assert_eq!(meta.get("tenant_id"),Some(&tenant.map(|s|Value::String(s.into())).unwrap_or(Value::Null)));assert_eq!(meta.get("postgres_sync_enabled"),Some(&Value::Bool(tenant.is_some())));
  }
  let dir=directory("role-sync");let path=dir.join("data.json");
  fs::write(&path,r#"{"roles":{"admin":{"permissions":["admin:access"]}}}"#).unwrap();
  let request=Request{method:"POST".into(),target:"/v1/admin/rbac/roles/sync".into(),headers:vec![],trailers:vec![],body:vec![]};
  assert_eq!(handle(&request,&Identity("viewer"),services(),&client,"r2",&path).status,403);
  for _ in 0..2 {
   let response=handle(&request,&Identity("admin"),services(),&client,"r2",&path);
   assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
   assert_eq!(json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),json::parse(r#"{"realm_name":"r1","created":[],"existing":["admin"],"failed":{}}"#).unwrap());
  }
  fs::remove_dir_all(dir).unwrap();
  server.join().unwrap();
 });
}

fn exercise_admin_rbac_users<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
 use codetether_api::{json::{self,Object,Value},http::{Request,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{admin_rbac_users::{handle,USERS},loop_http::Services}};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
  let Value::Object(mut o)=json::parse(r#"{"user_id":"users-admin","tenant_id":"t1","realm_name":"r1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};
  o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)
 }}
 let services=||Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
 let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();
 let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
 let policy=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies/data.json");
 let call=|target:&str,role|handle(&Request{method:"GET".into(),target:target.into(),headers:vec![],trailers:vec![],body:vec![]},&Identity(role),services(),&client,"r2",&policy);
 assert_eq!(call(USERS,"viewer").status,403);
 assert_eq!(call(&format!("{USERS}?limit=201"),"admin").status,422);
 assert_eq!(call(&format!("{USERS}?search=x&search=y"),"admin").status,422);
 std::thread::scope(|scope|{
  let server=scope.spawn(||{
   for step in 0..6{
    let deadline=Instant::now()+Duration::from_secs(10);
    let (mut socket,_)=loop{match listener.accept(){Ok(s)=>break s,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(5));},Err(e)=>panic!("{e}")}};
    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let request=codetether_api::http::read_request(&mut std::io::BufReader::new(&socket)).unwrap();
    let body=if step%2==0{
     assert_eq!(request.target,"/admin/realms/r1/users?first=2&max=5&search=a%2Bb");
     r#"[{"id":"native-rbac-user","email":"example@test.invalid","username":"example","firstName":"Example","lastName":"User","enabled":true,"emailVerified":true,"attributes":{"secret":"never-return"}}]"#
    }else{
     assert_eq!(request.target,"/admin/realms/r1/users/native-rbac-user/role-mappings/realm");
     r#"[{"id":"role-viewer","name":"viewer","clientRole":false},{"id":"role-extra","name":"realm-extra","clientRole":false}]"#
    };
    codetether_api::http::write_response(&mut socket,&codetether_api::http::Response::json(if step==5{500}else{200},&json::parse(body).unwrap()),false).unwrap();
   }
  });
  for synced in [false,true]{
   let response=call(&format!("{USERS}?limit=5&offset=2&search=a%2Bb"),"admin");assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
   let source=std::str::from_utf8(&response.body).unwrap();assert!(!source.contains("never-return"));
   let Value::Object(data)=json::parse(source).unwrap()else{panic!()};
   let Some(Value::Array(users))=data.get("users")else{panic!()};let Value::Object(user)=&users[0]else{panic!()};
   assert_eq!(user.get("db_synced"),Some(&Value::Bool(synced)));
   assert_eq!(user.get("name"),Some(&Value::String("Example User".into())));
   assert_eq!(user.get("opa_roles"),Some(&json::parse(r#"["viewer"]"#).unwrap()));
  }
  assert_eq!(call(&format!("{USERS}?limit=5&offset=2&search=a%2Bb"),"admin").status,503);
  server.join().unwrap();
 });
 let mut c=db.connect();
 assert_eq!(c.query("SELECT roles::text FROM rbac_user_roles WHERE tenant_id='t1' AND user_id='native-rbac-user'",&[]).unwrap().rows,vec![vec![Some("{viewer}".into())]]);
 c.batch("DELETE FROM rbac_user_roles WHERE tenant_id='t1' AND user_id='native-rbac-user'").unwrap();
}

fn exercise_admin_role_assignment<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
 use codetether_api::{json::{self,Object,Value},http::{Request,Header,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{admin_role_assignment::handle,loop_http::Services}};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{
  let Value::Object(mut o)=json::parse(r#"{"user_id":"role-admin","tenant_id":"t1","realm_name":"r1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};
  o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)
 }}
 let services=||Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles};
 let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();
 let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
 let policy=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies/data.json");
 let call=|target:&str,key:&str,body:&str,role|handle(&Request{method:"PUT".into(),target:format!("/v1/admin/rbac/users/{target}/roles"),headers:vec![Header{name:"idempotency-key".into(),value:key.as_bytes().to_vec()}],trailers:vec![],body:body.as_bytes().to_vec()},&Identity(role),services(),&client,"r2",&policy);
 let body=r#"{"roles":["viewer"],"sync_missing_roles":false}"#;
 assert_eq!(call("assigned-user","role-denied",body,"viewer").status,403);
 assert_eq!(call("assigned-user","role-invalid",r#"{"roles":["not-a-role"]}"#,"admin").status,422);
 std::thread::scope(|scope|{
  let server=scope.spawn(||{
   let mut c=db.connect();
   for user in ["assigned-user","uncertain-user"]{for step in (if user=="assigned-user"{-1}else{0})..5{
    let deadline=Instant::now()+Duration::from_secs(10);
    let (mut socket,_)=loop{match listener.accept(){Ok(s)=>break s,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(5));},Err(e)=>panic!("{e}")}};
    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let request=codetether_api::http::read_request(&mut std::io::BufReader::new(&socket)).unwrap();
    assert_eq!(c.query("SELECT status FROM admin_role_operations WHERE user_id=$1",&[Some(user)]).unwrap().rows,vec![vec![Some("running".into())]]);
    if step == -1 {
     assert_eq!(request.target,"/admin/realms/r1/roles?first=0&max=200&briefRepresentation=true");
     let Value::Object(catalog)=codetether_api::policy::editor::catalog(&policy).unwrap()else{panic!()};
     let Some(Value::Object(roles))=catalog.get("roles")else{panic!()};
     let roles=roles.keys().map(|name|Value::Object(Object::from([("name".into(),Value::String(name.clone())),("id".into(),Value::String(format!("id-{name}"))),("clientRole".into(),Value::Bool(false))]))).collect();
     codetether_api::http::write_response(&mut socket,&codetether_api::http::Response::json(200,&Value::Array(roles)),false).unwrap();
     continue;
    }
    let response=match step{
     1=>{assert_eq!(request.target,"/admin/realms/r1/roles/viewer");r#"{"name":"viewer","id":"viewer-id","clientRole":false}"#},
     3=>{assert_eq!(request.method,"POST");assert_eq!(json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap(),json::parse(r#"[{"name":"viewer","id":"viewer-id"}]"#).unwrap());"{}"},
     4 if user=="assigned-user"=>r#"[{"name":"viewer","id":"viewer-id","clientRole":false}]"#,
     _=>"[]"
    };
    if step!=1{assert_eq!(request.target,format!("/admin/realms/r1/users/{user}/role-mappings/realm"));}
    codetether_api::http::write_response(&mut socket,&codetether_api::http::Response::json(if step==3{500}else{200},&json::parse(response).unwrap()),false).unwrap();
   }}
  });
  let response=call("assigned-user","role-assigned",r#"{"roles":["viewer"]}"#,"admin");assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
  let replay=call("assigned-user","role-assigned",r#"{"roles":["viewer"]}"#,"admin");assert_eq!(replay.status,200);assert_eq!(json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap(),json::parse(std::str::from_utf8(&replay.body).unwrap()).unwrap());
  assert_eq!(call("assigned-user","role-assigned",r#"{"roles":[],"sync_missing_roles":false}"#,"admin").status,409);
  assert_eq!(call("uncertain-user","role-uncertain",body,"admin").status,503);
  server.join().unwrap();
 });
 assert_eq!(call("uncertain-user","role-new",body,"admin").status,409);
 let mut c=db.connect();
 assert_eq!(c.query("SELECT roles::text FROM rbac_user_roles WHERE tenant_id='t1' AND user_id='assigned-user'",&[]).unwrap().rows,vec![vec![Some("{viewer}".into())]]);
 assert_eq!(c.query("SELECT status FROM admin_role_operations WHERE id='role-uncertain'",&[]).unwrap().rows,vec![vec![Some("unknown".into())]]);
 assert!(c.query("SELECT user_id FROM rbac_user_roles WHERE user_id='uncertain-user'",&[]).unwrap().rows.is_empty());
 c.batch("DELETE FROM admin_role_operations WHERE actor_id='role-admin'; DELETE FROM rbac_user_roles WHERE user_id='assigned-user'").unwrap();
}

fn exercise_agent_identity_binding<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
 use codetether_api::{agent_identity::Request,json::{self,Value},postgres::{agent_identity_binding::save,execution_claim::Error}};
 let mut c=db.connect();c.batch("INSERT INTO tenants(id,realm_name) VALUES('binding-tenant','binding-realm')").unwrap();
 let catalog=json::parse(r#"{"roles":{"viewer":{"permissions":["task:read"]}}}"#).unwrap();
 let request=Request{provisioning_id:"native-binding-1".into(),persona_id:"manager".into(),display_name:"Manager".into(),realm_name:"binding-realm".into(),realm_roles:vec!["viewer".into()],groups:vec!["engineering".into()]};
 let w=request.workload("a2a-server","codetether.run").unwrap();let receipt=request.receipt(&w,"native-binding-subject",&catalog).unwrap();
 let first=save(&runtime.database,&receipt).unwrap();assert_eq!(first.get("tenant_id"),Some(&Value::String("binding-tenant".into())));
 assert_eq!(save(&runtime.database,&receipt).unwrap(),first);
 let config=&runtime.database;
 std::thread::scope(|scope|{let a=scope.spawn(||save(config,&receipt));let b=scope.spawn(||save(config,&receipt));assert_eq!(a.join().unwrap().unwrap(),first);assert_eq!(b.join().unwrap().unwrap(),first);});
 let Value::Object(mut changed)=receipt.clone()else{panic!()};changed.insert("persona_id".into(),Value::String("other".into()));assert_eq!(save(&runtime.database,&Value::Object(changed)),Err(Error::Conflict));
 let second=Request{provisioning_id:"native-binding-2".into(),..request};let other_w=second.workload("a2a-server","codetether.run").unwrap();
 // Same SPIFFE ID with a different provisioning key, then same subject with a different SPIFFE ID.
 assert_eq!(save(&runtime.database,&second.receipt(&w,"other-subject",&catalog).unwrap()),Err(Error::Conflict));
 assert_eq!(save(&runtime.database,&second.receipt(&other_w,"native-binding-subject",&catalog).unwrap()),Err(Error::Conflict));
 let Value::Object(mut forged)=receipt.clone()else{panic!()};forged.insert("provenance_id".into(),Value::String("ctprov_forged".into()));assert_eq!(save(&runtime.database,&Value::Object(forged)),Err(Error::Invalid));
 c.batch("UPDATE tenants SET realm_name='binding-moved' WHERE id='binding-tenant'").unwrap();assert_eq!(save(&runtime.database,&receipt),Err(Error::Conflict));
 assert_eq!(c.query("SELECT count(*)::text FROM agent_identity_bindings WHERE provisioning_id LIKE 'native-binding-%'",&[]).unwrap().rows,vec![vec![Some("1".into())]]);
 c.batch("DELETE FROM agent_identity_bindings WHERE provisioning_id='native-binding-1'; DELETE FROM tenants WHERE id='binding-tenant'").unwrap();
 let absent=save(&runtime.database,&receipt).unwrap();assert_eq!(absent.get("tenant_id"),Some(&Value::Null));
 c.batch("DELETE FROM agent_identity_bindings WHERE provisioning_id='native-binding-1'").unwrap();
}

fn exercise_agent_identity_operation<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
 use codetether_api::{json::{self,Value},postgres::{agent_identity_operation::{self as operation,Claim,Phase},execution_claim::Error}};
 let config=&runtime.database;
 let intent=json::parse(r#"{"request":{"persona_id":"manager"},"policy":{"roles":{"viewer":{}}},"namespace":"a2a-server"}"#).unwrap();
 let spiffe="spiffe://codetether.run/ns/a2a-server/sa/native-operation";
 let mut c=db.connect();
 // Concurrent first attempts: one owns the operation and the other must stop.
 std::thread::scope(|scope|{
  let a=scope.spawn(||operation::begin(config,"actor","native-identity-operation",spiffe,&intent));
  let b=scope.spawn(||operation::begin(config,"actor","native-identity-operation",spiffe,&intent));
  let outcomes=[a.join().unwrap(),b.join().unwrap()];assert_eq!(outcomes.iter().filter(|o|**o==Ok(Claim::New)).count(),1);assert_eq!(outcomes.iter().filter(|o|**o==Err(Error::Conflict)).count(),1);
 });
 let artifact=json::parse(r#"{"uid":"verified-uid"}"#).unwrap();
 assert_eq!(operation::finish(config,"native-identity-operation",&artifact),Err(Error::Conflict));
 assert_eq!(operation::checkpoint(config,"native-identity-operation",Phase::Admitted,Phase::Bound,&artifact),Err(Error::Invalid));
 for (from,to) in [(Phase::Admitted,Phase::Workload),(Phase::Workload,Phase::Keycloak),(Phase::Keycloak,Phase::Bound),(Phase::Bound,Phase::Publishing),(Phase::Publishing,Phase::Published)]{
  operation::checkpoint(config,"native-identity-operation",from,to,&artifact).unwrap();
  assert_eq!(operation::checkpoint(config,"native-identity-operation",from,to,&artifact),Err(Error::Conflict));
 }
 let state=c.query("SELECT state::text FROM agent_identity_operations WHERE provisioning_id='native-identity-operation'",&[]).unwrap();
 let Value::Object(state)=json::parse(state.rows[0][0].as_deref().unwrap()).unwrap()else{panic!()};assert_eq!(state.len(),5);assert_eq!(state.get("workload"),Some(&artifact));assert_eq!(state.get("publishing"),Some(&artifact));
 operation::finish(config,"native-identity-operation",&artifact).unwrap();
 assert_eq!(operation::begin(config,"actor","native-identity-operation",spiffe,&intent),Ok(Claim::Cached(artifact.clone())));
 assert_eq!(operation::begin(config,"different-actor","native-identity-operation",spiffe,&intent),Err(Error::Conflict));
 assert_eq!(operation::begin(config,"actor","native-identity-operation",spiffe,&artifact),Err(Error::Conflict));
 assert_eq!(operation::begin(config,"actor","new-operation-same-spiffe",spiffe,&intent),Err(Error::Conflict));
 assert_eq!(operation::mark_unknown(config,"native-identity-operation"),Err(Error::Conflict));
 let second="spiffe://codetether.run/ns/a2a-server/sa/native-operation-2";
 assert_eq!(operation::begin(config,"actor","native-identity-unknown",second,&intent),Ok(Claim::New));
 operation::mark_unknown(config,"native-identity-unknown").unwrap();
 assert_eq!(operation::begin(config,"actor","native-identity-unknown",second,&intent),Err(Error::Conflict));
 assert_eq!(operation::checkpoint(config,"native-identity-unknown",Phase::Admitted,Phase::Workload,&artifact),Err(Error::Conflict));
 c.batch("DELETE FROM agent_identity_operations WHERE provisioning_id IN ('native-identity-operation','native-identity-unknown')").unwrap();
}

fn exercise_agent_identity_provision<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>){
 use codetether_api::{agent_identity,json::{self,Object,Value},http::{Request,client::LocalClient},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{agent_identity_provision::{handle,Config,PATH},loop_http::Services}};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{let Value::Object(mut o)=json::parse(r#"{"user_id":"provision-admin","tenant_id":"t1","auth_source":"keycloak","roles":[],"scopes":[]}"#).unwrap()else{panic!()};o.insert("roles".into(),Value::Array(vec![Value::String(self.0.into())]));Ok(o)}}
 for failed in [false,true]{
  let id=if failed{"native-provision-failed"}else{"native-provision-ok"};
  let body=format!(r#"{{"provisioning_id":"{id}","persona_id":"manager","display_name":"Manager","realm_name":"r1","realm_roles":["viewer"],"groups":["engineering"]}}"#);
  let catalog=json::parse(r#"{"roles":{"viewer":{"permissions":["task:read"]}}}"#).unwrap();let request=agent_identity::Request::parse(body.as_bytes(),&catalog).unwrap();let w=request.workload("a2a-server","codetether.run").unwrap();
  let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
  let config=Config{kubernetes:client.clone(),keycloak:client.clone(),forgejo:client,namespace:"a2a-server".into(),trust_domain:"codetether.run".into(),realm:"r1".into(),catalog};
  let call=|role|handle(&Request{method:"POST".into(),target:PATH.into(),body:body.as_bytes().to_vec(),headers:vec![],trailers:vec![]},&Identity(role),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},&config);
  assert_eq!(call("viewer").status,403);
  std::thread::scope(|scope|{
   let server=scope.spawn(||{
    let mut c=db.connect();
    for step in 0..9{
     let end=Instant::now()+Duration::from_secs(10);let mut socket=loop{match listener.accept(){Ok((s,_))=>break s,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{assert!(Instant::now()<end,"missing provisioning request {step}");std::thread::sleep(Duration::from_millis(5));},Err(e)=>panic!("{e}")}};
     socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();let received=codetether_api::http::read_request(&mut std::io::BufReader::new(&socket)).unwrap();
     assert_eq!(c.query("SELECT phase FROM agent_identity_operations WHERE provisioning_id=$1",&[Some(id)]).unwrap().rows,vec![vec![Some(if step==0{"admitted"}else if step==8{"publishing"}else{"workload"}.into())]]);
     let response=match step{
      0=>{assert_eq!(received.target,format!("/api/v1/namespaces/a2a-server/serviceaccounts/{}",w.service_account));format!(r#"{{"kind":"ServiceAccount","apiVersion":"v1","metadata":{{"name":"{}","namespace":"a2a-server","uid":"uid","resourceVersion":"7","labels":{{"app.kubernetes.io/managed-by":"codetether"}},"annotations":{{"codetether.io/persona-id":"manager","codetether.io/provisioning-id":"{id}"}}}}}}"#,w.service_account)},
      1|3=>{assert_eq!(received.target,format!("/admin/realms/r1/clients?clientId={}&first=0&max=2",w.client_id));format!(r#"[{{"id":"client-uuid","clientId":"{}","protocol":"openid-connect","enabled":true,"publicClient":false,"standardFlowEnabled":false,"implicitFlowEnabled":false,"directAccessGrantsEnabled":false,"serviceAccountsEnabled":true,"attributes":{{"codetether.spiffe_id":"{}"}}}}]"#,w.client_id,w.spiffe_id)},
      2=>{assert_eq!(received.target,"/admin/realms/r1/clients/client-uuid/service-account-user");format!(r#"{{"id":"{id}","email":"{}","emailVerified":true,"firstName":"Manager","enabled":true}}"#,w.email)},
      4|5=>{assert_eq!(received.target,if step==4{"/admin/realms/r1/roles?first=0&max=200&briefRepresentation=true".into()}else{format!("/admin/realms/r1/users/{id}/role-mappings/realm")});r#"[{"id":"viewer-id","name":"viewer","clientRole":false}]"#.into()},
      6|7=>{assert_eq!(received.target,if step==6{"/admin/realms/r1/groups?first=0&max=200&briefRepresentation=false".into()}else{format!("/admin/realms/r1/users/{id}/groups?first=0&max=200&briefRepresentation=false")});r#"[{"id":"engineering-id","name":"engineering","path":"/engineering"}]"#.into()},
      _=>{assert_eq!(received.method,"POST");assert_eq!(received.target,"/api/v1/spiffe/identities");assert_eq!(c.query("SELECT tenant_id FROM agent_identity_bindings WHERE provisioning_id=$1",&[Some(id)]).unwrap().rows,vec![vec![Some("t1".into())]]);assert_eq!(json::parse(std::str::from_utf8(&received.body).unwrap()).unwrap(),request.receipt(&w,id,&config.catalog).unwrap());r#"{"id":73}"#.into()}
     };
     codetether_api::http::write_response(&mut socket,&codetether_api::http::Response::json(if failed&&step==8{503}else{200},&json::parse(&response).unwrap()),false).unwrap();
    }
   });
   let first=call("admin");assert_eq!(first.status,if failed{503}else{201},"{}",String::from_utf8_lossy(&first.body));server.join().unwrap();
   let replay=call("admin");assert_eq!(replay.status,if failed{409}else{201});if !failed{assert_eq!(json::parse(std::str::from_utf8(&first.body).unwrap()).unwrap(),json::parse(std::str::from_utf8(&replay.body).unwrap()).unwrap());}
  });
  if !failed {
   let mut recovery_db=db.connect();
   for status in ["unknown","running"] {
    recovery_db.query("UPDATE agent_identity_operations SET status=$2,result=NULL WHERE provisioning_id=$1",&[Some(id),Some(status)]).unwrap();
    assert_eq!(call("viewer").status,403);
    let recovered=call("admin");assert_eq!(recovered.status,201,"{}",String::from_utf8_lossy(&recovered.body));
    let Value::Object(recovered)=json::parse(std::str::from_utf8(&recovered.body).unwrap()).unwrap()else{panic!()};assert_eq!(recovered.get("forgejo_identity_id"),Some(&Value::from(73u64)));
   }
   recovery_db.query("UPDATE agent_identity_operations SET status='unknown',result=NULL,state=jsonb_set(state,'{published,id}','0') WHERE provisioning_id=$1",&[Some(id)]).unwrap();
   assert_eq!(call("admin").status,503);
   recovery_db.query("UPDATE agent_identity_operations SET state=jsonb_set(state,'{published,id}','73') WHERE provisioning_id=$1",&[Some(id)]).unwrap();
   assert_eq!(call("admin").status,201);
  }
  let mut c=db.connect();assert_eq!(c.query("SELECT status FROM agent_identity_operations WHERE provisioning_id=$1",&[Some(id)]).unwrap().rows,vec![vec![Some(if failed{"unknown"}else{"completed"}.into())]]);
  c.query("DELETE FROM agent_identity_bindings WHERE provisioning_id=$1",&[Some(id)]).unwrap();c.query("DELETE FROM agent_identity_operations WHERE provisioning_id=$1",&[Some(id)]).unwrap();
 }
}

fn exercise_automation_reads<A: codetether_api::postgres::conversation_runtime::Authenticate>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        http::Request,
        json::{self, Object, Value},
        policy::access::IdentityVerifier,
        postgres::{
            automation_read::{PATH, handle},
            loop_http::Services,
        },
        protocol::rpc::tasks::AccessError,
    };
    struct Identity(&'static str, &'static str);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(Object::from([
                ("user_id".into(), Value::String(self.0.into())),
                ("tenant_id".into(), Value::String(self.1.into())),
                (
                    "roles".into(),
                    Value::Array(vec![Value::String("viewer".into())]),
                ),
                ("auth_source".into(), Value::String("keycloak".into())),
            ]))
        }
    }
    let req = |target: &str| Request {
        method: "GET".into(),
        target: target.into(),
        body: vec![],
        headers: vec![],
        trailers: vec![],
    };
    let call = |target: &str, user, tenant| {
        handle(
            &req(target),
            &Identity(user, tenant),
            Services {
                database: &runtime.database,
                opa: &runtime.opa,
                roles: &runtime.roles,
            },
        )
    };
    assert_eq!(runtime.handle(&req(PATH), now).unwrap().status, 401);
    let mut c = db.connect();
    c.batch("INSERT INTO users(id,email,password_hash,tenant_id) VALUES ('automation-reader','auto-reader@example.invalid','unused','t1'),('other-reader','other-reader@example.invalid','unused','t1'); INSERT INTO tasks(id,title,prompt,tenant_id,model) VALUES ('automation-read-own','Own','Prompt','t1','default'),('automation-read-other','Other','Secret','t2','default'),('automation-read-null','Global','Secret',NULL,'default'); INSERT INTO task_runs(id,task_id,tenant_id,user_id,status,created_at) VALUES ('automation-read-1','automation-read-own','t1','automation-reader','completed','2026-01-01'),('automation-read-2','automation-read-own','t1','automation-reader','running','2026-01-01'),('automation-read-3','automation-read-own','t1','other-reader','queued','2026-01-02'),('automation-read-foreign','automation-read-other','t2','automation-reader','completed','2026-01-03'),('automation-read-mismatch','automation-read-other','t1','automation-reader','completed','2026-01-04'),('automation-read-global','automation-read-null',NULL,'automation-reader','completed','2026-01-05')").unwrap();
    let body = |response: codetether_api::http::Response| {
        assert_eq!(
            response.status,
            200,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        assert!(
            response
                .headers
                .iter()
                .any(|(k, v)| k == "X-RateLimit-Limit" && v == "60")
        );
        json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    };
    let Value::Object(page) = body(call(&format!("{PATH}?limit=1"), "automation-reader", "t1"))
    else {
        panic!()
    };
    assert_eq!(page["total"], Value::from(2_u64));
    let Value::Array(tasks) = &page["tasks"] else {
        panic!()
    };
    let Value::Object(task) = &tasks[0] else {
        panic!()
    };
    assert_eq!(task["run_id"], Value::String("automation-read-2".into()));
    assert_eq!(task.len(), 12);
    let Value::Object(task) = body(call(
        &format!("{PATH}/automation-read-own"),
        "automation-reader",
        "t1",
    )) else {
        panic!()
    };
    assert_eq!(task["run_id"], Value::String("automation-read-2".into()));
    let Value::Object(page) = body(call(
        &format!("{PATH}?offset=20"),
        "automation-reader",
        "t1",
    )) else {
        panic!()
    };
    assert_eq!(page["total"], Value::from(2_u64));
    assert_eq!(page["tasks"], Value::Array(vec![]));
    let Value::Object(page) = body(call(
        &format!("{PATH}?status=completed"),
        "automation-reader",
        "t1",
    )) else {
        panic!()
    };
    assert_eq!(page["total"], Value::from(1_u64));
    for id in ["automation-read-other", "automation-read-null"] {
        assert_eq!(
            call(&format!("{PATH}/{id}"), "automation-reader", "t1").status,
            404
        );
    }
    assert_eq!(
        call(&format!("{PATH}/automation-read-own"), "nobody", "t1").status,
        404
    );
    assert_eq!(
        call(
            &format!("{PATH}/automation-read-own"),
            "automation-reader",
            "t2"
        )
        .status,
        404
    );
    assert_eq!(
        call(&format!("{PATH}?tenant_id=t2"), "automation-reader", "t1").status,
        422
    );
    c.batch("DELETE FROM task_runs WHERE id LIKE 'automation-read-%'; DELETE FROM tasks WHERE id LIKE 'automation-read-%'; DELETE FROM users WHERE id IN ('automation-reader','other-reader')").unwrap();
}

fn exercise_automation_cancellation<A>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        conversations::worker_sync::WorkerIdentity,
        execution::AgentTask,
        http::Request,
        json::{Object, Value},
        policy::access::IdentityVerifier,
        postgres::{
            automation_cancel::handle, execution_claim::Error, execution_renew, loop_http::Services,
        },
        protocol::rpc::tasks::AccessError,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Identity(&'static str, &'static str);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(Object::from([
                ("user_id".into(), Value::String(self.0.into())),
                ("tenant_id".into(), Value::String("t1".into())),
                (
                    "roles".into(),
                    Value::Array(vec![Value::String(self.1.into())]),
                ),
                ("auth_source".into(), Value::String("keycloak".into())),
            ]))
        }
    }
    let mut c = db.connect();
    c.batch("INSERT INTO users(id,email,password_hash,tenant_id) VALUES ('cancel-owner','cancel-owner@example.invalid','unused','t1'),('cancel-other','cancel-other@example.invalid','unused','t1'); INSERT INTO workers(worker_id,name,tenant_id,status) VALUES ('cancel-worker','Cancel worker','t1','active'); INSERT INTO tasks(id,title,prompt,tenant_id,status,worker_id) VALUES ('auto-cancel','Cancel','Prompt','t1','running','cancel-worker'),('auto-cancel-race','Cancel','Prompt','t1','pending',NULL),('auto-cancel-rollback','Cancel','Prompt','t1','pending',NULL),('auto-cancel-other','Other','Secret','t1','pending',NULL),('auto-cancel-foreign','Foreign','Secret','t2','pending',NULL); INSERT INTO task_runs(id,task_id,tenant_id,user_id,status,lease_owner,lease_expires_at) VALUES ('auto-cancel-run','auto-cancel','t1','cancel-owner','running','cancel-worker',now()+interval '1 hour'),('auto-cancel-race-run','auto-cancel-race','t1','cancel-owner','queued',NULL,NULL),('auto-cancel-rollback-run','auto-cancel-rollback','t1','cancel-owner','queued',NULL,NULL),('auto-cancel-other-run','auto-cancel-other','t1','cancel-other','queued',NULL,NULL),('auto-cancel-foreign-run','auto-cancel-foreign','t2','cancel-owner','queued',NULL,NULL)").unwrap();
    let publications = AtomicUsize::new(0);
    let publish = |_: &AgentTask| {
        publications.fetch_add(1, Ordering::SeqCst);
        Ok::<_, ()>(())
    };
    let config = &runtime.database;
    let opa = &runtime.opa;
    let roles = &runtime.roles;
    let call = |id: &str, who, role| {
        handle(
            &Request {
                method: "DELETE".into(),
                target: format!("/v1/automation/tasks/{id}"),
                body: vec![],
                headers: vec![],
                trailers: vec![],
            },
            &Identity(who, role),
            Services {
                database: config,
                opa,
                roles,
            },
            now,
            &publish,
        )
    };
    assert_eq!(call("auto-cancel", "cancel-owner", "viewer").status, 403);
    for id in ["auto-cancel-other", "auto-cancel-foreign", "missing"] {
        assert_eq!(call(id, "cancel-owner", "admin").status, 404);
    }
    let response = call("auto-cancel", "cancel-owner", "admin");
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(publications.load(Ordering::SeqCst), 1);
    assert_eq!(call("auto-cancel", "cancel-owner", "admin").status, 409);
    assert_eq!(c.query("SELECT status,lease_owner,lease_expires_at::text FROM task_runs WHERE id='auto-cancel-run'",&[]).unwrap().rows,vec![vec![Some("cancelled".into()),None,None]]);
    assert_eq!(
        execution_renew::renew(
            config,
            &WorkerIdentity {
                id: "cancel-worker".into(),
                tenant: "t1".into()
            },
            "auto-cancel",
            "auto-cancel-run",
            60,
            now
        ),
        Err(Error::Conflict)
    );
    assert_eq!(
        codetether_api::postgres::execution_finish::finish(
            config,
            &WorkerIdentity {
                id: "cancel-worker".into(),
                tenant: "t1".into()
            },
            &codetether_api::postgres::execution_finish::Completion {
                task: "auto-cancel",
                run: "auto-cancel-run",
                status: "completed",
                result: None,
                error: None
            },
            now
        ),
        Err(Error::Conflict)
    );
    c.batch("INSERT INTO task_runs(id,task_id,tenant_id,user_id,status,created_at) VALUES ('auto-cancel-old-owner','auto-cancel-other','t1','cancel-owner','completed',now()-interval '1 day'),('auto-cancel-ambiguous','auto-cancel-rollback','t1','cancel-owner','queued',now()-interval '1 day')").unwrap();
    assert_eq!(
        call("auto-cancel-other", "cancel-owner", "admin").status,
        404
    );
    assert_eq!(
        call("auto-cancel-rollback", "cancel-owner", "admin").status,
        409
    );
    c.batch("DELETE FROM task_runs WHERE id='auto-cancel-ambiguous'")
        .unwrap();
    let statuses = std::thread::scope(|scope| {
        let a = scope.spawn(|| call("auto-cancel-race", "cancel-owner", "admin").status);
        let b = scope.spawn(|| call("auto-cancel-race", "cancel-owner", "admin").status);
        let mut statuses = [a.join().unwrap(), b.join().unwrap()];
        statuses.sort();
        statuses
    });
    assert_eq!(statuses, [200, 409]);
    assert_eq!(publications.load(Ordering::SeqCst), 2);
    c.batch("CREATE FUNCTION reject_auto_cancel() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id='auto-cancel-rollback' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_auto_cancel BEFORE UPDATE ON tasks FOR EACH ROW EXECUTE FUNCTION reject_auto_cancel()").unwrap();
    assert_eq!(
        call("auto-cancel-rollback", "cancel-owner", "admin").status,
        503
    );
    assert_eq!(
        c.query(
            "SELECT status FROM task_runs WHERE id='auto-cancel-rollback-run'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("queued".into())]]
    );
    assert_eq!(publications.load(Ordering::SeqCst), 2);
    c.batch("DROP TRIGGER reject_auto_cancel ON tasks; DROP FUNCTION reject_auto_cancel()")
        .unwrap();
    struct Revoked(AtomicUsize);
    impl IdentityVerifier for Revoked {
        fn verify(&self) -> Result<Object, AccessError> {
            Identity(
                "cancel-owner",
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    "admin"
                } else {
                    "viewer"
                },
            )
            .verify()
        }
    }
    let revoked = Revoked(AtomicUsize::new(0));
    let response = handle(
        &Request {
            method: "DELETE".into(),
            target: "/v1/automation/tasks/auto-cancel-rollback".into(),
            body: vec![],
            headers: vec![],
            trailers: vec![],
        },
        &revoked,
        Services {
            database: config,
            opa,
            roles,
        },
        now,
        &publish,
    );
    assert_eq!(response.status, 403);
    assert_eq!(revoked.0.load(Ordering::SeqCst), 2);
    assert_eq!(
        c.query(
            "SELECT status FROM task_runs WHERE id='auto-cancel-rollback-run'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("queued".into())]]
    );
    assert_eq!(publications.load(Ordering::SeqCst), 2);
    c.batch("DELETE FROM task_runs WHERE id LIKE 'auto-cancel-%'; DELETE FROM tasks WHERE id LIKE 'auto-cancel%'; DELETE FROM workers WHERE worker_id='cancel-worker'; DELETE FROM users WHERE id IN ('cancel-owner','cancel-other')").unwrap();
}

fn exercise_automation_creation<A: Sync>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        http::{Header, Request},
        json::{self, Object, Value},
        policy::access::IdentityVerifier,
        postgres::automation_create::handle,
        protocol::rpc::tasks::AccessError,
    };
    struct Identity(&'static str, &'static str);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(Object::from([
                ("user_id".into(), Value::String(self.0.into())),
                (
                    "tenant_id".into(),
                    Value::String("automation-create-tenant".into()),
                ),
                (
                    "roles".into(),
                    Value::Array(vec![Value::String(self.1.into())]),
                ),
                ("auth_source".into(), Value::String("keycloak".into())),
            ]))
        }
    }
    let mut c = db.connect();
    c.batch("INSERT INTO tenants(id,realm_name,billing_model) VALUES ('automation-create-tenant','automation-create-realm','subscription'); INSERT INTO users(id,email,password_hash,tenant_id,tasks_limit,concurrency_limit) VALUES ('automation-create-user','creator@example.invalid','unused','automation-create-tenant',100,100),('automation-create-other','other-creator@example.invalid','unused','automation-create-tenant',100,100); INSERT INTO workspaces(id,name,path,tenant_id) VALUES ('automation-create-workspace','Creator','/creator','automation-create-tenant')").unwrap();
    let request = |key: &str, body: &str| Request {
        method: "POST".into(),
        target: "/v1/automation/tasks".into(),
        headers: vec![
            Header {
                name: "content-type".into(),
                value: b"application/json".to_vec(),
            },
            Header {
                name: "idempotency-key".into(),
                value: key.as_bytes().to_vec(),
            },
        ],
        body: body.as_bytes().to_vec(),
        trailers: vec![],
    };
    let input = r#"{"title":"Native creation","description":"Create a native task","webhook_url":"https://hooks.example.invalid/result","priority":7}"#;
    let call = |key: &str, body: &str, user, role| {
        handle(runtime, &request(key, body), &Identity(user, role), now)
    };
    let decode = |r: &codetether_api::http::Response| {
        let Value::Object(v) = json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap() else {
            panic!()
        };
        v
    };
    assert_eq!(
        call("denied", input, "automation-create-user", "viewer").status,
        403
    );
    let created = call("first", input, "automation-create-user", "admin");
    assert_eq!(
        created.status,
        201,
        "{}",
        String::from_utf8_lossy(&created.body)
    );
    let original = decode(&created);
    let Value::String(id) = &original["task_id"] else {
        panic!()
    };
    assert_eq!(c.query("SELECT r.user_id,r.notify_email,r.notify_webhook_url,r.priority::text,t.workspace_id,t.model FROM task_runs r JOIN tasks t ON t.id=r.task_id WHERE t.id=$1",&[Some(id)]).unwrap().rows,vec![vec![Some("automation-create-user".into()),Some("creator@example.invalid".into()),Some("https://hooks.example.invalid/result".into()),Some("7".into()),None,Some("default".into())]]);
    let replay = call("first", input, "automation-create-user", "admin");
    assert_eq!(replay.status, 200);
    assert_eq!(decode(&replay)["task_id"], original["task_id"]);
    let explicit = r#"{"model":"default","agent_type":"build","codebase_id":"global","notify_email":null,"priority":7,"webhook_url":"https://hooks.example.invalid/result","description":"Create a native task","title":"Native creation"}"#;
    assert_eq!(
        call("first", explicit, "automation-create-user", "admin").status,
        200
    );
    assert_eq!(
        call(
            "first",
            &input.replace("Native creation", "Changed"),
            "automation-create-user",
            "admin"
        )
        .status,
        409
    );
    let other = call("first", input, "automation-create-other", "admin");
    assert_eq!(other.status, 201);
    assert_ne!(decode(&other)["task_id"], original["task_id"]);
    let scoped = r#"{"title":"Workspace task","description":"Scoped native task","codebase_id":"automation-create-workspace"}"#;
    let response = call("workspace", scoped, "automation-create-user", "admin");
    assert_eq!(
        response.status,
        201,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(
        call(
            "foreign",
            &scoped.replace("automation-create-workspace", "w1"),
            "automation-create-user",
            "admin"
        )
        .status,
        403
    );
    let statuses = std::thread::scope(|s| {
        let a = s.spawn(|| call("race", input, "automation-create-user", "admin").status);
        let b = s.spawn(|| call("race", input, "automation-create-user", "admin").status);
        let mut r = [a.join().unwrap(), b.join().unwrap()];
        r.sort();
        r
    });
    assert_eq!(statuses, [200, 201]);
    struct Revoked(std::sync::atomic::AtomicUsize);
    impl IdentityVerifier for Revoked {
        fn verify(&self) -> Result<Object, AccessError> {
            Identity(
                "automation-create-user",
                if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    "admin"
                } else {
                    "viewer"
                },
            )
            .verify()
        }
    }
    let revoked = handle(
        runtime,
        &request("revoked", input),
        &Revoked(std::sync::atomic::AtomicUsize::new(0)),
        now,
    );
    assert_eq!(revoked.status, 403);
    assert_eq!(c.query("SELECT count(*)::text FROM automation_creation_operations WHERE operation_key='revoked'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    c.batch("CREATE FUNCTION reject_automation_enqueue() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF EXISTS(SELECT 1 FROM tasks WHERE id=NEW.task_id AND title='Fail enqueue') THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_automation_enqueue BEFORE INSERT ON task_runs FOR EACH ROW EXECUTE FUNCTION reject_automation_enqueue()").unwrap();
    assert_eq!(
        call(
            "rollback",
            &input.replace("Native creation", "Fail enqueue"),
            "automation-create-user",
            "admin"
        )
        .status,
        503
    );
    assert_eq!(c.query("SELECT count(*)::text FROM tasks WHERE tenant_id='automation-create-tenant' AND title='Fail enqueue'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(c.query("SELECT count(*)::text FROM automation_creation_operations WHERE operation_key='rollback'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    c.batch("DROP TRIGGER reject_automation_enqueue ON task_runs; DROP FUNCTION reject_automation_enqueue(); UPDATE users SET tasks_used_this_month=tasks_limit WHERE id='automation-create-user'").unwrap();
    assert_eq!(
        call("quota", input, "automation-create-user", "admin").status,
        403
    );
    assert_eq!(
        call("first", input, "automation-create-user", "admin").status,
        200
    );
    assert_eq!(
        c.query(
            "SELECT count(*)::text FROM tasks WHERE tenant_id='automation-create-tenant'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("4".into())]]
    );
    c.batch("INSERT INTO workers(worker_id,name,tenant_id,status) VALUES ('automation-create-worker','Creator','automation-create-tenant','active')").unwrap();
    let worker=codetether_api::conversations::worker_sync::WorkerIdentity{id:"automation-create-worker".into(),tenant:"automation-create-tenant".into()};
    let pending_count=||{let Value::Object(v)=codetether_api::postgres::worker_pending::read(&runtime.database,&worker,now).unwrap()else{panic!()};let Value::Array(tasks)=&v["tasks"]else{panic!()};tasks.len()};
    assert_eq!(pending_count(),3); // the named workspace is not owned by this worker
    c.batch("UPDATE workspaces SET worker_id='automation-create-worker' WHERE id='automation-create-workspace'").unwrap();
    assert_eq!(pending_count(),4);
    c.batch("DELETE FROM automation_creation_operations WHERE tenant_id='automation-create-tenant'; DELETE FROM task_runs WHERE tenant_id='automation-create-tenant'; DELETE FROM tasks WHERE tenant_id='automation-create-tenant'; DELETE FROM workspaces WHERE tenant_id='automation-create-tenant'; DELETE FROM workers WHERE worker_id='automation-create-worker'; DELETE FROM users WHERE tenant_id='automation-create-tenant'; DELETE FROM tenants WHERE id='automation-create-tenant'").unwrap();
}

fn exercise_dispatch_reads<A: codetether_api::postgres::conversation_runtime::Authenticate>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        http::Request,
        json::{self, Object, Value},
        policy::access::IdentityVerifier,
        postgres::{
            dispatch_read::{PREFIX, handle},
            loop_http::Services,
        },
        protocol::rpc::tasks::AccessError,
    };
    struct Identity(&'static str);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(Object::from([
                ("user_id".into(), Value::String("dispatch-reader".into())),
                ("tenant_id".into(), Value::String(self.0.into())),
                ("auth_source".into(), Value::String("keycloak".into())),
                (
                    "roles".into(),
                    Value::Array(vec![Value::String("viewer".into())]),
                ),
            ]))
        }
    }
    let mut c = db.connect();
    c.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status,result,metadata) VALUES ('dispatch-read-native','t1','Dispatch','Review this pull request','completed','Review complete','{\"internal_secret\":\"hidden\"}'),('dispatch-read-global',NULL,'Global','Secret','pending',NULL,'{}')").unwrap();
    let request = |id: &str| Request {
        method: "GET".into(),
        target: format!("{PREFIX}{id}"),
        body: vec![],
        headers: vec![],
        trailers: vec![],
    };
    let call = |id: &str, tenant| {
        handle(
            &request(id),
            &Identity(tenant),
            Services {
                database: &runtime.database,
                opa: &runtime.opa,
                roles: &runtime.roles,
            },
        )
    };
    assert_eq!(
        runtime
            .handle(&request("dispatch-read-native"), now)
            .unwrap()
            .status,
        401
    );
    let response = call("dispatch-read-native", "t1");
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let Value::Object(body) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(body.len(), 9);
    assert_eq!(body["result"], Value::String("Review complete".into()));
    assert_eq!(body["event_id"], Value::Null);
    assert_eq!(body["task_timeout_seconds"], Value::from(600_u64));
    assert!(!body.contains_key("metadata"));
    assert_eq!(call("dispatch-read-native", "t2").status, 404);
    assert_eq!(call("dispatch-read-global", "t1").status, 404);
    assert_eq!(call("missing", "t1").status, 404);
    assert_eq!(call("dispatch-read-native?tenant_id=t2", "t1").status, 422);
    c.batch("DELETE FROM tasks WHERE id IN ('dispatch-read-native','dispatch-read-global')")
        .unwrap();
}

fn exercise_dispatch_journal<A>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        json::{self, Object, Value},
        knative_event::{Event, Task},
        postgres::{
            dispatch_operation::{self as journal, Plan, Scope, State},
            execution_claim::Error,
        },
    };
    let config = &runtime.database;
    fn scope(key: &str) -> Scope<'_> { Scope {
        tenant: "t1",
        user: "dispatch-journal-user",
        key,
    }}
    let intent = Object::from([("title".into(), Value::String("Journal".into()))]);
    let event = |id: &str| {
        Event::task_created(
            &format!("event-{id}"),
            &Task {
                id,
                tenant: "t1",
                user: "dispatch-journal-user",
                title: "Journal",
                description: "Durable dispatch test",
                agent_type: "build",
                model: None,
                priority: 0,
                timeout_seconds: 900,
                webhook: None,
                metadata: &Object::new(),
            },
            now,
        )
        .unwrap()
    };
    let mut c = db.connect();
    c.batch("INSERT INTO users(id,email,password_hash,tenant_id) VALUES ('dispatch-journal-user','journal@example.invalid','unused','t1')").unwrap();
    assert!(
        journal::admit(
            &mut c,
            Plan {
                scope: scope("auto"),
                task_id: "journal-auto",
                intent: &intent,
                event: &event("journal-auto"),
                broker_target: Some("gateway/broker")
            }
        )
        .is_err()
    );
    assert_eq!(journal::inspect(config, scope("auto")).unwrap(), None);
    let admit = |id: &str, key: &str, target: Option<&str>| {
        let mut c = db.connect();
        c.batch("BEGIN").unwrap();
        let e = event(id);
        let receipt = journal::admit(
            &mut c,
            Plan {
                scope: scope(key),
                task_id: id,
                intent: &intent,
                event: &e,
                broker_target: target,
            },
        )
        .unwrap();
        if receipt.inserted {
            c.query("INSERT INTO tasks(id,tenant_id,title,prompt,status) VALUES($1,'t1','Journal','Durable dispatch test','pending')",&[Some(&receipt.task_id)]).unwrap();
        }
        c.batch("COMMIT").unwrap();
        receipt
    };
    let admissions = std::thread::scope(|s| {
        let a = s.spawn(|| admit("journal-a", "race", Some("gateway/broker")));
        let b = s.spawn(|| admit("journal-b", "race", Some("gateway/broker")));
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(admissions.iter().filter(|a| a.inserted).count(), 1);
    assert_eq!(admissions[0].task_id, admissions[1].task_id);
    let claims = std::thread::scope(|s| {
        let a = s.spawn(|| journal::claim_send(config, scope("race")));
        let b = s.spawn(|| journal::claim_send(config, scope("race")));
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(claims.iter().filter(|r| r.is_ok()).count(), 1);
    let delivery = claims.into_iter().find_map(Result::ok).unwrap();
    assert_eq!(delivery.body, event(&delivery.task_id).body());
    assert_eq!(delivery.target, "gateway/broker");
    assert_eq!(
        journal::inspect(config, scope("race")).unwrap(),
        Some(State::Sending)
    );
    assert_eq!(
        journal::inspect(
            config,
            Scope {
                user: "other",
                ..scope("race")
            }
        )
        .unwrap(),
        None
    );
    assert!(matches!(
        journal::claim_send(
            config,
            Scope {
                tenant: "t2",
                ..scope("race")
            }
        ),
        Err(Error::Conflict)
    ));
    let result = Object::from([
        ("task_id".into(), Value::String(delivery.task_id.clone())),
        ("event_id".into(), Value::String(delivery.event_id.clone())),
    ]);
    assert_eq!(
        journal::accepted(config, scope("race"), 500, &result),
        Err(Error::Invalid)
    );
    journal::accepted(config, scope("race"), 202, &result).unwrap();
    assert_eq!(
        journal::inspect(config, scope("race")).unwrap(),
        Some(State::Accepted(result.clone()))
    );
    assert!(matches!(
        journal::claim_send(config, scope("race")),
        Err(Error::Conflict)
    ));
    let replay = admit("journal-unused", "race", Some("gateway/broker"));
    assert!(!replay.inserted);
    assert_eq!(replay.state, State::Accepted(result));
    c.batch("BEGIN").unwrap();
    let changed = Object::new();
    assert!(matches!(
        journal::admit(
            &mut c,
            Plan {
                scope: scope("race"),
                task_id: "journal-changed",
                intent: &changed,
                event: &event("journal-changed"),
                broker_target: Some("gateway/broker")
            }
        ),
        Err(Error::Conflict)
    ));
    c.batch("ROLLBACK").unwrap();
    admit("journal-unknown", "unknown", Some("gateway/broker"));
    journal::claim_send(config, scope("unknown")).unwrap();
    journal::unknown(config, scope("unknown")).unwrap();
    assert_eq!(
        journal::inspect(config, scope("unknown")).unwrap(),
        Some(State::Unknown)
    );
    assert!(journal::claim_send(config, scope("unknown")).is_err());
    admit("journal-queue", "queue", None);
    assert!(journal::claim_send(config, scope("queue")).is_err());
    c.batch("BEGIN").unwrap();
    let queued = Object::from([("task_id".into(), Value::String("journal-queue".into()))]);
    assert_eq!(
        journal::queued(&mut c, scope("queue"), &queued),
        Err(Error::Conflict)
    );
    c.batch("INSERT INTO task_runs(id,task_id,tenant_id,user_id,status) VALUES ('journal-run','journal-queue','t1','dispatch-journal-user','queued')").unwrap();
    journal::queued(&mut c, scope("queue"), &queued).unwrap();
    c.batch("COMMIT").unwrap();
    assert_eq!(
        journal::inspect(config, scope("queue")).unwrap(),
        Some(State::Queued(queued))
    );
    c.batch("BEGIN").unwrap();
    journal::admit(
        &mut c,
        Plan {
            scope: scope("rollback"),
            task_id: "journal-rollback",
            intent: &intent,
            event: &event("journal-rollback"),
            broker_target: None,
        },
    )
    .unwrap();
    c.batch("ROLLBACK").unwrap();
    assert_eq!(journal::inspect(config, scope("rollback")).unwrap(), None);
    struct Identity;
    impl codetether_api::policy::access::IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, codetether_api::protocol::rpc::tasks::AccessError> {
            Ok(Object::from([
                (
                    "user_id".into(),
                    Value::String("dispatch-journal-user".into()),
                ),
                ("tenant_id".into(), Value::String("t1".into())),
                (
                    "roles".into(),
                    Value::Array(vec![Value::String("viewer".into())]),
                ),
                ("auth_source".into(), Value::String("keycloak".into())),
            ]))
        }
    }
    let response = codetether_api::postgres::dispatch_read::handle(
        &codetether_api::http::Request {
            method: "GET".into(),
            target: format!("/v1/tasks/dispatch/{}", delivery.task_id),
            headers: vec![],
            body: vec![],
            trailers: vec![],
        },
        &Identity,
        codetether_api::postgres::loop_http::Services {
            database: config,
            opa: &runtime.opa,
            roles: &runtime.roles,
        },
    );
    assert_eq!(response.status, 200);
    assert!(
        response
            .headers
            .contains(&("X-CodeTether-Dispatch-State".into(), "accepted".into()))
    );
    let Value::Object(body) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(body["dispatched_via_knative"], Value::Bool(true));
    assert_eq!(body["event_id"], Value::String(delivery.event_id));
    assert_eq!(body["task_timeout_seconds"], Value::from(900_u64));
    c.batch("DELETE FROM dispatch_operations WHERE user_id='dispatch-journal-user'; DELETE FROM task_runs WHERE id='journal-run'; DELETE FROM tasks WHERE id LIKE 'journal-%'; DELETE FROM users WHERE id='dispatch-journal-user'").unwrap();
}

fn exercise_dispatch_post<A: Sync>(
    db: &Database,
    runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>,
    now: &codetether_api::timestamp::Timestamp,
) {
    use codetether_api::{
        conversations::worker_sync::WorkerIdentity,
        http::{Header, Request, client::LocalClient},
        json::{self, Object, Value},
        policy::access::IdentityVerifier,
        postgres::{
            dispatch_create::{Backend, PATH, handle},
            dispatch_operation::{self, Scope, State},
            worker_pending,
        },
        protocol::rpc::tasks::AccessError,
    };
    struct Identity(&'static str);
    impl IdentityVerifier for Identity {
        fn verify(&self) -> Result<Object, AccessError> {
            Ok(Object::from([
                ("user_id".into(), Value::String("dispatch-http-user".into())),
                (
                    "tenant_id".into(),
                    Value::String("dispatch-http-tenant".into()),
                ),
                ("auth_source".into(), Value::String("keycloak".into())),
                (
                    "roles".into(),
                    Value::Array(vec![Value::String(self.0.into())]),
                ),
            ]))
        }
    }
    let mut c = db.connect();
    c.batch("INSERT INTO tenants(id,realm_name,billing_model) VALUES ('dispatch-http-tenant','dispatch-http-realm','subscription'); INSERT INTO users(id,email,password_hash,tenant_id,tasks_limit,concurrency_limit) VALUES ('dispatch-http-user','dispatch-http@example.invalid','unused','dispatch-http-tenant',100,100); INSERT INTO workers(worker_id,name,tenant_id,status) VALUES ('dispatch-http-worker','Dispatch worker','dispatch-http-tenant','active')").unwrap();
    let input = r#"{"title":"PR Review","description":"Review this pull request","agent_type":"code-review","model":"provider:model","task_timeout_seconds":86400,"metadata":{"source":"github-actions","tenant_id":"forged","user_id":"forged"}}"#;
    let request = |key: &str, body: &str| Request {
        method: "POST".into(),
        target: PATH.into(),
        body: body.as_bytes().to_vec(),
        headers: vec![
            Header {
                name: "content-type".into(),
                value: b"application/json".to_vec(),
            },
            Header {
                name: "idempotency-key".into(),
                value: key.as_bytes().to_vec(),
            },
        ],
        trailers: vec![],
    };
    let call = |key: &str, body: &str, backend: &Backend| {
        handle(
            runtime,
            &request(key, body),
            &Identity("admin"),
            now,
            backend,
        )
    };
    let decode = |r: &codetether_api::http::Response| {
        let Value::Object(v) = json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap() else {
            panic!()
        };
        v
    };
    assert_eq!(
        handle(
            runtime,
            &request("denied", input),
            &Identity("viewer"),
            now,
            &Backend::Queue
        )
        .status,
        403
    );
    let queued = call("queued", input, &Backend::Queue);
    assert_eq!(
        queued.status,
        201,
        "{}",
        String::from_utf8_lossy(&queued.body)
    );
    let queue = decode(&queued);
    assert_eq!(queue["dispatched_via_knative"], Value::Bool(false));
    assert_eq!(queue["task_timeout_seconds"], Value::from(86400_u64));
    let Value::String(queue_id) = &queue["task_id"] else {
        panic!()
    };
    assert_eq!(c.query("SELECT t.workspace_id,r.task_timeout_seconds::text,r.model_ref,t.metadata->>'tenant_id',t.metadata->>'user_id' FROM tasks t JOIN task_runs r ON r.task_id=t.id WHERE t.id=$1",&[Some(queue_id)]).unwrap().rows,vec![vec![None,Some("86400".into()),Some("provider:model".into()),Some("dispatch-http-tenant".into()),Some("dispatch-http-user".into())]]);
    assert_eq!(call("queued", input, &Backend::Queue).status, 200);
    assert_eq!(
        call(
            "queued",
            &input.replace("PR Review", "Changed"),
            &Backend::Queue
        )
        .status,
        409
    );
    let statuses = std::thread::scope(|s| {
        let a = s.spawn(|| call("race", input, &Backend::Queue).status);
        let b = s.spawn(|| call("race", input, &Backend::Queue).status);
        let mut v = [a.join().unwrap(), b.join().unwrap()];
        v.sort();
        v
    });
    assert_eq!(statuses, [200, 201]);
    for lost in [false, true] {
        let key = if lost { "lost" } else { "broker" };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client =
            LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
        let backend = Backend::Broker {
            client,
            path: "/broker".into(),
        };
        std::thread::scope(|s| {
            let server=s.spawn(||{let deadline=Instant::now()+Duration::from_secs(10);let(mut stream,_)=loop{match listener.accept(){Ok(v)=>break v,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{assert!(Instant::now()<deadline,"missing broker request");std::thread::sleep(Duration::from_millis(5));},Err(e)=>panic!("{e}")}};
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();let received=codetether_api::http::read_request(&mut std::io::BufReader::new(&stream)).unwrap();assert_eq!(received.target,"/broker");assert_eq!(received.header_values("content-type").collect::<Vec<_>>(),vec![b"application/cloudevents+json".as_slice()]);
    let mut probe=db.connect();assert_eq!(probe.query("SELECT phase FROM dispatch_operations WHERE user_id='dispatch-http-user' AND operation_key=$1",&[Some(key)]).unwrap().rows,vec![vec![Some("sending".into())]]);
    if !lost{use std::io::Write;stream.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();}
   });
            let response = call(key, input, &backend);
            assert_eq!(
                response.status,
                if lost { 503 } else { 201 },
                "{}",
                String::from_utf8_lossy(&response.body)
            );
            server.join().unwrap();
        });
        let retry = call(key, input, &backend);
        assert_eq!(retry.status, if lost { 503 } else { 200 });
        assert!(listener.accept().is_err());
        let scope = Scope {
            tenant: "dispatch-http-tenant",
            user: "dispatch-http-user",
            key,
        };
        if lost {
            assert_eq!(
                dispatch_operation::inspect(&runtime.database, scope).unwrap(),
                Some(State::Unknown)
            );
        } else {
            assert!(matches!(
                dispatch_operation::inspect(&runtime.database, scope).unwrap(),
                Some(State::Accepted(_))
            ));
        }
    }
    let pending = worker_pending::read(
        &runtime.database,
        &WorkerIdentity {
            id: "dispatch-http-worker".into(),
            tenant: "dispatch-http-tenant".into(),
        },
        now,
    )
    .unwrap();
    let Value::Object(pending) = pending else {
        panic!()
    };
    let Value::Array(tasks) = &pending["tasks"] else {
        panic!()
    };
    assert_eq!(tasks.len(), 2);
    assert!(tasks.iter().all(|t| {
        let Value::Object(t) = t else { panic!() };
        c.query(
            "SELECT backend FROM dispatch_operations WHERE task_id=$1",
            &[if let Value::String(id) = &t["id"] {
                Some(id)
            } else {
                None
            }],
        )
        .unwrap()
        .rows
            == vec![vec![Some("queue".into())]]
    }));
    c.batch("CREATE FUNCTION reject_dispatch_http_run() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.user_id='dispatch-http-user' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_dispatch_http_run BEFORE INSERT ON task_runs FOR EACH ROW EXECUTE FUNCTION reject_dispatch_http_run()").unwrap();
    assert_eq!(call("rollback", input, &Backend::Queue).status, 503);
    assert_eq!(c.query("SELECT count(*)::text FROM dispatch_operations WHERE operation_key='rollback' AND user_id='dispatch-http-user'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert_eq!(
        c.query(
            "SELECT count(*)::text FROM tasks WHERE tenant_id='dispatch-http-tenant'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("4".into())]]
    );
    c.batch("DROP TRIGGER reject_dispatch_http_run ON task_runs; DROP FUNCTION reject_dispatch_http_run(); DELETE FROM dispatch_operations WHERE tenant_id='dispatch-http-tenant'; DELETE FROM task_runs WHERE tenant_id='dispatch-http-tenant'; DELETE FROM tasks WHERE tenant_id='dispatch-http-tenant'; DELETE FROM workers WHERE worker_id='dispatch-http-worker'; DELETE FROM users WHERE id='dispatch-http-user'; DELETE FROM tenants WHERE id='dispatch-http-tenant'").unwrap();
}

fn exercise_agent_trigger_journal<A>(db: &Database, runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>) {
    use codetether_api::{json::{Object,Value},postgres::{agent_trigger_operation::{self as journal,Scope,Plan,Phase},execution_claim::Error}};
    let config=&runtime.database;
    fn scope(key:&str)->Scope<'_>{Scope{tenant:"t1",user:"trigger-journal-user",workspace:"w1",key}}
    let mut c=db.connect();
    c.batch("INSERT INTO users(id,email,password_hash,tenant_id) VALUES('trigger-journal-user','trigger-journal@example.invalid','unused','t1')").unwrap();
    let intent=Object::from([("prompt".into(),Value::String("Review changes".into()))]);
    let plan=Object::from([("configmap_version".into(),Value::String("42".into()))]);
    let admit=|c:&mut Session,key:&str,task:&str| journal::admit(c,Plan{scope:scope(key),task,session:"trigger-session",intent:&intent,plan:&plan});
    assert!(admit(&mut c,"autocommit","trigger-autocommit").is_err());
    c.batch("BEGIN").unwrap();
    assert!(admit(&mut c,"rollback","trigger-rollback").unwrap().inserted);
    c.batch("ROLLBACK").unwrap();
    assert!(journal::inspect(config,scope("rollback")).unwrap().is_none());
    c.batch("BEGIN").unwrap();
    assert!(admit(&mut c,"key","trigger-journal-task").unwrap().inserted);
    c.batch("INSERT INTO tasks(id,title,prompt,workspace_id,tenant_id,status) VALUES('trigger-journal-task','Trigger','Review changes','w1','t1','pending'); COMMIT").unwrap();
    c.batch("BEGIN").unwrap();
    let replay=admit(&mut c,"key","trigger-unused-task").unwrap();
    assert!(!replay.inserted);assert_eq!(replay.record["task_id"],Value::String("trigger-journal-task".into()));
    c.batch("ROLLBACK").unwrap();
    let other=Scope{tenant:"t2",..scope("key")};
    assert!(journal::inspect(config,other).unwrap().is_none());
    assert_eq!(journal::advance(config,other,Phase::Admitted,Phase::Provisioning,&Object::new()),Err(Error::Conflict));
    let results=std::thread::scope(|threads|{
        let handles:Vec<_>=(0..2).map(|_|threads.spawn(||journal::advance(config,scope("key"),Phase::Admitted,Phase::Provisioning,&Object::new()))).collect();
        handles.into_iter().map(|h|h.join().unwrap()).collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|r|r.is_ok()).count(),1);
    assert_eq!(results.iter().filter(|r|**r==Err(Error::Conflict)).count(),1);
    assert_eq!(journal::advance(config,scope("key"),Phase::Provisioning,Phase::Publishing,&Object::new()),Err(Error::Invalid));
    let receipts=Object::from([("service_uid".into(),Value::String("service-uid".into())),("trigger_uid".into(),Value::String("trigger-uid".into()))]);
    journal::advance(config,scope("key"),Phase::Provisioning,Phase::Provisioned,&receipts).unwrap();
    journal::advance(config,scope("key"),Phase::Provisioned,Phase::Publishing,&Object::new()).unwrap();
    assert_eq!(journal::advance(config,scope("key"),Phase::Publishing,Phase::Published,&Object::new()),Err(Error::Invalid));
    journal::advance(config,scope("key"),Phase::Publishing,Phase::Published,&Object::from([("broker_status".into(),Value::from(202_u64))])).unwrap();
    journal::mark_unknown(config,scope("key")).unwrap();
    let result=Object::from([("task_id".into(),Value::String("trigger-journal-task".into())),("session_id".into(),Value::String("trigger-session".into()))]);
    journal::finish(config,scope("key"),&result).unwrap();
    assert_eq!(journal::inspect(config,scope("key")).unwrap().unwrap()["result"],Value::Object(result));
    c.batch("BEGIN").unwrap();admit(&mut c,"unknown","trigger-unknown").unwrap();c.batch("INSERT INTO tasks(id,title,prompt,workspace_id,tenant_id,status) VALUES('trigger-unknown','Trigger','Review changes','w1','t1','pending'); COMMIT").unwrap();
    journal::advance(config,scope("unknown"),Phase::Admitted,Phase::Provisioning,&Object::new()).unwrap();
    journal::mark_unknown(config,scope("unknown")).unwrap();
    assert_eq!(journal::advance(config,scope("unknown"),Phase::Provisioning,Phase::Provisioned,&receipts),Err(Error::Conflict));
    exercise_agent_trigger_executor(db,config);
    c.batch("DELETE FROM agent_trigger_operations WHERE user_id='trigger-journal-user'; DELETE FROM tasks WHERE id IN ('trigger-journal-task','trigger-unknown'); DELETE FROM users WHERE id='trigger-journal-user'").unwrap();
}

fn exercise_agent_trigger_executor(db:&Database,config:&codetether_api::postgres::usage::Config) {
    use codetether_api::{json::{self,Object,Value},http::client::LocalClient,knative_event::{Event,SessionTask},timestamp::Timestamp,postgres::{agent_trigger_operation::{self as journal,Scope,Plan},agent_trigger_execute,execution_claim::Error}};
    use std::{net::TcpListener,io::{BufReader,Write}};
    for lost in [false,true] {
        let task=format!("trigger-executor-{lost}");let session="executor-session";
        let scope=Scope{tenant:"t1",user:"trigger-journal-user",workspace:"w1",key:&task};
        let gateway=TcpListener::bind("127.0.0.1:0").unwrap();
        let address=gateway.local_addr().unwrap();let client=LocalClient::new(address,Duration::from_secs(2)).unwrap();
        let service=json::parse(r#"{"apiVersion":"serving.knative.dev/v1","kind":"Service","metadata":{"name":"codetether-session-executor-session","namespace":"ns","labels":{"codetether.run/session":"executor-session","codetether.run/tenant":"t1","codetether.run/codebase":"w1"}},"spec":{"template":{"spec":{"containers":[{"image":"worker:test"}]}}}}"#).unwrap();
        let trigger=json::parse(r#"{"apiVersion":"eventing.knative.dev/v1","kind":"Trigger","metadata":{"name":"trigger-session-executor-session","namespace":"ns","labels":{"codetether.run/session":"executor-session","codetether.run/tenant":"t1"}},"spec":{"broker":"tasks","filter":{"attributes":{"type":"codetether.task.created","session":"executor-session","tenant":"t1"}},"subscriber":{"ref":{"apiVersion":"serving.knative.dev/v1","kind":"Service","name":"codetether-session-executor-session"},"uri":"/task"}}}"#).unwrap();
        let event=Event::session_task_created(&format!("event-{lost}"),"a2a-server",&SessionTask{session,task:&task,tenant:"t1",prompt:"Review",agent:Some("build"),model:None,metadata:&Object::new(),notify_email:None},&Timestamp::now_naive_utc().unwrap()).unwrap();
        let response=Object::from([("task_id".into(),Value::String(task.clone())),("session_id".into(),Value::String(session.into())),("success".into(),Value::Bool(true))]);
        let plan=Object::from([("namespace".into(),Value::String("ns".into())),("kube_address".into(),Value::String(address.to_string())),("broker_address".into(),Value::String(address.to_string())),("broker_path".into(),Value::String("/broker".into())),("service".into(),service.clone()),("trigger".into(),trigger.clone()),("event_body".into(),Value::String(event.body().into())),("response".into(),Value::Object(response.clone()))]);
        let mut c=db.connect();c.batch("BEGIN").unwrap();
        journal::admit(&mut c,Plan{scope,task:&task,session,intent:&Object::new(),plan:&plan}).unwrap();
        c.query("INSERT INTO tasks(id,title,prompt,workspace_id,tenant_id,status) VALUES($1,'Executor','Review','w1','t1','pending')",&[Some(&task)]).unwrap();c.batch("COMMIT").unwrap();
        std::thread::scope(|threads| {
            let server=threads.spawn(||{
                for (index,(kind,value)) in [("services",service),("triggers",trigger)].into_iter().enumerate() {
                    let Value::Object(mut owned)=value else{panic!()};let Value::Object(mut metadata)=owned["metadata"].clone() else{panic!()};
                    let Value::String(name)=metadata["name"].clone() else{panic!()};
                    metadata.insert("uid".into(),Value::String(format!("uid-{index}")));metadata.insert("resourceVersion".into(),Value::String("1".into()));
                    metadata.insert("annotations".into(),Value::Object(Object::from([("codetether.run/provisioning-id".into(),Value::String(codetether_api::knative_worker::provision::session_operation(&codetether_api::knative_worker::Scope{namespace:"ns",tenant:"t1",workspace:"w1",session}).unwrap()))])));owned.insert("metadata".into(),Value::Object(metadata));
                    for step in 0..3 {
                        let (stream,_)=gateway.accept().unwrap();stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                        let request=codetether_api::http::read_request(&mut BufReader::new(&stream)).unwrap();
                        assert_eq!(request.method,if step==1{"POST"}else{"GET"});assert!(request.target.contains(kind));
                        assert_eq!(journal::inspect(config,scope).unwrap().unwrap()["phase"],Value::String("provisioning".into()));
                        let (status,body)=match step {0=>(404,format!(r#"{{"kind":"Status","reason":"NotFound","details":{{"name":"{name}","kind":"{kind}"}}}}"#)),1=>(201,"{}".into()),_=>(200,json::encode(&Value::Object(owned.clone())))};
                        write!(&stream,"HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
                    }
                }
                let (stream,_)=gateway.accept().unwrap();stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let request=codetether_api::http::read_request(&mut BufReader::new(&stream)).unwrap();
                assert_eq!(request.target,"/broker");assert_eq!(request.body,event.body().as_bytes());
                assert_eq!(journal::inspect(config,scope).unwrap().unwrap()["phase"],Value::String("publishing".into()));
                if !lost {write!(&stream,"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();}
            });
            let result=agent_trigger_execute::execute(config,scope,&client,&client,||true);
            if lost {assert_eq!(result,Err(Error::OutcomeUnknown));}else{assert_eq!(result,Ok(response.clone()));}
            server.join().unwrap();
        });
        let replay=agent_trigger_execute::execute(config,scope,&client,&client,||true);
        if lost {assert_eq!(replay,Err(Error::OutcomeUnknown));}else{assert_eq!(replay,Ok(response));}
        gateway.set_nonblocking(true).unwrap();assert!(gateway.accept().is_err());
        c.query("DELETE FROM agent_trigger_operations WHERE task_id=$1",&[Some(&task)]).unwrap();c.query("DELETE FROM tasks WHERE id=$1",&[Some(&task)]).unwrap();
    }
}

fn exercise_agent_trigger_admission<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
    use codetether_api::{json::{Object,Value},http::{Request,Header},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,conversations::access,postgres::{conversations::Database as Store,agent_trigger_admit::{self as admission,Admission},agent_trigger_input::Input,agent_trigger_operation::{self as journal,Scope},execution_claim::Error},routing};
    struct Identity;
    impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{Ok(Object::from([("user_id".into(),Value::String("trigger-admit-user".into())),("tenant_id".into(),Value::String("t1".into())),("roles".into(),Value::Array(vec![Value::String("admin".into())])),("auth_source".into(),Value::String("keycloak".into()))]))}}
    let config=&runtime.database;let mut c=db.connect();
    c.batch("INSERT INTO users(id,email,password_hash,tenant_id) VALUES('trigger-admit-user','trigger-admit@example.invalid','unused','t1'); INSERT INTO workspaces(id,name,path,tenant_id) VALUES('trigger-admit-workspace','Trigger','/trigger-admit','t1')").unwrap();
    let store=Store::from_config(config).unwrap();let workspace=access::authorize_workspace("trigger-admit-workspace",&Identity,&store,&runtime.opa,&runtime.roles).unwrap();
    let request=Request{method:"POST".into(),target:"/v1/agent/workspaces/trigger-admit-workspace/trigger".into(),headers:vec![Header{name:"content-type".into(),value:b"application/json".to_vec()}],body:br#"{"prompt":"Review this change","model":"provider/model","notify_email":"report@example.invalid","files":["src/main.rs"],"metadata":{"tenant_id":"forged","user_id":"forged","source":"forgejo-webhook","policy_decision":{"allowed":true}}}"#.to_vec(),trailers:vec![]};
    let input=Input::parse(&request).unwrap();let routing=routing::Config::default();let empty=Object::new();
    let call=|key:&str,task:&str,run:&str,authorize:&mut dyn FnMut()->bool| admission::admit(config,Admission{scope:Scope{tenant:"t1",user:"trigger-admit-user",workspace:workspace.id(),key},workspace:&workspace,task,session:"trigger-session",run,input:&input,routing:&routing,configuration:&empty,plan:&empty,now},authorize);
    let first=call("first","trigger-admit-first","trigger-admit-run",&mut ||true).unwrap();assert!(first.inserted);
    let replay=call("first","trigger-admit-unused","trigger-admit-unused-run",&mut ||true).unwrap();assert!(!replay.inserted);
    assert_eq!(replay.record["task_id"],Value::String("trigger-admit-first".into()));
    assert_eq!(c.query("SELECT t.metadata->>'source',t.metadata->>'tenant_id',t.metadata->>'user_id',(t.metadata?'policy_decision')::text,t.metadata->>'session_id',r.notify_email FROM tasks t JOIN task_runs r ON r.task_id=t.id WHERE t.id='trigger-admit-first'",&[]).unwrap().rows,vec![vec![Some("workspace-trigger".into()),Some("t1".into()),Some("trigger-admit-user".into()),Some("false".into()),Some("trigger-session".into()),Some("report@example.invalid".into())]]);
    let mut calls=0;assert!(matches!(call("revoked","trigger-admit-revoked","trigger-admit-revoked-run",&mut ||{calls+=1;calls==1}),Err(Error::Forbidden)));
    assert!(journal::inspect(config,Scope{tenant:"t1",user:"trigger-admit-user",workspace:workspace.id(),key:"revoked"}).unwrap().is_none());
    let raced=std::thread::scope(|threads|{
        let a=threads.spawn(||call("race","trigger-admit-race-a","trigger-admit-run-a",&mut ||true));
        let b=threads.spawn(||call("race","trigger-admit-race-b","trigger-admit-run-b",&mut ||true));
        vec![a.join().unwrap().unwrap().inserted,b.join().unwrap().unwrap().inserted]
    });assert_eq!(raced.iter().filter(|v|**v).count(),1);
    c.batch("CREATE FUNCTION reject_trigger_admission_run() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.task_id='trigger-admit-fail' THEN RAISE EXCEPTION 'test'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_trigger_admission_run BEFORE INSERT ON task_runs FOR EACH ROW EXECUTE FUNCTION reject_trigger_admission_run()").unwrap();
    assert!(call("fail","trigger-admit-fail","trigger-admit-fail-run",&mut ||true).is_err());
    c.batch("DROP TRIGGER reject_trigger_admission_run ON task_runs; DROP FUNCTION reject_trigger_admission_run()").unwrap();
    assert_eq!(c.query("SELECT count(*)::text FROM tasks WHERE id IN ('trigger-admit-revoked','trigger-admit-fail','trigger-admit-unused')",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert!(journal::inspect(config,Scope{tenant:"t1",user:"trigger-admit-user",workspace:workspace.id(),key:"fail"}).unwrap().is_none());
    exercise_agent_trigger_http(runtime, now, &Identity, &request);
    exercise_agent_trigger_queue(db,runtime,now,&Identity);
    exercise_workspace_agent_status(db,runtime,&Identity);
    exercise_session_worker_status(db,runtime,&Identity);
    assert_eq!(c.query("SELECT tenant_id,workspace_id FROM sessions WHERE id='trigger-session'",&[]).unwrap().rows,vec![vec![Some("t1".into()),Some("trigger-admit-workspace".into())]]);
    c.batch("DELETE FROM agent_trigger_operations WHERE user_id='trigger-admit-user'; DELETE FROM task_runs WHERE user_id='trigger-admit-user'; DELETE FROM tasks WHERE workspace_id='trigger-admit-workspace'; DELETE FROM workspaces WHERE id='trigger-admit-workspace'; DELETE FROM users WHERE id='trigger-admit-user'").unwrap();
}

fn exercise_agent_trigger_http<A>(runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp,identity:&impl codetether_api::policy::access::IdentityVerifier,original:&codetether_api::http::Request) {
    use codetether_api::{http::{self,Header,client::LocalClient},json::{self,Object,Value},postgres::{agent_trigger_config::Config,agent_trigger_http}};
    use std::{net::TcpListener,io::{BufReader,Write}};
fn fixture() -> Value {
    let service = r#"{"apiVersion":"serving.knative.dev/v1","kind":"Service","metadata":{"name":"codetether-session-SESSION_ID","namespace":"ns","labels":{"codetether.run/session":"SESSION_ID","codetether.run/tenant":"TENANT_ID","codetether.run/codebase":"CODEBASE_ID"}},"spec":{"template":{"spec":{"containers":[{"image":"worker:test"}]}}}}"#;
    let trigger = r#"{"apiVersion":"eventing.knative.dev/v1","kind":"Trigger","metadata":{"name":"trigger-session-SESSION_ID","namespace":"ns","labels":{"codetether.run/session":"SESSION_ID","codetether.run/tenant":"TENANT_ID"}},"spec":{"broker":"tasks","filter":{"attributes":{"type":"codetether.task.created","session":"SESSION_ID","tenant":"TENANT_ID"}},"subscriber":{"ref":{"apiVersion":"serving.knative.dev/v1","kind":"Service","name":"codetether-session-SESSION_ID"},"uri":"/task"}}}"#;
    let Value::Object(mut root)=json::parse(r#"{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"worker-template","namespace":"ns","uid":"uid-1","resourceVersion":"42"}}"#).unwrap() else{panic!()};
    root.insert(
        "data".into(),
        Value::Object(Object::from([
            (
                "service-template.json".into(),
                Value::String(service.into()),
            ),
            (
                "trigger-template.json".into(),
                Value::String(trigger.into()),
            ),
        ])),
    );
    Value::Object(root)
}

    let listener=TcpListener::bind("127.0.0.1:0").unwrap();
    let address=listener.local_addr().unwrap();
    let config=Config {kube:LocalClient::new(address,Duration::from_secs(2)).unwrap(),broker:LocalClient::new(address,Duration::from_secs(2)).unwrap(),namespace:"ns".into(),configmap:"worker-template".into(),broker_path:"/broker".into(),source:"a2a-server".into(),mount_path:"/workspace".into(),base_path:"/workspace/repos".into(),persistence:None};
    let copy_request=|r:&http::Request| http::Request{method:r.method.clone(),target:r.target.clone(),headers:r.headers.iter().map(|h|Header{name:h.name.clone(),value:h.value.clone()}).collect(),body:r.body.clone(),trailers:vec![]};
    let mut request=copy_request(original);request.headers.push(Header{name:"idempotency-key".into(),value:b"http-trigger-test".to_vec()});
    let server=std::thread::spawn(move || {
        let mut resources=std::collections::BTreeMap::<String,Value>::new();
        for index in 0..8 {
            let (stream,_)=listener.accept().unwrap();stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let req=http::read_request(&mut BufReader::new(&stream)).unwrap();
            let (status,body)=if index==0 {
                assert_eq!(req.target,"/api/v1/namespaces/ns/configmaps/worker-template");
                (200,json::encode(&fixture()))
            } else if req.target=="/broker" {
                assert_eq!(index,7);assert_eq!(req.method,"POST");
                let Value::Object(event)=json::parse(std::str::from_utf8(&req.body).unwrap()).unwrap() else {panic!()};
                assert_eq!(event["type"],Value::String("codetether.task.created".into()));
                assert_eq!(event["tenant"],Value::String("t1".into()));
                (202,String::new())
            } else if req.method=="POST" {
                let Value::Object(mut resource)=json::parse(std::str::from_utf8(&req.body).unwrap()).unwrap() else {panic!()};
                let Value::Object(mut metadata)=resource["metadata"].clone() else {panic!()};
                let Value::String(name)=metadata["name"].clone() else {panic!()};
                metadata.insert("uid".into(),Value::String(format!("uid-{index}")));metadata.insert("resourceVersion".into(),Value::String("1".into()));
                resource.insert("metadata".into(),Value::Object(metadata));resources.insert(format!("{}/{name}",req.target),Value::Object(resource));
                (201,"{}".into())
            } else if let Some(resource)=resources.get(&req.target) {(200,json::encode(resource))}
            else {let mut parts=req.target.rsplit('/');let name=parts.next().unwrap();let kind=parts.next().unwrap();(404,format!(r#"{{"kind":"Status","reason":"NotFound","details":{{"name":"{name}","kind":"{kind}"}}}}"#))};
            write!(&stream,"HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
        listener
    });
    let first=agent_trigger_http::handle(runtime,&request,identity,now,&config);
    assert_eq!(first.status,200,"{}",String::from_utf8_lossy(&first.body));
    let listener=server.join().unwrap();
    let replay=agent_trigger_http::handle(runtime,&request,identity,now,&config);
    assert_eq!(replay.status,200);assert_eq!(first.body,replay.body);
    let mut invalid=copy_request(&request);invalid.body=br#"{"prompt":"different"}"#.to_vec();
    assert_eq!(agent_trigger_http::handle(runtime,&invalid,identity,now,&config).status,409);
    invalid.body=br#"{"prompt":""}"#.to_vec();
    assert_eq!(agent_trigger_http::handle(runtime,&invalid,identity,now,&config).status,422);
    invalid=copy_request(&request);invalid.target="/v1/agent/workspaces/missing/trigger".into();
    assert_eq!(agent_trigger_http::handle(runtime,&invalid,identity,now,&config).status,403);
    listener.set_nonblocking(true).unwrap();assert!(listener.accept().is_err());
}

fn exercise_agent_trigger_queue<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp,identity:&impl codetether_api::policy::access::IdentityVerifier){
    use codetether_api::{http::{Request,Header},json::{self,Value},postgres::{agent_trigger_queue,execution_claim,worker_pending},conversations::worker_sync::WorkerIdentity};
    let mut c=db.connect();
    c.batch("INSERT INTO workers(worker_id,name,tenant_id,status) VALUES('trigger-queue-worker','queue-worker','t1','active'); UPDATE workspaces SET worker_id='trigger-queue-worker' WHERE id='trigger-admit-workspace'").unwrap();
    let mut request=Request{method:"POST".into(),target:"/v1/agent/workspaces/trigger-admit-workspace/trigger".into(),headers:vec![Header{name:"content-type".into(),value:b"application/json".to_vec()},Header{name:"idempotency-key".into(),value:b"queue-trigger".to_vec()}],body:br#"{"prompt":"Queued work","metadata":{"knative":true}}"#.to_vec(),trailers:vec![]};
    let first=agent_trigger_queue::handle(runtime,&request,identity,now);
    assert_eq!(first.status,200,"{}",String::from_utf8_lossy(&first.body));
    let replay=agent_trigger_queue::handle(runtime,&request,identity,now);assert_eq!(replay.status,200);assert_eq!(first.body,replay.body);
    let Value::Object(response)=json::parse(std::str::from_utf8(&first.body).unwrap()).unwrap() else{panic!()};
    let Value::String(task)=&response["task_id"] else{panic!()};
    assert_eq!(response["session_id"],Value::String(task.clone()));
    assert_eq!(response["knative"],Value::Bool(false));
    assert_eq!(c.query("SELECT t.metadata->>'knative',o.phase,o.status,(SELECT count(*)::text FROM task_runs r WHERE r.task_id=t.id) FROM tasks t JOIN agent_trigger_operations o ON o.task_id=t.id WHERE t.id=$1",&[Some(task)]).unwrap().rows,vec![vec![Some("false".into()),Some("queued".into()),Some("completed".into()),Some("1".into())]]);
    let worker=WorkerIdentity{id:"trigger-queue-worker".into(),tenant:"t1".into()};
    let Value::Object(ineligible)=worker_pending::read(&runtime.database,&worker,now).unwrap() else{panic!()};
    assert_eq!(ineligible["tasks"],Value::Array(vec![]));
    c.batch("UPDATE workers SET capabilities='[\"persistent\"]'::jsonb WHERE worker_id='trigger-queue-worker'").unwrap();
    let watch=|action:&str,method:&str,body:&str| {
        let request=Request{method:method.into(),target:format!("/v1/agent/workspaces/trigger-admit-workspace/watch/{action}"),headers:vec![Header{name:"content-type".into(),value:b"application/json".to_vec()}],body:body.as_bytes().to_vec(),trailers:vec![]};
        codetether_api::postgres::workspace_watch::handle(&request,identity,codetether_api::postgres::loop_http::Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},now)
    };
    assert_eq!(watch("start","POST",r#"{"interval":0}"#).status,422);
    assert_eq!(watch("start","POST",r#"{"interval":1.5}"#).status,422);
    assert_eq!(watch("stop","POST","").status,200);
    assert_eq!(execution_claim::claim(&runtime.database,&worker,task,60,now),Err(execution_claim::Error::Conflict));
    let Value::Object(paused)=worker_pending::read(&runtime.database,&worker,now).unwrap() else{panic!()};assert_eq!(paused["tasks"],Value::Array(vec![]));
    assert_eq!(watch("start","POST",r#"{"interval":7}"#).status,200);
    let status=watch("status","GET","");assert_eq!(status.status,200);
    let Value::Object(status)=json::parse(std::str::from_utf8(&status.body).unwrap()).unwrap() else{panic!()};assert_eq!(status["watch_mode"],Value::Bool(true));assert_eq!(status["interval"],Value::from(7_u64));
    // An externally queued task must not bypass a cleanup admitted earlier.
    c.batch("INSERT INTO knative_cleanup_operations(tenant_id,workspace_id,session_id,operation_key,namespace,service_uid,trigger_uid) VALUES('t1','trigger-admit-workspace','older-session','cleanup-test','workers','u1','u2')").unwrap();
    let Value::Object(blocked)=worker_pending::read(&runtime.database,&worker,now).unwrap() else {panic!()};
    assert_eq!(blocked["tasks"],Value::Array(vec![]));
    assert_eq!(execution_claim::claim(&runtime.database,&worker,task,60,now),Err(execution_claim::Error::Conflict));
    request.headers.last_mut().unwrap().value=b"queue-during-cleanup".to_vec();
    assert_eq!(agent_trigger_queue::handle(runtime,&request,identity,now).status,409);
    assert_eq!(c.query("SELECT count(*)::text FROM agent_trigger_operations WHERE operation_key='queue-during-cleanup'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    request.headers.last_mut().unwrap().value=b"queue-trigger".to_vec();
    c.batch("UPDATE knative_cleanup_operations SET phase='completed' WHERE operation_key='cleanup-test'").unwrap();
    let pending=worker_pending::read(&runtime.database,&worker,now).unwrap();
    let Value::Object(pending)=pending else{panic!()};let Value::Array(tasks)=&pending["tasks"] else{panic!()};
    assert!(tasks.iter().any(|v|matches!(v,Value::Object(t) if t.get("id")==Some(&Value::String(task.clone())))),"pending={tasks:?}; row={:?}",c.query("SELECT metadata::text,status,worker_id FROM tasks WHERE id=$1",&[Some(task)]).unwrap().rows);
    let foreign=WorkerIdentity{id:worker.id.clone(),tenant:"t2".into()};
    assert!(execution_claim::claim(&runtime.database,&foreign,task,60,now).is_err());
    execution_claim::claim(&runtime.database,&worker,task,60,now).unwrap();
    let Value::Object(pending)=worker_pending::read(&runtime.database,&worker,now).unwrap() else{panic!()};
    let Value::Array(tasks)=&pending["tasks"] else{panic!()};
    assert!(!tasks.iter().any(|v|matches!(v,Value::Object(t) if t.get("id")==Some(&Value::String(task.clone())))));
    assert_eq!(watch("stop","POST","").status,200);
    let status=watch("status","GET","");let Value::Object(status)=json::parse(std::str::from_utf8(&status.body).unwrap()).unwrap() else{panic!()};assert_eq!(status["watch_mode"],Value::Bool(false));assert_eq!(status["interval"],Value::from(7_u64));assert_eq!(status["running_tasks"],Value::from(1_u64));
    // Pausing new work must not terminate or prevent renewal of an owned run.
    execution_claim::claim(&runtime.database,&worker,task,60,now).unwrap();
    request.body=br#"{"prompt":"Changed"}"#.to_vec();assert_eq!(agent_trigger_queue::handle(runtime,&request,identity,now).status,409);
    request.body=br#"{"prompt":"Queued work","metadata":{"session_id":"missing"}}"#.to_vec();assert_eq!(agent_trigger_queue::handle(runtime,&request,identity,now).status,403);
    let reads=codetether_api::postgres::conversations::Database::from_config(&runtime.database).unwrap();
    let mut writes=codetether_api::postgres::conversations::Database::from_config(&runtime.database).unwrap();
    let mut endpoint=codetether_api::postgres::conversation_http::ResumeEndpoint{identity,opa:&runtime.opa,roles:&runtime.roles,reads:&reads,writes:&mut writes,workers:&runtime.workers,routing:&runtime.routing,local_bearer:None,local_runtime:None};
    let followup=Request{method:"POST".into(),target:"/v1/agent/workspaces/trigger-admit-workspace/message".into(),headers:vec![Header{name:"content-type".into(),value:b"application/json".to_vec()}],body:br#"{"message":"Remote followup"}"#.to_vec(),trailers:vec![]};
    let sent=codetether_api::postgres::workspace_message::handle(&followup,&mut endpoint,&runtime.database,now);assert_eq!(sent.status,200,"{}",String::from_utf8_lossy(&sent.body));
    assert_eq!(c.query("SELECT count(*)::text FROM session_messages WHERE session_id=$1 AND content='Remote followup'",&[Some(task)]).unwrap().rows,vec![vec![Some("1".into())]]);
    c.batch("DELETE FROM knative_cleanup_operations WHERE operation_key='cleanup-test'").unwrap();
    c.batch("UPDATE workspaces SET worker_id=NULL WHERE id='trigger-admit-workspace'; DELETE FROM workers WHERE worker_id='trigger-queue-worker'").unwrap();
}

fn exercise_workspace_agent_status<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,identity:&impl codetether_api::policy::access::IdentityVerifier){
    use codetether_api::{http::Request,json::{self,Value},postgres::{workspace_agent_status,loop_http::Services}};
    let mut c=db.connect();
    c.batch("INSERT INTO session_messages(id,session_id,role,content) SELECT 'status-message',session_id,'user','owned-message' FROM workspaces WHERE id='trigger-admit-workspace'; INSERT INTO workspaces(id,name,path,tenant_id) VALUES('foreign-status-workspace','Foreign','/foreign-status','t2'); INSERT INTO sessions(id,workspace_id,tenant_id) VALUES('foreign-status-session','foreign-status-workspace','t2'); INSERT INTO session_messages(id,session_id,role,content) VALUES('foreign-status-message','foreign-status-session','user','private-message')").unwrap();
    let mut request=Request{method:"GET".into(),target:"/v1/agent/workspaces/trigger-admit-workspace/status".into(),headers:vec![],body:vec![],trailers:vec![]};
    let read=|r:&Request|workspace_agent_status::handle(r,identity,Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles});
    let response=read(&request);assert_eq!(response.status,200);let body=String::from_utf8(response.body).unwrap();assert!(body.contains("owned-message"));assert!(!body.contains("private-message"));
    let Value::Object(value)=json::parse(&body).unwrap() else{panic!()};assert_ne!(value["session_id"],Value::Null);
    c.batch("UPDATE workspaces SET session_id='foreign-status-session' WHERE id='trigger-admit-workspace'").unwrap();
    let response=read(&request);assert_eq!(response.status,200);let Value::Object(value)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else{panic!()};assert_eq!(value["session_id"],Value::Null);assert_eq!(value["recent_messages"],Value::Array(vec![]));
    request.target="/v1/agent/workspaces/foreign-status-workspace/status".into();assert_eq!(read(&request).status,404);
    request.target="/v1/agent/workspaces/trigger-admit-workspace/status?unexpected=1".into();assert_eq!(read(&request).status,422);
    request.method="POST".into();assert_eq!(read(&request).status,405);
    c.batch("DELETE FROM workspaces WHERE id='foreign-status-workspace'").unwrap();
}

fn exercise_session_worker_status<A>(db: &Database, runtime: &codetether_api::postgres::conversation_runtime::Runtime<A>, identity: &impl codetether_api::policy::access::IdentityVerifier) {
    use codetether_api::{http::{self, Request, client::LocalClient}, json::{self,Value}, postgres::{session_worker_status::{self as status, Gateway}, loop_http::Services}};
    use std::{io::{BufReader, Write}, net::TcpListener};
    let mut request=Request{method:"GET".into(),target:"/v1/agent/sessions/trigger-session/worker-status".into(),headers:vec![],body:vec![],trailers:vec![]};
    let call=|r:&Request,g:Result<Option<&Gateway>,()>|status::handle(r,identity,Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},g);
    let response=call(&request,Ok(None));assert_eq!(response.status,200);
    let Value::Object(v)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else {panic!()};assert_eq!(v["status"],Value::String("disabled".into()));assert_eq!(v["workspace_id"],Value::String("trigger-admit-workspace".into()));
    request.method="POST".into();assert_eq!(call(&request,Ok(None)).status,405);request.method="GET".into();
    request.target.push_str("?tenant_id=t2");assert_eq!(call(&request,Ok(None)).status,422);request.target="/v1/agent/sessions/trigger-session/worker-status".into();
    let mut c=db.connect();c.batch("UPDATE sessions SET tenant_id='t2' WHERE id='trigger-session'").unwrap();assert_eq!(call(&request,Ok(None)).status,404);c.batch("UPDATE sessions SET tenant_id='t1' WHERE id='trigger-session'").unwrap();
    assert_eq!(call(&request,Err(())).status,503);
    for (code,tenant,expected,expected_state) in [(200,"t1",200,"ready"),(200,"t2",403,""),(404,"t1",200,"not_found"),(500,"t1",503,"")] {
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let gateway=Gateway{client:LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap(),namespace:"workers".into()};
        let server=std::thread::spawn(move || {
            let (mut stream,_)=listener.accept().unwrap();stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let r=http::read_request(&mut BufReader::new(&stream)).unwrap();assert_eq!(r.method,"GET");assert_eq!(r.target,"/apis/serving.knative.dev/v1/namespaces/workers/services/codetether-session-trigger-session");
            let body=format!(r#"{{"apiVersion":"serving.knative.dev/v1","kind":"Service","metadata":{{"name":"codetether-session-trigger-session","namespace":"workers","uid":"uid-1","resourceVersion":"1","generation":1,"labels":{{"codetether.run/session":"trigger-session","codetether.run/tenant":"{tenant}","codetether.run/codebase":"trigger-admit-workspace"}}}},"status":{{"observedGeneration":1,"conditions":[{{"type":"Ready","status":"True"}}],"url":"https://worker.example.invalid"}}}}"#);
            write!(stream,"HTTP/1.1 {code} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        });
        let response=call(&request,Ok(Some(&gateway)));server.join().unwrap();assert_eq!(response.status,expected,"{}",String::from_utf8_lossy(&response.body));
        if expected==200 {let Value::Object(v)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap() else{panic!()};assert_eq!(v["status"],Value::String(expected_state.into()));}
    }
}

fn exercise_knative_cleanup<A>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
 use codetether_api::{json::{Object,Value},postgres::{knative_cleanup::{self as gc,Scope,Plan,Phase},agent_trigger_operation as trigger,execution_claim::Error}};
 let mut c=db.connect();
 c.batch("INSERT INTO users(id,email,password_hash,tenant_id) VALUES('gc-user','gc@example.invalid','unused','t1'); INSERT INTO workspaces(id,name,path,tenant_id) VALUES('gc-workspace','GC','/gc','t1'); INSERT INTO sessions(id,workspace_id,tenant_id,created_at,updated_at,last_activity_at) VALUES('gc-session','gc-workspace','t1','2000-01-01','2000-01-01','2000-01-01')").unwrap();
 let gc_listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
 let gc_address=gc_listener.local_addr().unwrap().to_string();
 let scope=||Scope{tenant:"t1",workspace:"gc-workspace",session:"gc-session",key:"gc-key"};
 let plan=||Plan{orphan:false,kube_address:&gc_address,scope:scope(),namespace:"workers",service_uid:Some("service-uid"),trigger_uid:Some("trigger-uid"),idle_before:now};
 let empty=Object::new();
 let trigger_plan=||trigger::Plan{scope:trigger::Scope{tenant:"t1",workspace:"gc-workspace",user:"gc-user",key:"gc-trigger"},task:"gc-task",session:"gc-session",intent:&empty,plan:&empty};
 c.batch("BEGIN").unwrap();trigger::admit(&mut c,trigger_plan()).unwrap();c.batch("COMMIT").unwrap();
 assert!(matches!(gc::admit(&runtime.database,plan(),||true),Err(Error::Conflict)));
 c.batch("DELETE FROM agent_trigger_operations WHERE task_id='gc-task'; UPDATE sessions SET last_activity_at='2999-01-01' WHERE id='gc-session'").unwrap();
 assert!(matches!(gc::admit(&runtime.database,plan(),||true),Err(Error::Conflict)));
 c.batch("UPDATE sessions SET last_activity_at='2000-01-01' WHERE id='gc-session'").unwrap();
 let mut calls=0;assert!(matches!(gc::admit(&runtime.database,plan(),||{calls+=1;calls==1}),Err(Error::Forbidden)));
 assert_eq!(c.query("SELECT count(*)::text FROM knative_cleanup_operations WHERE workspace_id='gc-workspace'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
 c.batch("INSERT INTO interactive_session_operations(id,tenant_id,workspace_id,session_id) VALUES('gc-interactive','t1','gc-workspace','gc-session')").unwrap();
 assert!(matches!(gc::admit(&runtime.database,plan(),||true),Err(Error::Conflict)));
 c.batch("UPDATE interactive_session_operations SET status='uncertain' WHERE id='gc-interactive'").unwrap();
 assert!(matches!(gc::admit(&runtime.database,plan(),||true),Err(Error::Conflict)));
 // Termination bypasses age, but never unfinished interactive work.
 c.batch("UPDATE sessions SET worker_status='terminated',knative_service_name='codetether-session-gc-session',last_activity_at='2999-01-01' WHERE id='gc-session'").unwrap();
 assert!(matches!(gc::admit(&runtime.database,plan(),||true),Err(Error::Conflict)));
 c.batch("UPDATE interactive_session_operations SET status='completed' WHERE id='gc-interactive'").unwrap();
 {
  use std::io::{BufReader,Write};
  use codetether_api::{http::{self,client::LocalClient},postgres::knative_cleanup_discovery};
  let listener=gc_listener.try_clone().unwrap();let gateway=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
  let server=std::thread::spawn(move||{
   for index in 0..4 {
    let (group,kind,name,uid)=if index==2 {("eventing.knative.dev","Trigger","trigger-session-gc-session","trigger-uid")}else{("serving.knative.dev","Service","codetether-session-gc-session","service-uid")};
    let (mut stream,_)=listener.accept().unwrap();stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();let req=http::read_request(&mut BufReader::new(&stream)).unwrap();assert_eq!(req.method,"GET");
    let mut body=format!(r#"{{"apiVersion":"{group}/v1","kind":"{kind}","metadata":{{"name":"{name}","namespace":"workers","uid":"{uid}","resourceVersion":"42","generation":1,"creationTimestamp":"2999-01-01T00:00:00Z","labels":{{"codetether.run/session":"gc-session","codetether.run/tenant":"t1","codetether.run/codebase":"gc-workspace"}}}}}}"#);
    if index==0||index==3 {assert!(req.target.contains("?limit=128"));body=format!(r#"{{"apiVersion":"serving.knative.dev/v1","kind":"ServiceList","metadata":{{"resourceVersion":"42"}},"items":[{body}]}}"#);}else{assert!(req.target.ends_with(name));}
    write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
   }
  });
  let first=knative_cleanup_discovery::run(&runtime.database,&gateway,"t1","workers",now,1,||true).unwrap();assert_eq!(first.adopted,1);
  let replay=knative_cleanup_discovery::run(&runtime.database,&gateway,"t1","workers",now,1,||true).unwrap();assert_eq!(replay.adopted,0);assert_eq!(replay.skipped,1);
  server.join().unwrap();
  assert_eq!(c.query("SELECT trigger_uid,phase FROM knative_cleanup_operations WHERE workspace_id='gc-workspace'",&[]).unwrap().rows,vec![vec![Some("trigger-uid".into()),Some("admitted".into())]]);
  // Normalize the generated key for the state-transition fixture below.
  c.batch("UPDATE knative_cleanup_operations SET operation_key='gc-key' WHERE workspace_id='gc-workspace'").unwrap();
 }
 let first=gc::admit(&runtime.database,plan(),||true).unwrap();assert_eq!(first["phase"],Value::String("admitted".into()));
 assert_eq!(gc::admit(&runtime.database,plan(),||true).unwrap()["service_uid"],Value::String("service-uid".into()));
 let mut changed=plan();changed.service_uid=Some("replacement");assert!(matches!(gc::admit(&runtime.database,changed,||true),Err(Error::Conflict)));
 c.batch("BEGIN").unwrap();assert!(matches!(trigger::admit(&mut c,trigger_plan()),Err(Error::Conflict)));c.batch("ROLLBACK").unwrap();
 assert!(matches!(gc::advance(&runtime.database,scope(),Phase::Admitted,Phase::Completed),Err(Error::Invalid)));
 gc::advance(&runtime.database,scope(),Phase::Admitted,Phase::TriggerDeleting).unwrap();
 gc::mark_uncertain(&runtime.database,scope()).unwrap();
 assert!(matches!(gc::advance(&runtime.database,scope(),Phase::TriggerDeleting,Phase::TriggerAbsent),Err(Error::Conflict)));
 assert_eq!(gc::admit(&runtime.database,plan(),||true).unwrap()["uncertain"],Value::Bool(true));
 // Test-only reconciliation, after which each remaining CAS stage is checked.
 c.batch("UPDATE knative_cleanup_operations SET uncertain=false WHERE workspace_id='gc-workspace'").unwrap();
 for (a,b) in [(Phase::TriggerDeleting,Phase::TriggerAbsent),(Phase::TriggerAbsent,Phase::ServiceDeleting),(Phase::ServiceDeleting,Phase::Completed)]{gc::advance(&runtime.database,scope(),a,b).unwrap();}
 c.batch("BEGIN").unwrap();trigger::admit(&mut c,trigger_plan()).unwrap();c.batch("COMMIT").unwrap();
 // Restore idle eligibility for the independent deletion/recovery scenarios.
 c.batch("UPDATE sessions SET worker_status='ready',last_activity_at='2000-01-01' WHERE id='gc-session'").unwrap();
 // Exercise durable Trigger-before-Service deletion and read-only recovery.
 c.batch("DELETE FROM agent_trigger_operations WHERE task_id='gc-task'; DELETE FROM knative_cleanup_operations WHERE workspace_id='gc-workspace'").unwrap();
 gc::admit(&runtime.database,plan(),||true).unwrap();
 use codetether_api::{http::{self,client::LocalClient},postgres::knative_cleanup_execute::{execute,Outcome}};
 use std::{io::{BufReader,Write}};
 let resource=|trigger:bool| {
  let (group,kind,name,uid)=if trigger {("eventing.knative.dev","Trigger","trigger-session-gc-session","trigger-uid")} else {("serving.knative.dev","Service","codetether-session-gc-session","service-uid")};
  format!(r#"{{"apiVersion":"{group}/v1","kind":"{kind}","metadata":{{"name":"{name}","namespace":"workers","uid":"{uid}","resourceVersion":"42","labels":{{"codetether.run/session":"gc-session","codetether.run/tenant":"t1","codetether.run/codebase":"gc-workspace"}}}}}}"#)
 };
 let missing=|trigger:bool|format!(r#"{{"kind":"Status","reason":"NotFound","details":{{"name":"{}"}}}}"#,if trigger {"trigger-session-gc-session"} else {"codetether-session-gc-session"});
 let verify_orphan_lock=std::cell::Cell::new(false);
 let attempt_steps=|steps:Vec<(bool,&'static str,u16,String)>| {
  let listener=gc_listener.try_clone().unwrap();
  let client=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
  let server=std::thread::spawn(move||{
   for (trigger,method,status,body) in steps {
    let (mut stream,_)=listener.accept().unwrap();stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let req=http::read_request(&mut BufReader::new(&stream)).unwrap();assert_eq!(req.method,method);
    assert!(req.target.ends_with(if trigger {"/triggers/trigger-session-gc-session"} else {"/services/codetether-session-gc-session"}));
    if status!=0 {write!(stream,"HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();}
   }
  });
  let mut checks=0;
  let result=execute(&runtime.database,&client,scope(),now,||{
   checks+=1;
   if checks==2 && verify_orphan_lock.replace(false) {
    let mut contender=db.connect();contender.batch("SET lock_timeout='100ms'").unwrap();
    assert!(matches!(contender.query("INSERT INTO workspaces(id,name,path,tenant_id) VALUES('gc-workspace','Recreated','/gc','t1')",&[]),Err(codetether_api::postgres::Error::Server(code)) if &code==b"55P03"));
   }
   true
  });server.join().unwrap();result
 };
 let attempt=|trigger,steps:Vec<(&'static str,u16,String)>| attempt_steps(steps.into_iter().map(|(method,status,body)|(trigger,method,status,body)).collect());
 assert_eq!(attempt(true,vec![("GET",200,resource(true)),("DELETE",202,"{}".into()),("GET",404,missing(true))]).unwrap(),Outcome::Progress);
 assert!(matches!(attempt(false,vec![("GET",200,resource(false)),("DELETE",0,String::new())]),Err(Error::OutcomeUnknown)));
 assert_eq!(gc::admit(&runtime.database,plan(),||true).unwrap()["uncertain"],Value::Bool(true));
 assert_eq!(attempt(false,vec![("GET",200,resource(false))]).unwrap(),Outcome::Pending);
 assert_eq!(attempt(false,vec![("GET",404,missing(false))]).unwrap(),Outcome::Completed);
 assert_eq!(c.query("SELECT worker_status,knative_service_name FROM sessions WHERE id='gc-session'",&[]).unwrap().rows,vec![vec![Some("terminated".into()),None]]);
 assert_eq!(gc::admit(&runtime.database,plan(),||true).unwrap()["uncertain"],Value::Bool(false));
 // An absent Trigger is recorded explicitly, never as permission to delete a replacement.
 c.batch("DELETE FROM knative_cleanup_operations WHERE workspace_id='gc-workspace'").unwrap();
 let mut partial=plan();partial.trigger_uid=None;
 assert_eq!(gc::admit(&runtime.database,partial,||true).unwrap()["trigger_uid"],Value::Null);
 assert!(matches!(attempt(true,vec![("GET",200,resource(true))]),Err(Error::OutcomeUnknown)));
 assert_eq!(attempt(true,vec![("GET",404,missing(true))]).unwrap(),Outcome::Progress);
 // A replacement appearing between stages prevents any Service mutation.
 assert!(matches!(attempt(true,vec![("GET",200,resource(true))]),Err(Error::OutcomeUnknown)));
 assert_eq!(attempt_steps(vec![(true,"GET",404,missing(true)),(false,"GET",200,resource(false))]).unwrap(),Outcome::Pending);
 assert_eq!(attempt_steps(vec![(true,"GET",404,missing(true)),(false,"GET",404,missing(false))]).unwrap(),Outcome::Completed);
 // Database references discover workers whose Service is already absent.
 c.batch("DELETE FROM knative_cleanup_operations WHERE workspace_id='gc-workspace'; UPDATE sessions SET worker_status='terminated',knative_service_name='codetether-session-gc-session' WHERE id='gc-session'").unwrap();
 let gateway=LocalClient::new(gc_listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
 let references=|tenant|codetether_api::postgres::knative_cleanup_discovery::database_references(&runtime.database,&gateway,tenant,"workers",now,1,||true).unwrap();
 assert_eq!(references("t2").observed,0);
 c.batch("UPDATE interactive_session_operations SET status='active' WHERE id='gc-interactive'").unwrap();
 assert_eq!(references("t1").observed,0);
 c.batch("UPDATE interactive_session_operations SET status='completed' WHERE id='gc-interactive'").unwrap();
 let listener=gc_listener.try_clone().unwrap();let responses=vec![(404,missing(false)),(200,resource(true))];
 let discover=std::thread::spawn(move||{
  for (status,body) in responses {
   let(mut stream,_)=listener.accept().unwrap();stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
   let request=http::read_request(&mut BufReader::new(&stream)).unwrap();assert_eq!(request.method,"GET");
   write!(stream,"HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
  }
 });
 assert_eq!(references("t1").adopted,1);discover.join().unwrap();
 assert_eq!(references("t1").observed,0);
 c.batch("UPDATE knative_cleanup_operations SET operation_key='gc-key' WHERE workspace_id='gc-workspace'").unwrap();
 assert_eq!(c.query("SELECT service_uid,trigger_uid FROM knative_cleanup_operations WHERE workspace_id='gc-workspace'",&[]).unwrap().rows,vec![vec![None,Some("trigger-uid".into())]]);
 assert_eq!(attempt_steps(vec![(false,"GET",404,missing(false)),(true,"GET",200,resource(true)),(true,"DELETE",202,"{}".into()),(true,"GET",404,missing(true))]).unwrap(),Outcome::Progress);
 // A Service created after discovery is never deleted by a NULL-UID cleanup.
 assert!(matches!(attempt(false,vec![("GET",200,resource(false))]),Err(Error::OutcomeUnknown)));
 assert_eq!(attempt(false,vec![("GET",404,missing(false))]).unwrap(),Outcome::Completed);
 assert_eq!(c.query("SELECT knative_service_name FROM sessions WHERE id='gc-session'",&[]).unwrap().rows,vec![vec![None]]);
 // Orphans keep their resource identity, and never attach themselves to a recreated session.
 c.batch("DELETE FROM interactive_session_operations WHERE id='gc-interactive'; DELETE FROM knative_cleanup_operations WHERE workspace_id='gc-workspace'; DELETE FROM sessions WHERE id='gc-session'").unwrap();
 let orphan_plan=|| {let mut p=plan();p.orphan=true;p};
 let gateway=LocalClient::new(gc_listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
 let listener=gc_listener.try_clone().unwrap();let responses=vec![resource(false),resource(true)];
 let discover=std::thread::spawn(move||{
  for body in responses {
   let(mut stream,_)=listener.accept().unwrap();stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
   let request=http::read_request(&mut BufReader::new(&stream)).unwrap();assert_eq!(request.method,"GET");
   write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
  }
 });
 let adopted=codetether_api::postgres::knative_cleanup_legacy::admit(&runtime.database,&gateway,codetether_api::postgres::knative_cleanup_legacy::Candidate{orphan:true,scope:scope(),namespace:"workers",service_uid:Some("service-uid"),idle_before:now},||true).unwrap();
 discover.join().unwrap();assert_eq!(adopted["orphan"],Value::Bool(true));
 assert_eq!(gc::admit(&runtime.database,orphan_plan(),||true).unwrap()["orphan"],Value::Bool(true));
 assert!(matches!(gc::admit(&runtime.database,plan(),||true),Err(Error::Conflict)));
 c.batch("INSERT INTO sessions(id,workspace_id,tenant_id) VALUES('gc-session','gc-workspace','t1')").unwrap();
 let gateway=LocalClient::new(gc_listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
 assert!(matches!(execute(&runtime.database,&gateway,scope(),now,||true),Err(Error::Conflict)));
 c.batch("DELETE FROM sessions WHERE id='gc-session'; UPDATE workspaces SET tenant_id='t2' WHERE id='gc-workspace'").unwrap();
 assert!(matches!(execute(&runtime.database,&gateway,scope(),now,||true),Err(Error::Conflict)));
 c.batch("DELETE FROM workspaces WHERE id='gc-workspace'").unwrap();
 verify_orphan_lock.set(true);
 assert_eq!(attempt(true,vec![("GET",404,missing(true))]).unwrap(),Outcome::Progress);
 assert_eq!(attempt(false,vec![("GET",200,resource(false)),("DELETE",202,"{}".into()),("GET",404,missing(false))]).unwrap(),Outcome::Completed);
 assert!(!verify_orphan_lock.get());
 assert_eq!(c.query("SELECT count(*)::text FROM sessions WHERE id='gc-session'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
 c.batch("DELETE FROM interactive_session_operations WHERE id='gc-interactive'; DELETE FROM knative_cleanup_operations WHERE workspace_id='gc-workspace'; DELETE FROM agent_trigger_operations WHERE task_id='gc-task'; DELETE FROM workspaces WHERE id='gc-workspace'; DELETE FROM users WHERE id='gc-user'").unwrap();
}

fn exercise_knative_cleanup_cycle<A>(db:&Database,runtime:&mut codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
 use codetether_api::{http::{self,client::LocalClient},json::{self,Object,Value},postgres::knative_cleanup_cycle::{run,Options}};
 use std::{net::TcpListener,io::{BufReader,Write}};
 let listener=TcpListener::bind("127.0.0.1:0").unwrap();
 let gateway=LocalClient::new(listener.local_addr().unwrap(),Duration::from_secs(2)).unwrap();
 let mut c=db.connect();
 c.batch("INSERT INTO workspaces(id,name,path,tenant_id) VALUES('cycle-workspace','Cycle','/cycle','t1'); INSERT INTO sessions(id,workspace_id,tenant_id,created_at,updated_at,last_activity_at) VALUES('cycle-session','cycle-workspace','t1','2000-01-01','2000-01-01','2000-01-01')").unwrap();
 let plan=json::encode(&Value::Object(Object::from([("namespace".into(),Value::String("workers".into())),("kube_address".into(),Value::String(gateway.address().to_string()))])));
 c.query("INSERT INTO agent_trigger_operations(tenant_id,user_id,workspace_id,operation_key,task_id,session_id,intent,plan,status,phase,result,receipts) VALUES('t1','cycle-user','cycle-workspace','cycle-source','cycle-task','cycle-session','{}',$1::jsonb,'completed','published','{}','{\"provisioned\":{\"service_uid\":\"service-uid\",\"trigger_uid\":\"trigger-uid\"}}')",&[Some(&plan)]).unwrap();
 let options=|tenant|Options{tenant,namespace:"workers",idle_before:now,limit:1};
 assert_eq!(run(&runtime.database,&gateway,options("t2"),||true).unwrap().considered,0);
 // A recent terminated session is selected, but active work still excludes it.
 c.batch("UPDATE sessions SET worker_status='terminated',knative_service_name='codetether-session-cycle-session',last_activity_at='2999-01-01' WHERE id='cycle-session'").unwrap();
 c.batch("INSERT INTO interactive_session_operations(id,tenant_id,workspace_id,session_id) VALUES('cycle-interactive','t1','cycle-workspace','cycle-session')").unwrap();
 assert_eq!(run(&runtime.database,&gateway,options("t1"),||true).unwrap().considered,0);
 c.batch("DELETE FROM interactive_session_operations WHERE id='cycle-interactive'").unwrap();
 let server=std::thread::spawn(move||{
  for name in ["trigger-session-cycle-session","codetether-session-cycle-session"] {
   let (mut stream,_)=listener.accept().unwrap();stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
   let request=http::read_request(&mut BufReader::new(&stream)).unwrap();assert_eq!(request.method,"GET");assert!(request.target.ends_with(name));
   let body=format!(r#"{{"kind":"Status","reason":"NotFound","details":{{"name":"{name}"}}}}"#);
   write!(stream,"HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
  }
 });
 let first=run(&runtime.database,&gateway,options("t1"),||true).unwrap();assert_eq!(first.admitted,1);assert_eq!(first.progressed,1);
 let other=LocalClient::new("127.0.0.1:1".parse().unwrap(),Duration::from_secs(1)).unwrap();
 assert_eq!(run(&runtime.database,&other,options("t1"),||true).unwrap().considered,0);
 assert!(matches!(codetether_api::postgres::knative_cleanup_execute::execute(&runtime.database,&other,codetether_api::postgres::knative_cleanup::Scope{tenant:"t1",workspace:"cycle-workspace",session:"cycle-session",key:"gc-cycle-task"},now,||true),Err(codetether_api::postgres::execution_claim::Error::Conflict)));
 // A session reactivated between stages must regain the normal idle requirement.
 c.batch("UPDATE sessions SET worker_status='ready' WHERE id='cycle-session'").unwrap();
 assert_eq!(run(&runtime.database,&gateway,options("t1"),||true).unwrap().considered,0);
 assert!(matches!(codetether_api::postgres::knative_cleanup_execute::execute(&runtime.database,&gateway,codetether_api::postgres::knative_cleanup::Scope{tenant:"t1",workspace:"cycle-workspace",session:"cycle-session",key:"gc-cycle-task"},now,||true),Err(codetether_api::postgres::execution_claim::Error::Conflict)));
 c.batch("UPDATE sessions SET worker_status='terminated' WHERE id='cycle-session'").unwrap();
 // If the session and workspace disappear, the existing journal becomes orphan cleanup.
 c.batch("DELETE FROM sessions WHERE id='cycle-session'; DELETE FROM workspaces WHERE id='cycle-workspace'").unwrap();
 // Recovery must use the durable cleanup record even without provisioning history.
 c.batch("DELETE FROM agent_trigger_operations WHERE task_id='cycle-task'").unwrap();
 let second=run(&runtime.database,&gateway,options("t1"),||true).unwrap();assert_eq!(second.admitted,0);assert_eq!(second.completed,1);
 server.join().unwrap();
 assert_eq!(run(&runtime.database,&gateway,options("t1"),||true).unwrap().considered,0);
 struct ServiceIdentity;
 impl codetether_api::policy::access::IdentityVerifier for ServiceIdentity {
  fn verify(&self)->Result<Object,codetether_api::protocol::rpc::tasks::AccessError>{Ok(Object::from([("user_id".into(),Value::String("gc-service".into())),("tenant_id".into(),Value::String("t2".into())),("roles".into(),Value::Array(vec![Value::String("admin".into())])),("auth_source".into(),Value::String("keycloak".into()))]))}
 }
 runtime.start_cleanup_worker(std::sync::Arc::new(ServiceIdentity),codetether_api::postgres::knative_cleanup_worker::Options{discover_legacy:false,interval:Duration::from_secs(3600),initial_delay:Duration::ZERO,idle_age:Duration::from_secs(86400),limit:1,namespace:"workers".into()},gateway.clone()).unwrap();
 let deadline=std::time::Instant::now()+Duration::from_secs(5);
 while runtime.loops.cleanup_status().unwrap().unwrap().cycles==0 {assert!(std::time::Instant::now()<deadline);std::thread::sleep(Duration::from_millis(5));}
 let status=runtime.loops.cleanup_status().unwrap().unwrap();assert_eq!(status.error,None);assert_eq!(status.last.unwrap().considered,0);
 runtime.loops.stop_cleanup().unwrap();assert!(runtime.loops.cleanup_status().unwrap().is_none());
 c.batch("DELETE FROM knative_cleanup_operations WHERE workspace_id='cycle-workspace'; DELETE FROM agent_trigger_operations WHERE task_id='cycle-task'; DELETE FROM workspaces WHERE id='cycle-workspace'").unwrap();
}

fn exercise_stuck_tasks<A:codetether_api::postgres::conversation_runtime::Authenticate>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
 use codetether_api::{http::Request,json::{self,Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{stuck_tasks,loop_http::Services}};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity {fn verify(&self)->Result<Object,AccessError>{Ok(Object::from([("user_id".into(),Value::String("inspection-user".into())),("tenant_id".into(),Value::String(self.0.into())),("roles".into(),Value::Array(vec![Value::String("viewer".into())])),("auth_source".into(),Value::String("keycloak".into()))]))}}
 let mut c=db.connect();
 c.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status,started_at,metadata) VALUES('stuck-a','t1','First','Hidden prompt','running','1900-01-01','{\"attempts\":2}'),('stuck-b','t1','Second','Hidden prompt','running','1900-01-01','{\"attempts\":\"bad\"}'),('stuck-foreign','t2','Foreign','Hidden prompt','running','1899-01-01','{}'),('stuck-done','t1','Completed','Hidden prompt','completed','1898-01-01','{}')").unwrap();
 let request=|query:&str|Request{method:"GET".into(),target:format!("{}{query}",stuck_tasks::PATH),headers:vec![],body:vec![],trailers:vec![]};
 assert_eq!(runtime.handle(&request(""),now).unwrap().status,401);
 let call=|query:&str|stuck_tasks::handle(&request(query),&Identity("t1"),Services{database:&runtime.database,opa:&runtime.opa,roles:&runtime.roles},now);
 let decode=|r:codetether_api::http::Response| {assert_eq!(r.status,200,"{}",String::from_utf8_lossy(&r.body));let Value::Object(v)=json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap()else{panic!()};v};
 let first=decode(call("?limit=1"));assert_eq!(first["count"],Value::from(1_u64));assert_eq!(first["has_more"],Value::Bool(true));
 let Value::Array(tasks)=&first["tasks"]else{panic!()};let Value::Object(task)=&tasks[0]else{panic!()};assert_eq!(task["id"],Value::String("stuck-a".into()));assert_eq!(task["attempts"],Value::from(2_u64));assert!(!task.contains_key("prompt"));
 let second=decode(call("?limit=1&offset=1"));let Value::Array(tasks)=&second["tasks"]else{panic!()};let Value::Object(task)=&tasks[0]else{panic!()};assert_eq!(task["id"],Value::String("stuck-b".into()));assert_eq!(task["attempts"],Value::from(1_u64));
 for query in ["?tenant_id=t2","?limit=0","?timeout_seconds=0","?timeout_seconds=604801","?limit=1&limit=2"]{assert_eq!(call(query).status,422);}
 c.batch("UPDATE tasks SET error=repeat('x',70000) WHERE id='stuck-a'").unwrap();assert_eq!(call("?limit=1").status,413);
 c.batch("DELETE FROM tasks WHERE id IN ('stuck-a','stuck-b','stuck-foreign','stuck-done')").unwrap();
}

fn exercise_task_requeue<A:codetether_api::postgres::conversation_runtime::Authenticate>(db:&Database,runtime:&codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
 use codetether_api::{http::{Request,Header},json::{self,Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{task_requeue,execution_finish}};
 struct Identity(&'static str);
 impl IdentityVerifier for Identity {fn verify(&self)->Result<Object,AccessError>{Ok(Object::from([("user_id".into(),Value::String("requeue-user".into())),("tenant_id".into(),Value::String("requeue-tenant".into())),("roles".into(),Value::Array(vec![Value::String(self.0.into())])),("auth_source".into(),Value::String("keycloak".into()))]))}}
 let mut c=db.connect();
 c.batch("INSERT INTO tenants(id,realm_name,billing_model) VALUES('requeue-tenant','requeue-realm','subscription'); INSERT INTO users(id,email,password_hash,tenant_id) VALUES('requeue-user','requeue@example.invalid','unused','requeue-tenant'); INSERT INTO workers(worker_id,name,tenant_id,status) VALUES('requeue-worker','Retry worker','requeue-tenant','active'); INSERT INTO workspaces(id,name,path,tenant_id) VALUES('requeue-workspace','Retry','/retry','requeue-tenant'); INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,status,worker_id,metadata) VALUES('manual-retry','requeue-tenant','requeue-workspace','Retry','Prompt','running','requeue-worker','{\"attempts\":1}'),('manual-legacy','requeue-tenant',NULL,'Legacy','Prompt','failed',NULL,'{}'); INSERT INTO task_runs(id,task_id,tenant_id,user_id,status,lease_owner,lease_expires_at,started_at,priority,model_ref,notify_email,task_timeout_seconds,checkpoint) VALUES('manual-old','manual-retry','requeue-tenant','requeue-user','running','requeue-worker',now()+interval '1 hour',now(),7,'provider:model','requeue@example.invalid',3600,'{\"step\":1}')").unwrap();
 let request=|task:&str,key:&str|Request{method:"POST".into(),target:format!("/v1/agent/tasks/{task}/requeue"),headers:vec![Header{name:"idempotency-key".into(),value:key.as_bytes().to_vec()}],body:vec![],trailers:vec![]};
 let call=|task:&str,key:&str,role|task_requeue::handle(runtime,&request(task,key),&Identity(role),now);
 assert_eq!(runtime.handle(&request("manual-retry","one"),now).unwrap().status,401);
 assert_eq!(call("manual-retry","one","viewer").status,403);
 assert_eq!(call("not-owned","one","admin").status,404);
 c.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status,metadata) VALUES('manual-foreign','t2','Foreign','Secret','failed','{}'),('manual-invalid','requeue-tenant','Invalid','Prompt','failed','{\"attempts\":\"bad\"}'); INSERT INTO knative_cleanup_operations(tenant_id,workspace_id,session_id,operation_key,namespace,service_uid,trigger_uid) VALUES('requeue-tenant','requeue-workspace','fence','fence','workers','service','trigger')").unwrap();
 assert_eq!(call("manual-foreign","foreign","admin").status,404);
 assert_eq!(call("manual-invalid","invalid","admin").status,422);
 assert_eq!(call("manual-retry","fenced","admin").status,409);
 c.batch("DELETE FROM knative_cleanup_operations WHERE tenant_id='requeue-tenant'").unwrap();
 struct Revoked(std::cell::Cell<u32>);
 impl IdentityVerifier for Revoked {fn verify(&self)->Result<Object,AccessError>{let n=self.0.get();self.0.set(n+1);if n==0{Identity("admin").verify()}else{Err(AccessError::Unauthenticated)}}}
 assert_eq!(task_requeue::handle(runtime,&request("manual-retry","revoked"),&Revoked(std::cell::Cell::new(0)),now).status,403);
 assert_eq!(c.query("SELECT status FROM task_runs WHERE id='manual-old'",&[]).unwrap().rows,vec![vec![Some("running".into())]]);
 assert_eq!(c.query("SELECT count(*)::text FROM task_requeue_operations WHERE tenant_id='requeue-tenant'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
 let response=call("manual-retry","one","admin");assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
 let Value::Object(receipt)=json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()else{panic!()};let Value::String(run)=&receipt["run_id"]else{panic!()};
 assert_ne!(run,"manual-old");
 assert_eq!(c.query("SELECT status,worker_id,metadata->>'attempts' FROM tasks WHERE id='manual-retry'",&[]).unwrap().rows,vec![vec![Some("pending".into()),None,Some("2".into())]]);
 assert_eq!(c.query("SELECT status,lease_owner,lease_expires_at FROM task_runs WHERE id='manual-old'",&[]).unwrap().rows,vec![vec![Some("cancelled".into()),None,None]]);
 assert_eq!(c.query("SELECT user_id,priority::text,model_ref,notify_email,task_timeout_seconds::text,checkpoint FROM task_runs WHERE id=$1",&[Some(run)]).unwrap().rows,vec![vec![Some("requeue-user".into()),Some("7".into()),Some("provider:model".into()),Some("requeue@example.invalid".into()),Some("3600".into()),None]]);
 assert_eq!(json::parse(std::str::from_utf8(&call("manual-retry","one","admin").body).unwrap()).unwrap(),Value::Object(receipt.clone()));
 assert_eq!(call("manual-retry","two","admin").status,409);
 assert_eq!(call("manual-legacy","one","admin").status,409);
 assert_eq!(call("manual-legacy","legacy","admin").status,200);
 // Even after another run has started, the revoked run cannot complete this task.
 c.query("UPDATE tasks SET status='running',worker_id='requeue-worker' WHERE id='manual-retry'",&[]).unwrap();
 let worker=codetether_api::conversations::worker_sync::WorkerIdentity{id:"requeue-worker".into(),tenant:"requeue-tenant".into()};
 let completion=execution_finish::Completion{task:"manual-retry",run:"manual-old",status:"completed",result:Some("stale"),error:None};
 assert!(matches!(execution_finish::finish(&runtime.database,&worker,&completion,now),Err(codetether_api::postgres::execution_claim::Error::Conflict)));
 // Replaying the request also leaves the newly running task untouched.
 assert_eq!(json::parse(std::str::from_utf8(&call("manual-retry","one","admin").body).unwrap()).unwrap(),Value::Object(receipt.clone()));
 assert_eq!(c.query("SELECT status FROM tasks WHERE id='manual-retry'",&[]).unwrap().rows,vec![vec![Some("running".into())]]);
 c.batch("DELETE FROM task_requeue_operations WHERE tenant_id='requeue-tenant'; DELETE FROM task_runs WHERE tenant_id='requeue-tenant'; DELETE FROM tasks WHERE tenant_id='requeue-tenant' OR id='manual-foreign'; DELETE FROM workspaces WHERE id='requeue-workspace'; DELETE FROM workers WHERE worker_id='requeue-worker'; DELETE FROM users WHERE id='requeue-user'; DELETE FROM tenants WHERE id='requeue-tenant'").unwrap();
}

fn exercise_stuck_recovery<A:codetether_api::postgres::conversation_runtime::Authenticate>(db:&Database,runtime:&mut codetether_api::postgres::conversation_runtime::Runtime<A>,now:&codetether_api::timestamp::Timestamp){
 use codetether_api::{http::Request,json::{Object,Value},policy::access::IdentityVerifier,protocol::rpc::tasks::AccessError,postgres::{stuck_recovery as recovery,execution_claim::Error}};
 let mut c=db.connect();
 c.batch("INSERT INTO tenants(id,realm_name,billing_model) VALUES('recovery-tenant','recovery-realm','subscription'); INSERT INTO workers(worker_id,name,tenant_id,status,last_seen) VALUES('recovery-stale','Stale','recovery-tenant','active','2000-01-01'),('recovery-live','Live','recovery-tenant','active','2999-01-01'); INSERT INTO tasks(id,tenant_id,title,prompt,status,worker_id,started_at,updated_at,metadata) VALUES('recovery-retry','recovery-tenant','Retry','Prompt','running','recovery-stale','2000-01-01','2000-01-01','{}'),('recovery-exhausted','recovery-tenant','Exhausted','Prompt','running','recovery-stale','2000-01-01','2000-01-01','{\"attempts\":3}'),('recovery-alive','recovery-tenant','Alive','Prompt','running','recovery-live','2000-01-01','2000-01-01','{}'),('recovery-lease','recovery-tenant','Lease','Prompt','running','recovery-stale','2000-01-01','2000-01-01','{}'),('recovery-resume','recovery-tenant','Resume','Prompt','running','recovery-stale','2000-01-01','2000-01-01','{}'); INSERT INTO task_runs(id,task_id,tenant_id,status,lease_owner,lease_expires_at) VALUES('recovery-live-run','recovery-lease','recovery-tenant','running','recovery-stale','2999-01-01')").unwrap();
 c.query("INSERT INTO task_runs(id,task_id,tenant_id,status,lease_owner,lease_expires_at,started_at,last_heartbeat_at,task_timeout_seconds,checkpoint,checkpoint_seq,resume_attempt) VALUES('recovery-checkpoint','recovery-resume','recovery-tenant','running','recovery-stale',$1::timestamptz-interval '1 second',$1::timestamptz-interval '600 seconds',$1::timestamptz-interval '600 seconds',3600,'{\"step\":7}',7,2)",&[Some(&now.isoformat())]).unwrap();
 c.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status,worker_id,started_at,updated_at) VALUES('recovery-missing-worker','recovery-tenant','Missing worker','Prompt','running',NULL,'2000-01-01','2000-01-01')").unwrap();
 let options=recovery::Options::default();
 let candidates=recovery::candidates(&runtime.database,"recovery-tenant",now,&options).unwrap();assert!(candidates.contains(&"recovery-retry".into()));assert!(!candidates.contains(&"recovery-alive".into()));
 let checks=std::cell::Cell::new(0);
 assert!(matches!(recovery::recover(&runtime.database,"recovery-tenant","recovery-retry",now,&options,||{let n=checks.get();checks.set(n+1);n==0}),Err(Error::Forbidden)));
 assert_eq!(c.query("SELECT count(*)::text FROM task_runs WHERE task_id='recovery-retry'",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
 assert!(recovery::recover(&runtime.database,"t2","recovery-retry",now,&options,||true).unwrap().is_none());
 assert!(recovery::recover(&runtime.database,"recovery-tenant","recovery-alive",now,&options,||true).unwrap().is_none());
 assert!(recovery::recover(&runtime.database,"recovery-tenant","recovery-lease",now,&options,||true).unwrap().is_none());
 let missing=recovery::recover(&runtime.database,"recovery-tenant","recovery-missing-worker",now,&options,||true).unwrap().unwrap();assert!(!missing.failed);
 let retried=recovery::recover(&runtime.database,"recovery-tenant","recovery-retry",now,&options,||true).unwrap().unwrap();assert!(!retried.failed);assert!(!retried.resumed);
 assert!(recovery::recover(&runtime.database,"recovery-tenant","recovery-retry",now,&options,||true).unwrap().is_none());
    c.batch("UPDATE tasks SET metadata=metadata || '{\"notify_email\":\"recovery@example.test\"}'::jsonb WHERE id='recovery-exhausted'").unwrap();
    let checks = std::cell::Cell::new(0);
    assert!(matches!(
        recovery::recover(
            &runtime.database,
            "recovery-tenant",
            "recovery-exhausted",
            now,
            &options,
            || {
                let n = checks.get();
                checks.set(n + 1);
                n == 0
            }
        ),
        Err(Error::Forbidden)
    ));
    assert_eq!(
        c.query(
            "SELECT count(*)::text FROM task_runs WHERE task_id='recovery-exhausted'",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Some("0".into())]]
    );
 let exhausted=recovery::recover(&runtime.database,"recovery-tenant","recovery-exhausted",now,&options,||true).unwrap().unwrap();assert!(exhausted.failed);
    assert!(
        recovery::recover(
            &runtime.database,
            "recovery-tenant",
            "recovery-exhausted",
            now,
            &options,
            || true
        )
        .unwrap()
        .is_none()
    );
    let failed_runs = c
        .query(
            "SELECT id FROM task_runs WHERE task_id='recovery-exhausted' AND status='failed'",
            &[],
        )
        .unwrap()
        .rows;
    assert_eq!(failed_runs.len(), 1);
    let claim = codetether_api::postgres::notifications::claim(
        &runtime.database,
        "recovery-tenant",
        failed_runs[0][0].as_ref().unwrap(),
        codetether_api::postgres::notifications::Channel::Email,
        now,
    )
    .unwrap()
    .unwrap();
    assert_eq!(claim.destination(), "recovery@example.test");
    assert_eq!(
        claim.payload().get("status"),
        Some(&Value::String("failed".into()))
    );
    // A needs-input delivery must not suppress the later terminal failure.
    use codetether_api::postgres::notifications::{self, Channel, Outcome as Delivery};
    for state in ["none", "sent", "pending"] {
        let task = format!("recovery-notify-{state}");
        let run = format!("recovery-notify-run-{state}");
        c.query("INSERT INTO tasks(id,tenant_id,title,prompt,status,started_at,updated_at,metadata) VALUES($1,'recovery-tenant','Notify','Prompt','running','2000-01-01','2000-01-01','{\"attempts\":3,\"notify_email\":\"fallback@example.test\"}')", &[Some(&task)]).unwrap();
        c.query("INSERT INTO task_runs(id,task_id,tenant_id,status,notify_email,notify_webhook_url,notification_status,webhook_status) VALUES($1,$2,'recovery-tenant','needs_input',$3,'https://example.test/hook',$4,$4)", &[Some(&run),Some(&task),if state == "none" {None} else {Some("original@example.test")},Some(if state == "sent" {"sent"} else {"none"})]).unwrap();
        let previous = if state == "pending" {
            Some(notifications::claim(&runtime.database,"recovery-tenant",&run,Channel::Email,now).unwrap().unwrap())
        } else {None};
        c.query("UPDATE task_runs SET status='running',tenant_id=CASE WHEN $2='none' THEN NULL ELSE tenant_id END WHERE id=$1", &[Some(&run),Some(state)]).unwrap();
        assert!(recovery::recover(&runtime.database,"recovery-tenant",&task,now,&options,||true).unwrap().unwrap().failed);
        if let Some(previous) = previous {
            assert!(matches!(notifications::validate(&runtime.database,&previous,now),Err(Error::Conflict)));
            assert!(matches!(notifications::finish(&runtime.database,&previous,Delivery::Sent,now),Err(Error::Conflict)));
        }
        for channel in [Channel::Email,Channel::Webhook] {
            let claim=notifications::claim(&runtime.database,"recovery-tenant",&run,channel,now).unwrap().unwrap();
            assert_eq!(claim.payload().get("status"),Some(&Value::String("failed".into())));
            if channel == Channel::Email {
                assert_eq!(claim.destination(),if state == "none" {"fallback@example.test"} else {"original@example.test"});
            }
            notifications::finish(&runtime.database,&claim,Delivery::Sent,now).unwrap();
            assert!(notifications::claim(&runtime.database,"recovery-tenant",&run,channel,now).unwrap().is_none());
        }
        assert!(recovery::recover(&runtime.database,"recovery-tenant",&task,now,&options,||true).unwrap().is_none());
        assert_eq!(c.query("SELECT count(*)::text FROM task_runs WHERE task_id=$1",&[Some(&task)]).unwrap().rows,vec![vec![Some("1".into())]]);
    }
 let resumed=recovery::recover(&runtime.database,"recovery-tenant","recovery-resume",now,&options,||true).unwrap().unwrap();assert!(resumed.resumed);assert!(!resumed.failed);
 assert_eq!(c.query("SELECT checkpoint_seq::text,resume_attempt::text,(started_at IS NOT NULL)::text FROM task_runs WHERE task_id='recovery-resume' AND status='queued'",&[]).unwrap().rows,vec![vec![Some("7".into()),Some("3".into()),Some("true".into())]]);
 assert_eq!(c.query("SELECT status,lease_owner FROM task_runs WHERE id='recovery-checkpoint'",&[]).unwrap().rows,vec![vec![Some("cancelled".into()),None]]);
 struct Identity;
 impl IdentityVerifier for Identity{fn verify(&self)->Result<Object,AccessError>{Ok(Object::from([("user_id".into(),Value::String("recovery-user".into())),("tenant_id".into(),Value::String("recovery-tenant".into())),("roles".into(),Value::Array(vec![Value::String("admin".into())])),("auth_source".into(),Value::String("keycloak".into()))]))}}
 let request=Request{method:"POST".into(),target:recovery::PATH.into(),headers:vec![],body:vec![],trailers:vec![]};
 assert_eq!(runtime.handle(&request,now).unwrap().status,401);
 assert_eq!(recovery::handle(runtime,&request,&Identity,now).status,200);
 // Exercise the owned timer. The fixture publisher fails deliberately, so
 // health must show the delivery error while recovery remains committed.
 c.batch("INSERT INTO tasks(id,tenant_id,title,prompt,status,started_at,updated_at) VALUES('recovery-timer','recovery-tenant','Timer','Prompt','running','2000-01-01','2000-01-01')").unwrap();
 runtime.start_reaper_worker(std::sync::Arc::new(Identity),codetether_api::postgres::reaper_worker::Options{interval:Duration::from_secs(3600),initial_delay:Duration::ZERO,recovery:Default::default()}).unwrap();
 let deadline=std::time::Instant::now()+Duration::from_secs(10);
 loop {let health=runtime.loops.reaper_health("recovery-tenant").unwrap().unwrap();if health["cycles"]!=Value::from(0_u64){assert_eq!(health["running"],Value::Bool(true));assert_eq!(health["active"],Value::Bool(false));assert_eq!(health["status"],Value::String("error".into()));break;}assert!(std::time::Instant::now()<deadline);std::thread::sleep(Duration::from_millis(10));}
 assert_eq!(c.query("SELECT status FROM tasks WHERE id='recovery-timer'",&[]).unwrap().rows,vec![vec![Some("pending".into())]]);
 assert!(runtime.loops.reaper_health("t2").unwrap().is_none());
 let health_request=Request{method:"GET".into(),target:codetether_api::postgres::reaper_health::PATH.into(),headers:vec![],body:vec![],trailers:vec![]};
 assert_eq!(runtime.handle(&health_request,now).unwrap().status,401);
 let health=codetether_api::postgres::reaper_health::handle(runtime,&health_request,&Identity);assert_eq!(health.status,200);
 runtime.loops.stop_reaper("recovery-tenant").unwrap();assert!(runtime.loops.reaper_health("recovery-tenant").unwrap().is_none());
 c.batch("DELETE FROM task_runs WHERE tenant_id='recovery-tenant'; DELETE FROM tasks WHERE tenant_id='recovery-tenant'; DELETE FROM workers WHERE tenant_id='recovery-tenant'; DELETE FROM tenants WHERE id='recovery-tenant'").unwrap();
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; durable terminal comments"]
fn forgejo_terminal_delivery_recovers_without_reposting() {
    use codetether_api::{forgejo::comments::TerminalComment, postgres::{forgejo_terminal::{self, Destination},forgejo_transcript::Binding,execution_claim::Error,usage},json::{self,Value,Object}};
    let db=Database::start_transport(true);
    let config=usage::Config{endpoint:db.endpoint(),password:None,user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    codetether_api::migrations::run(codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),&codetether_api::migrations::bundled()).unwrap();
    let mut setup=db.connect();
    setup.batch(r#"INSERT INTO tenants(id,realm_name) VALUES('terminal-tenant','terminal');
        INSERT INTO tasks(id,tenant_id,title,prompt,status,metadata) VALUES
        ('terminal-task','terminal-tenant','T','P','failed','{"source":"forgejo-webhook","repo":"owner/repo","forgejo_agent_task_id":7,"issue_number":9}');"#).unwrap();
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address=listener.local_addr().unwrap();
    let d=Destination{binding:Binding{tenant:"terminal-tenant",task:"terminal-task",repository:"owner/repo",remote_task:7},address,issue:9};
    let comment=TerminalComment::new("terminal-task","Task failed").unwrap();
    let body=comment.body().to_owned();
    let server=std::thread::spawn(move || {
        // First attempt: POST response lost/ambiguous. Second: absent, no POST.
        // Third: observed remote comment, then terminating empty page.
        for (method,status,payload) in [
            ("GET",200,Value::Array(vec![])),
            ("POST",500,Value::Object(Object::new())),
            ("GET",200,Value::Array(vec![])),
            ("GET",200,Value::Array(vec![Value::Object(Object::from([("id".into(),91_u64.into()),("body".into(),Value::String(body))]))])),
            ("GET",200,Value::Array(vec![])),
        ] {
            let (socket,_)=listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader=std::io::BufReader::new(socket);
            let request=codetether_api::http::read_request(&mut reader).unwrap();
            assert_eq!(request.method,method);
            let payload=json::encode(&payload);
            write!(reader.get_mut(),"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\n\r\n{payload}",payload.len()).unwrap();
        }
    });
    // Denied authorization persists nothing and performs no network I/O.
    assert!(matches!(forgejo_terminal::deliver(&config,&d,"synthetic",&comment,|_|Err(Error::Forbidden)),Err(Error::Forbidden)));
    assert_eq!(setup.query("SELECT count(*)::text FROM forgejo_terminal_deliveries",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert!(matches!(forgejo_terminal::deliver(&config,&d,"synthetic",&comment,|_|Ok(())),Err(Error::OutcomeUnknown)));
    assert_eq!(setup.query("SELECT state FROM forgejo_terminal_deliveries",&[]).unwrap().rows,vec![vec![Some("posting".into())]]);
    // Changed content cannot reuse the same delivery identity.
    let changed=TerminalComment::new("terminal-task","Changed").unwrap();
    assert!(matches!(forgejo_terminal::deliver(&config,&d,"synthetic",&changed,|_|Ok(())),Err(Error::Conflict)));
    assert!(matches!(forgejo_terminal::deliver(&config,&d,"synthetic",&comment,|_|Ok(())),Err(Error::OutcomeUnknown)));
    assert_eq!(forgejo_terminal::deliver(&config,&d,"synthetic",&comment,|_|Ok(())).unwrap(),91);
    server.join().unwrap();
    // Confirmed receipt replays without a listener or another remote request.
    assert_eq!(forgejo_terminal::deliver(&config,&d,"synthetic",&comment,|_|Ok(())).unwrap(),91);
    assert_eq!(setup.query("SELECT state,comment_id::text FROM forgejo_terminal_deliveries",&[]).unwrap().rows,vec![vec![Some("delivered".into()),Some("91".into())]]);
    setup.batch("UPDATE tasks SET metadata=metadata || '{\"temporal_orchestrated\":true}'::jsonb WHERE id='terminal-task'").unwrap();
    assert!(matches!(forgejo_terminal::deliver(&config,&d,"synthetic",&comment,|_|Ok(())),Err(Error::Forbidden)));
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; durable Temporal signals"]
fn temporal_signal_retry_preserves_identity_payload_and_execution() {
    use codetether_api::{temporal::TerminalSignal,postgres::{temporal_signals::{self,Destination},usage,execution_claim::Error},json::{self,Value}};
    let db=Database::start_transport(true);
    let config=usage::Config{endpoint:db.endpoint(),password:None,user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    codetether_api::migrations::run(codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),&codetether_api::migrations::bundled()).unwrap();
    let mut setup=db.connect();
    setup.batch(r#"INSERT INTO tenants(id,realm_name) VALUES('signal-tenant','signals');
        INSERT INTO tasks(id,tenant_id,title,prompt,status,metadata) VALUES('signal-task','signal-tenant','T','P','failed','{"source":"forgejo-webhook","repo":"owner/repo","forgejo_agent_task_id":7,"workflow_stage":"review","temporal_orchestrated":true,"session_id":"session","pr_head_sha":"abc","pr_number":9}');"#).unwrap();
    let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address=listener.local_addr().unwrap();
    let d=Destination{tenant:"signal-tenant",repository:"owner/repo",remote_task:7,address,namespace:"default",run_id:"11111111-1111-4111-8111-111111111111"};
    let mut signal=TerminalSignal{task_id:"signal-task",stage:"review",status:"failed",session_id:"session",verdict:"",head_sha:"abc",pull_request_number:9,review_owner:false};
    let server=std::thread::spawn(move || {
        let mut first=None;
        for status in [503,200] {
            let (socket,_)=listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader=std::io::BufReader::new(socket);
            let request=codetether_api::http::read_request(&mut reader).unwrap();
            assert_eq!(request.target,"/api/v1/namespaces/default/workflows/forgejo-agent-task-7/signal/task_terminal");
            let Value::Object(body)=json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap() else {panic!()};
            let Value::Object(execution)=&body["workflow_execution"] else {panic!()};
            assert_eq!(execution["run_id"],Value::String("11111111-1111-4111-8111-111111111111".into()));
            if let Some(first)=&first {assert_eq!(&request.body,first);} else {first=Some(request.body);}
            write!(reader.get_mut(),"HTTP/1.1 {status} Response\r\nContent-Length: 2\r\n\r\n{{}}").unwrap();
        }
    });
    assert!(matches!(temporal_signals::deliver(&config,&d,"synthetic",&signal,|_|Err(Error::Forbidden)),Err(Error::Forbidden)));
    assert_eq!(setup.query("SELECT count(*)::text FROM temporal_terminal_signals",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
    assert!(matches!(temporal_signals::deliver(&config,&d,"synthetic",&signal,|_|Ok(())),Err(Error::OutcomeUnknown)));
    let before=setup.query("SELECT request_id,state FROM temporal_terminal_signals",&[]).unwrap().rows;
    assert_eq!(before[0][1].as_deref(),Some("pending"));
    signal.verdict="BLOCKED";
    assert!(matches!(temporal_signals::deliver(&config,&d,"synthetic",&signal,|_|Ok(())),Err(Error::Conflict)));
    signal.verdict="";
    temporal_signals::deliver(&config,&d,"synthetic",&signal,|_|Ok(())).unwrap();
    server.join().unwrap();
    // Accepted receipts replay locally but still require current authorization.
    temporal_signals::deliver(&config,&d,"synthetic",&signal,|_|Ok(())).unwrap();
    assert!(matches!(temporal_signals::deliver(&config,&d,"synthetic",&signal,|_|Err(Error::Forbidden)),Err(Error::Forbidden)));
    let after=setup.query("SELECT request_id,state FROM temporal_terminal_signals",&[]).unwrap().rows;
    assert_eq!(after.len(),1);assert_eq!(after[0][0],before[0][0]);assert_eq!(after[0][1].as_deref(),Some("accepted"));
    setup.batch("UPDATE tasks SET status='running' WHERE id='signal-task'").unwrap();
    assert!(matches!(temporal_signals::deliver(&config,&d,"synthetic",&signal,|_|Ok(())),Err(Error::Conflict)));
}

#[test]
#[ignore = "requires Docker and local postgres:16-alpine image; atomic review admission"]
fn forgejo_review_admission_is_atomic_scoped_and_deduplicated() {
    use codetether_api::{postgres::{forgejo_review_admission::{self as review,Scope,Options},usage,execution_claim::Error},forgejo::pull_request::PullRequest,timestamp::Timestamp};
    let db=Database::start_transport(true);
    let config=usage::Config{endpoint:db.endpoint(),password:None,user:"postgres".into(),database:"postgres".into(),timeout:Duration::from_secs(5)};
    codetether_api::migrations::run(codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),&codetether_api::migrations::bundled()).unwrap();
    let mut c=db.connect();
    c.batch(r#"INSERT INTO tenants(id,realm_name,billing_model) VALUES('review-t','review','subscription'),('foreign','foreign','subscription');
        INSERT INTO users(id,email,password_hash,tenant_id) VALUES('review-u','review@example.test','unused','review-t');
        INSERT INTO workspaces(id,name,path,tenant_id) VALUES('review-w','Review','/review','review-t');
        INSERT INTO workers(worker_id,name,tenant_id) VALUES('review-worker','Review','review-t');
        INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,status,metadata) VALUES('review-parent','review-t','review-w','Code','P','completed','{"source":"forgejo-webhook","repo":"owner/repo","pr_number":9,"workspace_id":"review-w","workflow_stage":"code","target_worker_id":"review-worker","target_agent_name":"reviewer","required_capabilities":["git"],"forgejo_agent_task_id":7}');"#).unwrap();
    let scope=Scope{tenant:"review-t",user:"review-u",parent:"review-parent",repository:"owner/repo"};
    let options=Options{model:"provider:model",priority:7,timeout:3600};
    let pr=PullRequest{number:9,open:true,head_sha:"1234567890123456789012345678901234567890".into(),branch:"work".into(),title:"PR".into(),body:"body".into(),url:"https://forgejo.example/pr/9".into()};
    let now=Timestamp::now_naive_utc().unwrap();
    let calls=std::cell::Cell::new(0);
    assert!(matches!(review::admit(&config,&scope,&pr,&options,&now,|_,_|{let n=calls.get();calls.set(n+1);if n==0 {Ok(())}else{Err(Error::Forbidden)}}),Err(Error::Forbidden)));
    assert_eq!(c.query("SELECT (SELECT count(*) FROM forgejo_review_admissions)::text,(SELECT count(*) FROM task_runs)::text",&[]).unwrap().rows,vec![vec![Some("0".into()),Some("0".into())]]);
    // Admission stops when billing or user quota denies new work.
    c.batch("UPDATE tenants SET billing_model='prepaid',token_balance_micro_cents=0 WHERE id='review-t'").unwrap();
    assert!(matches!(review::admit(&config,&scope,&pr,&options,&now,|_,_|Ok(())),Err(Error::Forbidden)));
    c.batch("UPDATE tenants SET billing_model='subscription' WHERE id='review-t'; UPDATE users SET tasks_limit=0 WHERE id='review-u'").unwrap();
    assert!(matches!(review::admit(&config,&scope,&pr,&options,&now,|_,_|Ok(())),Err(Error::Forbidden)));
    c.batch("UPDATE users SET tasks_limit=100 WHERE id='review-u'; UPDATE workers SET tenant_id='foreign' WHERE worker_id='review-worker'").unwrap();
    assert!(matches!(review::admit(&config,&scope,&pr,&options,&now,|_,_|Ok(())),Err(Error::Forbidden)));
    c.batch("UPDATE workers SET tenant_id='review-t' WHERE worker_id='review-worker'").unwrap();
    let results=std::thread::scope(|threads|{
        let jobs:Vec<_>=(0..2).map(|_|threads.spawn(||review::admit(&config,&scope,&pr,&options,&now,|_,_|Ok(())).unwrap())).collect();
        jobs.into_iter().map(|j|j.join().unwrap()).collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|r|r.created).count(),1);
    assert_eq!(results[0].task.id(),results[1].task.id());assert_eq!(results[0].run_id,results[1].run_id);
    assert_eq!(c.query("SELECT status,model_ref,priority::text,task_timeout_seconds::text,target_agent_name,required_capabilities::text FROM task_runs",&[]).unwrap().rows,vec![vec![Some("queued".into()),Some("provider:model".into()),Some("7".into()),Some("3600".into()),Some("reviewer".into()),Some("[\"git\"]".into())]]);
    let changed=Options{model:"provider:other",priority:7,timeout:3600};
    assert!(matches!(review::admit(&config,&scope,&pr,&changed,&now,|_,_|Ok(())),Err(Error::Conflict)));
    c.batch("UPDATE workspaces SET tenant_id='foreign' WHERE id='review-w'").unwrap();
    assert!(matches!(review::admit(&config,&scope,&pr,&options,&now,|_,_|Ok(())),Err(Error::Forbidden)));
}
