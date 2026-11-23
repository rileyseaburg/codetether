use super::*;
use codetether_api::{
    http,
    json::{self, Object, Value},
    postgres::usage,
    timestamp::Timestamp,
};
use std::{
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

struct Process(std::process::Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Gateway {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Gateway {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take()
            && let Err(error) = thread.join()
            && !std::thread::panicking()
        {
            std::panic::resume_unwind(error);
        }
    }
}
fn write_json(path: &std::path::Path, value: Value) {
    fs::write(path, json::encode(&value)).unwrap();
}
fn wait_for(mut check: impl FnMut() -> bool, log: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(25);
    while !check() {
        assert!(
            Instant::now() < deadline,
            "{}",
            fs::read_to_string(log).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
pub fn exercise() {
    let db = Database::start_transport(true);
    let config = usage::Config {
        endpoint: db.endpoint(),
        password: None,
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    codetether_api::migrations::run(
        codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),
        &codetether_api::migrations::bundled(),
    )
    .unwrap();
    let mut c = db.connect();
    c.batch(r#"INSERT INTO tenants(id,realm_name) VALUES('cron-tenant','test');
        INSERT INTO workspaces(id,tenant_id,name,path) VALUES('cron-space','cron-tenant','GitHub','/github');
        INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,status) VALUES('host-task','cron-tenant','cron-space','Working','Work','running');
        INSERT INTO task_runs(id,task_id,tenant_id,status,started_at,task_progress) VALUES('host-run','host-task','cron-tenant','running',NOW()-interval '1 minute','{"progress_pct":50,"status_message":"Compiling"}');
        INSERT INTO github_review_admissions(tenant_id,parent_task_id,parent_run_id,task_id,run_id,workspace_id,installation_id,repository,metadata)
        VALUES('cron-tenant','parent','parent-run','host-task','host-run','cron-space',7,'owner/repo',
        '{"source":"github-app","repo":"owner/repo","workspace_id":"cron-space","target_agent_name":"safe-worker","model_ref":"model","github_installation_id":7,"pr_number":42,"workflow_stage":"review"}');"#).unwrap();

    // Issue progress needs no commit SHA. Mutable task/run fields cannot redirect it.
    c.batch(r#"UPDATE tasks SET metadata='{"repo":"attacker/repo","pr_number":999}' WHERE id='host-task';
        UPDATE task_runs SET github_issue_url='https://github.com/attacker/repo/issues/999' WHERE id='host-run';"#).unwrap();
    let binding = codetether_api::postgres::github_inbox::Binding {
        tenant: "cron-tenant",
        installation: 7,
        repository: "owner/repo",
        workspace: "cron-space",
        worker: "safe-worker",
        model: "model",
    };
    use codetether_api::postgres::{execution_claim::Error, github_progress, github_status_task};
    let now = Timestamp::now_naive_utc().unwrap();
    let mut authorized = 0;
    let progress = github_progress::prepare(&config, &binding, "host-task", 300, &now, |_| {
        authorized += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(authorized, 2);
    assert_eq!(progress.number, 42);
    assert!(progress.body.contains("50%"));
    assert!(matches!(
        github_status_task::prepare(&config, &binding, "host-task", |_| Ok(())),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        github_progress::prepare(&config, &binding, "host-task", 300, &now, |_| Err(
            Error::Forbidden
        )),
        Err(Error::Forbidden)
    ));
    let foreign = codetether_api::postgres::github_inbox::Binding {
        tenant: "foreign",
        ..binding
    };
    assert!(matches!(
        github_progress::prepare(&config, &foreign, "host-task", 300, &now, |_| Ok(())),
        Err(Error::Forbidden)
    ));

    // Ephemeral signing key exists only in this test directory; production uses Vault.
    let key_path = db.dir.join("app-key.pem");
    let generated=Command::new("node").args(["-e",r#"const c=require('crypto'),f=require('fs');const k=c.generateKeyPairSync('rsa',{modulusLength:2048});f.writeFileSync(process.argv[1],k.privateKey.export({format:'pem',type:'pkcs8'}));process.stdout.write(JSON.stringify(k.publicKey.export({format:'jwk'})));"#]).arg(&key_path).output().unwrap();
    assert!(generated.status.success());
    let public = json::parse(std::str::from_utf8(&generated.stdout).unwrap()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let posts = Arc::new(AtomicUsize::new(0));
    let exchanges = Arc::new(AtomicUsize::new(0));
    let published = posts.clone();
    let exchanged = exchanges.clone();
    let thread = std::thread::spawn(move || {
        while !stopped.load(Ordering::SeqCst) {
            let socket = match listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = std::io::BufReader::new(socket);
            let request = http::read_request(&mut reader).unwrap();
            assert_eq!(request.method, "POST");
            let Value::Object(mut body) =
                json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
            else {
                panic!()
            };
            let (status, response) = match request.target.as_str() {
                "/v1/transit/sign/app" => {
                    assert_eq!(
                        request.header_values("X-Vault-Token").collect::<Vec<_>>(),
                        vec![b"synthetic-vault-token".as_slice()]
                    );
                    assert!(request.header_values("Authorization").next().is_none());
                    assert_eq!(body["hash_algorithm"], Value::String("sha2-256".into()));
                    assert_eq!(
                        body["signature_algorithm"],
                        Value::String("pkcs1v15".into())
                    );
                    let Value::String(input) = &body["input"] else {
                        panic!()
                    };
                    let mut signer=Command::new("node").args(["-e",r#"const c=require('crypto'),f=require('fs');let b='';process.stdin.on('data',x=>b+=x);process.stdin.on('end',()=>process.stdout.write(c.sign('RSA-SHA256',Buffer.from(b,'base64'),f.readFileSync(process.argv[1])).toString('base64')));"#])
                        .arg(&key_path).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
                    signer
                        .stdin
                        .take()
                        .unwrap()
                        .write_all(input.as_bytes())
                        .unwrap();
                    let output = signer.wait_with_output().unwrap();
                    assert!(output.status.success());
                    let signature = String::from_utf8(output.stdout).unwrap();
                    (
                        200,
                        json::parse(&format!(
                            r#"{{"data":{{"signature":"vault:v1:{signature}"}}}}"#
                        ))
                        .unwrap(),
                    )
                }
                "/app/installations/7/access_tokens" => {
                    let headers = request.header_values("Authorization").collect::<Vec<_>>();
                    assert_eq!(headers.len(), 1);
                    let jwt = std::str::from_utf8(headers[0])
                        .unwrap()
                        .strip_prefix("Bearer ")
                        .unwrap();
                    let mut verifier=Command::new("node").args(["-e",r#"const c=require('crypto'),f=require('fs');let b='';process.stdin.on('data',x=>b+=x);process.stdin.on('end',()=>{const p=b.split('.');if(p.length!==3||!c.verify('RSA-SHA256',Buffer.from(p[0]+'.'+p[1]),c.createPublicKey(f.readFileSync(process.argv[1])),Buffer.from(p[2],'base64url')))process.exit(1);process.stdout.write(Buffer.from(p[1],'base64url'));});"#])
                        .arg(&key_path).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
                    verifier
                        .stdin
                        .take()
                        .unwrap()
                        .write_all(jwt.as_bytes())
                        .unwrap();
                    let verified = verifier.wait_with_output().unwrap();
                    assert!(verified.status.success());
                    let Value::Object(claims) =
                        json::parse(std::str::from_utf8(&verified.stdout).unwrap()).unwrap()
                    else {
                        panic!()
                    };
                    assert_eq!(claims["iss"], Value::String("Iv1.example".into()));
                    assert_eq!(
                        body["repositories"],
                        Value::Array(vec![Value::String("repo".into())])
                    );
                    exchanged.fetch_add(1, Ordering::SeqCst);
                    let now = Timestamp::now_naive_utc().unwrap();
                    let epoch = Timestamp::from_epoch_seconds(0.0).unwrap();
                    let expires = Timestamp::from_epoch_seconds(
                        now.elapsed_utc_micros(&epoch) as f64 / 1_000_000.0 + 3600.0,
                    )
                    .unwrap();
                    let expiry = codetether_api::timestamp::ProtoTimestamp::from_stored(&expires)
                        .unwrap()
                        .as_str()
                        .to_owned();
                    (
                        201,
                        Value::Object(Object::from([
                            (
                                "token".into(),
                                Value::String("synthetic-installation-token".into()),
                            ),
                            ("expires_at".into(), Value::String(expiry)),
                        ])),
                    )
                }
                "/repos/owner/repo/issues/42/comments" => {
                    assert_eq!(
                        request.header_values("Authorization").collect::<Vec<_>>(),
                        vec![b"Bearer synthetic-installation-token".as_slice()]
                    );
                    let Value::String(text) = &body["body"] else {
                        panic!()
                    };
                    assert!(text.contains("50%"), "{text}");
                    assert!(text.contains("Compiling"), "{text}");
                    published.fetch_add(1, Ordering::SeqCst);
                    body.insert("id".into(), Value::from(1201u64));
                    body.insert(
                        "issue_url".into(),
                        Value::String("https://api.github.com/repos/owner/repo/issues/42".into()),
                    );
                    body.insert(
                        "html_url".into(),
                        Value::String(
                            "https://github.com/owner/repo/issues/42#issuecomment-1201".into(),
                        ),
                    );
                    (201, Value::Object(body))
                }
                other => panic!("unexpected request {other}"),
            };
            let response = json::encode(&response);
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                response.len()
            )
            .unwrap();
        }
    });
    let _gateway = Gateway {
        stop,
        thread: Some(thread),
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let opa_addr = listener.local_addr().unwrap();
    drop(listener);
    let mut opa = Process(
        Command::new("opa")
            .args([
                "run",
                "--server",
                "--addr",
                &opa_addr.to_string(),
                "--log-level",
                "error",
            ])
            .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policies"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let opa_client = codetether_api::policy::Opa::new(opa_addr).unwrap();
    let log = db.dir.join("host.log");
    wait_for(
        || {
            assert!(opa.0.try_wait().unwrap().is_none());
            opa_client
                .evaluate(codetether_api::policy::Rule::Access, &Object::new())
                .is_ok()
        },
        &log,
    );
    let Value::Object(fixture) =
        json::parse(include_str!("../fixtures/keycloak-cron.json")).unwrap()
    else {
        panic!()
    };
    let Value::Object(tokens) = &fixture["tokens"] else {
        panic!()
    };
    let service = db.dir.join("service-token");
    let rotate = |name: &str| {
        let Value::String(value) = &tokens[name] else {
            panic!()
        };
        let temp = db.dir.join("service-new");
        fs::write(&temp, value).unwrap();
        fs::rename(temp.clone(), &service).unwrap();
    };
    rotate("valid");
    let vault = db.dir.join("vault-token");
    fs::write(&vault, "synthetic-vault-token").unwrap();
    let webhook = db.dir.join("webhook.json");
    write_json(&webhook,json::parse(&format!(r#"{{"app_slug":"codetether","signing_secret_file":{},"service_token_file":{},"repositories":[{{"tenant_id":"cron-tenant","installation_id":7,"repository":"owner/repo","workspace_id":"cron-space","worker":"safe-worker","model":"model"}}]}}"#,json::encode(&Value::String(db.dir.join("unused-webhook-secret").to_str().unwrap().into())),json::encode(&Value::String(service.to_str().unwrap().into())))).unwrap());
    let credentials = db.dir.join("credentials.json");
    write_json(&credentials,json::parse(&format!(r#"{{"github_address":"{address}","client_id":"Iv1.example","public_jwk":{},"transit_address":"{address}","transit_token_file":{},"transit_mount":"transit","transit_key":"app","transit_version":1,"repositories":[{{"tenant_id":"cron-tenant","workspace_id":"cron-space","repository":"owner/repo","installation_id":7}}]}}"#,json::encode(&public),json::encode(&Value::String(vault.to_str().unwrap().into())))).unwrap());
    let host = db.dir.join("host.json");
    write_json(&host,json::parse(&format!(r#"{{"webhook_file":{},"credential_file":{},"interval_seconds":1,"batch_size":1,"auto_merge":false,"publisher":"off","progress_interval_seconds":3600}}"#,json::encode(&Value::String(webhook.to_str().unwrap().into())),json::encode(&Value::String(credentials.to_str().unwrap().into())))).unwrap());
    let mut command = Command::new(env!("CARGO_BIN_EXE_codetether-api"));
    command.env_clear();
    configure_application(&mut command, &db.dir);
    fs::write(
        db.dir.join("application-jwks.json"),
        json::encode(&fixture["jwks"]),
    )
    .unwrap();
    command
        .args(["--listen", "127.0.0.1:0"])
        .env(
            "DATABASE_URL",
            format!("postgresql://postgres@{}/postgres", db.tcp.unwrap()),
        )
        .env("OPA_ADDR", opa_addr.to_string())
        .env("CODETETHER_GITHUB_WORKER_FILE", &host);
    command
        .stdout(Stdio::null())
        .stderr(fs::File::create(&log).unwrap());
    let mut server = Process(command.spawn().unwrap());
    wait_for(
        || {
            assert!(
                server.0.try_wait().unwrap().is_none(),
                "{}",
                fs::read_to_string(&log).unwrap()
            );
            c.query(
                "SELECT count(*)::text FROM github_comment_publications WHERE state='sent'",
                &[],
            )
            .unwrap()
            .rows[0][0]
                .as_deref()
                == Some("1")
        },
        &log,
    );
    assert_eq!(posts.load(Ordering::SeqCst), 1);
    rotate("expired");
    wait_for(
        || {
            fs::read_to_string(&log)
                .unwrap()
                .contains("GitHub worker halted: service_identity Forbidden")
        },
        &log,
    );
    assert_eq!(posts.load(Ordering::SeqCst), 1);
    drop(server);
    rotate("valid");
    command.stderr(fs::File::create(&log).unwrap());
    let mut server = Process(command.spawn().unwrap());
    wait_for(
        || {
            assert!(
                server.0.try_wait().unwrap().is_none(),
                "{}",
                fs::read_to_string(&log).unwrap()
            );
            exchanges.load(Ordering::SeqCst) >= 2
        },
        &log,
    );
    // Let the restarted worker pass its progress scan, then revoke and await its
    // next cycle. The durable publication ledger must suppress a second POST.
    std::thread::sleep(Duration::from_millis(1200));
    rotate("expired");
    wait_for(
        || {
            fs::read_to_string(&log)
                .unwrap()
                .contains("GitHub worker halted: service_identity Forbidden")
        },
        &log,
    );
    assert_eq!(posts.load(Ordering::SeqCst), 1);
    drop(server);
}
