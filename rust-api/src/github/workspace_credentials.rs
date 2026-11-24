//! Operator-bound GitHub App credentials for explicitly configured workspaces.
use super::{
    installation_token::Error,
    session::{Config as SessionConfig, Session},
};
use crate::{
    http::client::LocalClient,
    identity::jwt::RsaPublicKey,
    json::{self, Object, Value},
    timestamp::{ProtoTimestamp, Timestamp},
    vault_transit::Signer,
};
use std::{net::SocketAddr, path::Path, time::Duration};
struct Repository {
    tenant: String,
    workspace: String,
    repository: String,
    installation: u64,
}
pub struct Config {
    address: SocketAddr,
    client_id: String,
    key: RsaPublicKey,
    signer: Signer,
    repositories: Vec<Repository>,
}
fn text<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    match o.get(key) {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control) =>
        {
            Ok(s)
        }
        _ => Err(Error::Invalid),
    }
}
fn number(o: &Object, key: &str) -> Result<u64, Error> {
    match o.get(key) {
        Some(Value::Number(n)) => n
            .as_str()
            .parse()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
fn fields(o: &Object, keys: &[&str]) -> Result<(), Error> {
    if o.len() == keys.len() && o.keys().all(|k| keys.contains(&k.as_str())) {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}
impl Config {
    pub(crate) fn into_worker(
        self,
        repository: crate::postgres::github_worker::Repository,
        interval: Duration,
        workflow: crate::postgres::github_workflow::Options,
    ) -> Result<(crate::postgres::github_worker::Options, Signer), Error> {
        if !self.repositories.iter().any(|r| {
            r.tenant == repository.tenant
                && r.workspace == repository.workspace
                && r.repository == repository.repository
                && r.installation == repository.installation
        }) {
            return Err(Error::Forbidden);
        }
        Ok((
            crate::postgres::github_worker::Options {
                interval,
                repository,
                address: self.address,
                client_id: self.client_id,
                public_key: self.key,
                workflow,
            },
            self.signer,
        ))
    }
    pub fn from_env() -> Result<Option<Self>, Error> {
        let Some(file) = std::env::var_os("CODETETHER_GITHUB_CREDENTIAL_FILE") else {
            return Ok(None);
        };
        let raw =
            crate::forgejo::config::read(Path::new(&file), 131072).map_err(|_| Error::Invalid)?;
        Self::parse(&raw, |path| {
            crate::forgejo::config::read(path, 4096).map_err(|_| Error::Invalid)
        })
        .map(Some)
    }
    pub(crate) fn parse(
        raw: &str,
        mut read: impl FnMut(&Path) -> Result<String, Error>,
    ) -> Result<Self, Error> {
        let Value::Object(o) = json::parse(raw).map_err(|_| Error::Invalid)? else {
            return Err(Error::Invalid);
        };
        fields(
            &o,
            &[
                "github_address",
                "client_id",
                "public_jwk",
                "transit_address",
                "transit_token_file",
                "transit_mount",
                "transit_key",
                "transit_version",
                "repositories",
            ],
        )?;
        let address = text(&o, "github_address")?
            .parse()
            .map_err(|_| Error::Invalid)?;
        LocalClient::new(address, Duration::from_secs(30)).map_err(|_| Error::Invalid)?;
        let transit_address = text(&o, "transit_address")?
            .parse()
            .map_err(|_| Error::Invalid)?;
        let path = Path::new(text(&o, "transit_token_file")?);
        if !path.is_absolute() {
            return Err(Error::Invalid);
        }
        let token = read(path)?;
        let signer = Signer::new(
            LocalClient::new(transit_address, Duration::from_secs(30))
                .map_err(|_| Error::Invalid)?,
            token.trim_end_matches(['\r', '\n']).into(),
            text(&o, "transit_mount")?.into(),
            text(&o, "transit_key")?.into(),
            number(&o, "transit_version")?,
        )
        .map_err(|_| Error::Invalid)?;
        let Some(Value::Object(jwk)) = o.get("public_jwk") else {
            return Err(Error::Invalid);
        };
        let key = RsaPublicKey::parse(jwk).map_err(|_| Error::Invalid)?;
        let client_id = text(&o, "client_id")?.to_owned();
        let Some(Value::Array(entries)) = o.get("repositories") else {
            return Err(Error::Invalid);
        };
        if entries.is_empty() || entries.len() > 256 {
            return Err(Error::Invalid);
        }
        let mut repositories = Vec::<Repository>::new();
        for entry in entries {
            let Value::Object(r) = entry else {
                return Err(Error::Invalid);
            };
            fields(
                r,
                &["tenant_id", "workspace_id", "repository", "installation_id"],
            )?;
            let row = Repository {
                tenant: text(r, "tenant_id")?.into(),
                workspace: text(r, "workspace_id")?.into(),
                repository: text(r, "repository")?.into(),
                installation: number(r, "installation_id")?,
            };
            if repositories
                .iter()
                .any(|v| v.tenant == row.tenant && v.workspace == row.workspace)
            {
                return Err(Error::Invalid);
            }
            Session::new(SessionConfig {
                address,
                client_id: &client_id,
                key: &key,
                installation: row.installation,
                repository: &row.repository,
            })?;
            repositories.push(row);
        }
        Ok(Self {
            address,
            client_id,
            key,
            signer,
            repositories,
        })
    }
    pub(crate) fn session_for(
        &self,
        binding: &crate::postgres::github_inbox::Binding<'_>,
    ) -> Result<(Session<'_>, &Signer), Error> {
        let row = self
            .repositories
            .iter()
            .find(|r| {
                r.tenant == binding.tenant
                    && r.workspace == binding.workspace
                    && r.repository == binding.repository
                    && r.installation == binding.installation
            })
            .ok_or(Error::Forbidden)?;
        Ok((
            Session::new(SessionConfig {
                address: self.address,
                client_id: &self.client_id,
                key: &self.key,
                installation: row.installation,
                repository: &row.repository,
            })?,
            &self.signer,
        ))
    }
    pub fn bound(&self, tenant: &str, workspace: &str) -> bool {
        self.repositories
            .iter()
            .any(|r| r.tenant == tenant && r.workspace == workspace)
    }
    pub fn mint(
        &self,
        tenant: &str,
        workspace: &str,
        url: &str,
        request: &Object,
        mut authorize: impl FnMut() -> bool,
        mut clock: impl FnMut() -> Result<Timestamp, Error>,
    ) -> Result<Value, Error> {
        let row = self
            .repositories
            .iter()
            .find(|r| r.tenant == tenant && r.workspace == workspace)
            .ok_or(Error::Forbidden)?;
        let remote = format!("https://github.com/{}", row.repository);
        if url != remote && url != format!("{remote}.git") {
            return Err(Error::Forbidden);
        }
        crate::git_remote::Remote::parse(url)
            .map_err(|_| Error::Invalid)?
            .matches_credential_request(request)
            .map_err(|_| Error::Forbidden)?;
        let mut session = Session::new(SessionConfig {
            address: self.address,
            client_id: &self.client_id,
            key: &self.key,
            installation: row.installation,
            repository: &row.repository,
        })?;
        let token = session.token(
            |input| {
                self.signer
                    .sign(input, || true)
                    .map_err(|_| Error::Unavailable)
            },
            || {
                if authorize() {
                    Ok(())
                } else {
                    Err(Error::Forbidden)
                }
            },
            &mut clock,
        )?;
        let now = clock()?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let expiry =
            ProtoTimestamp::from_stored(token.expires_at()).map_err(|_| Error::Unavailable)?;
        Ok(Value::Object(Object::from([
            ("username".into(), Value::String("x-access-token".into())),
            ("password".into(), Value::String(token.bearer(&now)?.into())),
            ("token_type".into(), Value::String("github_app".into())),
            ("expires_at".into(), Value::String(expiry.as_str().into())),
            ("host".into(), request["host"].clone()),
            ("path".into(), request["path"].clone()),
        ])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::jwt::UnverifiedToken;
    use std::{
        io::{BufReader, Write},
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };
    fn config(address: SocketAddr) -> (Config, String) {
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
        let Value::Array(samples) = &fixture["samples"] else {
            panic!()
        };
        let Value::Object(sample) = &samples[0] else {
            panic!()
        };
        let Value::String(jwt) = &sample["token"] else {
            panic!()
        };
        let mut o = Object::new();
        for (k, v) in [
            ("github_address", address.to_string()),
            ("transit_address", address.to_string()),
            ("transit_token_file", "/run/test-token".into()),
            ("transit_mount", "transit".into()),
            ("transit_key", "app".into()),
            ("client_id", "Iv1.example".into()),
        ] {
            o.insert(k.into(), Value::String(v));
        }
        o.insert("transit_version".into(), Value::from(1u64));
        o.insert("public_jwk".into(), keys[0].clone());
        o.insert("repositories".into(),json::parse(r#"[{"tenant_id":"t","workspace_id":"w","repository":"owner/repo","installation_id":7}]"#).unwrap());
        (
            Config::parse(&json::encode(&Value::Object(o)), |_| {
                Ok("vault-test-token".into())
            })
            .unwrap(),
            jwt.clone(),
        )
    }
    fn request() -> Object {
        let Value::Object(body) = json::parse(
            r#"{"operation":"get","protocol":"https","host":"github.com","path":"owner/repo.git"}"#,
        )
        .unwrap() else {
            panic!()
        };
        body
    }
    #[test]
    fn transit_signature_is_verified_before_repository_scoped_exchange() {
        for (bad_signature, revoke) in [(false, false), (true, false), (false, true)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let (config, jwt) = config(listener.local_addr().unwrap());
            let denied = Arc::new(AtomicBool::new(false));
            let revoke_flag = denied.clone();
            let server = std::thread::spawn(move || {
                let parsed = UnverifiedToken::parse_svid(&jwt).unwrap();
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let r = crate::http::read_request(&mut BufReader::new(&mut socket)).unwrap();
                assert_eq!(r.target, "/v1/transit/sign/app");
                let Value::Object(body) =
                    json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap()
                else {
                    panic!()
                };
                assert_eq!(
                    body["input"],
                    Value::String(crate::base64::encode(parsed.signing_input()))
                );
                let signature = if bad_signature {
                    vec![0; 256]
                } else {
                    parsed.signature().to_vec()
                };
                let response = format!(
                    r#"{{"data":{{"signature":"vault:v1:{}"}}}}"#,
                    crate::base64::encode(&signature)
                );
                if revoke {
                    revoke_flag.store(true, Ordering::SeqCst);
                }
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
                if bad_signature || revoke {
                    return;
                }
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let r = crate::http::read_request(&mut BufReader::new(&mut socket)).unwrap();
                assert_eq!(r.target, "/app/installations/7/access_tokens");
                assert_eq!(
                    r.header_values("authorization").next().unwrap(),
                    format!("Bearer {jwt}").as_bytes()
                );
                assert_eq!(
                    json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap(),
                    json::parse(r#"{"repositories":["repo"]}"#).unwrap()
                );
                let response = r#"{"token":"synthetic-installation-token","expires_at":"1970-01-01T01:16:40Z"}"#;
                write!(socket,"HTTP/1.1 201 Created\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).unwrap();
            });
            let result = config.mint(
                "t",
                "w",
                "https://github.com/owner/repo.git",
                &request(),
                || !denied.load(Ordering::SeqCst),
                || Timestamp::from_epoch_seconds(1000.0).map_err(|_| Error::Invalid),
            );
            if bad_signature || revoke {
                assert!(result.is_err());
            } else {
                let Value::Object(body) = result.unwrap() else {
                    panic!()
                };
                assert!(body["password"] == Value::String("synthetic-installation-token".into()));
                assert_eq!(body["token_type"], Value::String("github_app".into()));
            }
            server.join().unwrap();
        }
    }
    #[test]
    fn incident_session_requires_exact_enrollment_without_network_io() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (config, _) = config(listener.local_addr().unwrap());
        let binding = crate::postgres::github_inbox::Binding {
            tenant: "t",
            workspace: "w",
            repository: "owner/repo",
            installation: 7,
            worker: "worker",
            model: "model",
        };
        let (session, _) = config.session_for(&binding).unwrap();
        assert_eq!(session.repository(), "owner/repo");
        assert_eq!(session.installation(), 7);
        for bad in [
            crate::postgres::github_inbox::Binding {
                tenant: "other",
                ..binding
            },
            crate::postgres::github_inbox::Binding {
                workspace: "other",
                ..binding
            },
            crate::postgres::github_inbox::Binding {
                repository: "other/repo",
                ..binding
            },
            crate::postgres::github_inbox::Binding {
                installation: 8,
                ..binding
            },
        ] {
            assert!(matches!(config.session_for(&bad), Err(Error::Forbidden)));
        }
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    }

    #[test]
    fn wrong_repository_or_workspace_never_reaches_signer() {
        let (config, _) = config("127.0.0.1:1".parse().unwrap());
        for (tenant, workspace, url) in [
            ("other", "w", "https://github.com/owner/repo.git"),
            ("t", "other", "https://github.com/owner/repo.git"),
            ("t", "w", "https://github.com/other/repo.git"),
            ("t", "w", "https://evil.example/owner/repo.git"),
        ] {
            assert!(matches!(
                config.mint(
                    tenant,
                    workspace,
                    url,
                    &request(),
                    || true,
                    || unreachable!()
                ),
                Err(Error::Forbidden)
            ));
        }
    }
}
