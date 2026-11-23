//! Explicit configuration and ownership of the native GitHub workflow workers.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    github_worker::{Options, Repository, Worker},
    github_workflow,
};
use crate::{
    github::{installation_token, publisher_mode::Mode, webhook_config, workspace_credentials},
    http::{Header, Request},
    json::{self, Object, Value},
    vault_transit::Signer,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

struct Job {
    options: Options,
    signer: Signer,
    service_token: PathBuf,
}
pub struct Config {
    jobs: Vec<Job>,
}
fn text<'a>(o: &'a Object, key: &str) -> Result<&'a str, ()> {
    match o.get(key) {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control) =>
        {
            Ok(s)
        }
        _ => Err(()),
    }
}
fn number(o: &Object, key: &str, min: u64, max: u64) -> Result<u64, ()> {
    match o.get(key) {
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n >= min && *n <= max)
            .ok_or(()),
        _ => Err(()),
    }
}
impl Config {
    pub fn from_env() -> Result<Option<Self>, String> {
        let Some(path) = std::env::var_os("CODETETHER_GITHUB_WORKER_FILE") else {
            return Ok(None);
        };
        Self::load(Path::new(&path)).map(Some)
    }
    pub fn load(path: &Path) -> Result<Self, String> {
        let result = crate::forgejo::config::read(path, 131072)
            .and_then(|raw| Self::parse(&raw, crate::forgejo::config::read));
        result.map_err(|_| "invalid GitHub worker configuration".into())
    }
    fn parse(
        raw: &str,
        mut read: impl FnMut(&Path, u64) -> Result<String, ()>,
    ) -> Result<Self, ()> {
        let Value::Object(o) = json::parse(raw).map_err(|_| ())? else {
            return Err(());
        };
        let fields = [
            "webhook_file",
            "credential_file",
            "interval_seconds",
            "batch_size",
            "auto_merge",
            "publisher",
            "progress_interval_seconds",
        ];
        if o.len() != fields.len() || o.keys().any(|k| !fields.contains(&k.as_str())) {
            return Err(());
        }
        let interval = Duration::from_secs(number(&o, "interval_seconds", 1, 3600)?);
        let batch_size = number(&o, "batch_size", 1, 32)? as u32;
        let Some(Value::Bool(auto_merge)) = o.get("auto_merge") else {
            return Err(());
        };
        let publisher = match text(&o, "publisher")? {
            "off" => Mode::Off,
            "checks" => Mode::Checks,
            "statuses" => Mode::Statuses,
            _ => return Err(()),
        };
        let progress_interval_seconds = match o.get("progress_interval_seconds") {
            Some(Value::Null) => None,
            _ => Some(number(&o, "progress_interval_seconds", 60, 3600)? as u32),
        };
        let webhook_path = Path::new(text(&o, "webhook_file")?);
        let credential_path = Path::new(text(&o, "credential_file")?);
        if !webhook_path.is_absolute() || !credential_path.is_absolute() {
            return Err(());
        }
        let webhook = webhook_config::Config::parse(&read(webhook_path, 131072)?)?;
        if webhook.repositories.len() > 16 {
            return Err(());
        }
        let credentials = read(credential_path, 131072)?;
        let mut jobs = Vec::new();
        for repository in webhook.repositories {
            // Parse a single captured configuration snapshot for every repository.
            // Each worker owns its signer and verifies its exact credential enrollment.
            let credentials = workspace_credentials::Config::parse(&credentials, |path| {
                read(path, 4096).map_err(|_| installation_token::Error::Invalid)
            })
            .map_err(|_| ())?;
            let workflow = github_workflow::Options {
                app_slug: webhook.app_slug.clone(),
                batch_size,
                auto_merge: *auto_merge,
                publisher,
                progress_interval_seconds,
            };
            workflow.validate().map_err(|_| ())?;
            let (options, signer) = credentials
                .into_worker(
                    Repository {
                        tenant: repository.tenant,
                        installation: repository.installation,
                        repository: repository.repository,
                        workspace: repository.workspace,
                        worker: repository.worker,
                        model: repository.model,
                    },
                    interval,
                    workflow,
                )
                .map_err(|_| ())?;
            jobs.push(Job {
                options,
                signer,
                service_token: webhook.service_token.clone(),
            });
        }
        Ok(Self { jobs })
    }
    pub fn start<A: Authenticate + Send + Sync + 'static>(
        self,
        runtime: Arc<Runtime<A>>,
    ) -> Result<Vec<Worker>, Error> {
        let mut workers = Vec::new();
        for job in self.jobs {
            workers.push(Worker::start(
                runtime.clone(),
                job.options,
                move || {
                    let token = crate::forgejo::config::read(&job.service_token, 65536)
                        .map_err(|_| Error::Unavailable)?;
                    let token = token.trim_end_matches(['\r', '\n']);
                    if token.is_empty() || !token.bytes().all(|b| (33..=126).contains(&b)) {
                        return Err(Error::Forbidden);
                    }
                    Ok(Request {
                        method: "POST".into(),
                        target: "/v1/webhooks/github".into(),
                        headers: vec![Header {
                            name: "Authorization".into(),
                            value: format!("Bearer {token}").into_bytes(),
                        }],
                        trailers: vec![],
                        body: vec![],
                    })
                },
                move |input| {
                    job.signer
                        .sign(input, || true)
                        .map_err(|_| installation_token::Error::Unavailable)
                },
            )?);
        }
        Ok(workers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ROOT: &str = r#"{"webhook_file":"/config/webhook","credential_file":"/config/credentials","interval_seconds":1,"batch_size":1,"auto_merge":false,"publisher":"off","progress_interval_seconds":300}"#;
    const WEBHOOK: &str = r#"{"app_slug":"codetether","signing_secret_file":"/secret/webhook","service_token_file":"/secret/service","repositories":[{"tenant_id":"tenant","installation_id":7,"repository":"owner/repo","workspace_id":"workspace","worker":"worker","model":"model"}]}"#;
    fn credentials() -> String {
        let Value::Object(fixture) =
            json::parse(include_str!("../../tests/fixtures/github-app-session.json")).unwrap()
        else {
            panic!()
        };
        let Value::Object(jwks) = &fixture["jwks"] else {
            panic!()
        };
        let Value::Array(keys) = &jwks["keys"] else {
            panic!()
        };
        format!(
            r#"{{"github_address":"127.0.0.1:3456","client_id":"Iv1.example","public_jwk":{},"transit_address":"127.0.0.1:3457","transit_token_file":"/secret/transit","transit_mount":"transit","transit_key":"github","transit_version":1,"repositories":[{{"tenant_id":"tenant","installation_id":7,"repository":"owner/repo","workspace_id":"workspace"}}]}}"#,
            json::encode(&keys[0])
        )
    }
    fn parse(root: &str, webhook: &str, credentials: &str) -> Result<Config, ()> {
        Config::parse(root, |path, _| match path.to_str().unwrap() {
            "/config/webhook" => Ok(webhook.into()),
            "/config/credentials" => Ok(credentials.into()),
            "/secret/transit" => Ok("synthetic-token".into()),
            _ => Err(()),
        })
    }
    #[test]
    fn validates_enrollment_and_explicit_workflow_controls() {
        let credentials = credentials();
        let config = parse(ROOT, WEBHOOK, &credentials).unwrap();
        assert_eq!(config.jobs.len(), 1);
        let job = &config.jobs[0];
        assert_eq!(job.options.repository.tenant, "tenant");
        assert_eq!(job.options.workflow.progress_interval_seconds, Some(300));
        assert!(!job.options.workflow.auto_merge);
        for invalid in [
            ROOT.replace("/config/webhook", "relative"),
            ROOT.replace(r#""interval_seconds":1"#, r#""interval_seconds":0"#),
            ROOT.replace(r#""batch_size":1"#, r#""batch_size":33"#),
            ROOT.replace(r#""publisher":"off""#, r#""publisher":"automatic""#),
            ROOT.replace(r#""auto_merge":false"#, r#""auto_merge":"false""#),
            ROOT.replace(
                r#""progress_interval_seconds":300"#,
                r#""progress_interval_seconds":59"#,
            ),
            ROOT.replace(r#""batch_size":1"#, r#""batch_size":1,"extra":true"#),
        ] {
            assert!(parse(&invalid, WEBHOOK, &credentials).is_err());
        }
        for key in ["tenant", "workspace", "owner/repo"] {
            assert!(parse(ROOT, &WEBHOOK.replace(key, "unmatched"), &credentials).is_err());
        }
        assert!(
            parse(
                ROOT,
                &WEBHOOK.replace(r#""installation_id":7"#, r#""installation_id":8"#),
                &credentials
            )
            .is_err()
        );
        assert!(
            parse(&ROOT.replace("300", "null"), WEBHOOK, &credentials)
                .unwrap()
                .jobs[0]
                .options
                .workflow
                .progress_interval_seconds
                .is_none()
        );
    }

    #[test]
    fn configured_host_starts_and_joins_without_signing_denied_work() {
        use crate::{
            conversations::worker_sync,
            policy::{Opa, access::IdentityVerifier},
            protocol::rpc::tasks::AccessError,
        };
        struct Deny;
        impl IdentityVerifier for Deny {
            fn verify(&self) -> Result<Object, AccessError> {
                Err(AccessError::Unauthenticated)
            }
        }
        impl worker_sync::IdentityVerifier for Deny {
            fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
                Err(worker_sync::Error::Unauthenticated)
            }
        }
        impl Authenticate for Deny {
            type Identity = Deny;
            fn authenticate(&self, _: &Request) -> Result<Deny, AccessError> {
                Err(AccessError::Unauthenticated)
            }
        }
        let path = std::env::temp_dir().join(format!(
            "github-host-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, "synthetic-service-token\n").unwrap();
        let webhook = WEBHOOK.replace("/secret/service", path.to_str().unwrap());
        let mut config = parse(ROOT, &webhook, &credentials()).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        config.jobs[0].options.address = address;
        let runtime = Arc::new(Runtime {
            signup: None,
            tenant_billing: None,
            billing_portal: None,
            execution_publisher: Arc::new(|_: &crate::execution::AgentTask| Ok(())),
            loops: Default::default(),
            mcp: None,
            authentication: Deny,
            database: super::super::usage::Config {
                endpoint: super::super::usage::Endpoint::Tcp(address),
                password: None,
                user: "unused".into(),
                database: "unused".into(),
                timeout: Duration::from_secs(1),
            },
            opa: Opa::new(address).unwrap(),
            roles: Default::default(),
            workers: crate::workers::ConnectedRegistry::new(1, 1).unwrap(),
            routing: Default::default(),
            local_bearer: None,
            local_runtime: None,
        });
        let mut workers = config.start(runtime.clone()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while workers[0].is_running() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            workers[0].status().unwrap().halted,
            Some(("service_identity", Error::Forbidden))
        );
        workers[0].shutdown().unwrap();
        assert_eq!(Arc::strong_count(&runtime), 1);
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
        std::fs::remove_file(path).unwrap();
    }
}
