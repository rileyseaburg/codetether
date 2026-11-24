//! Signed control ingress; destinations and service identity are operator-owned.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    execution_rest::{failure, no_store},
    forgejo_issue_inbox::Binding,
};
use crate::{
    forgejo::{
        config::Config,
        control::{self, Control},
        webhook_config,
    },
    http::{Header, Request, Response},
    json::{Object, Value},
};

pub fn from_env<A: Authenticate>(runtime: &Runtime<A>, request: &Request) -> Response {
    if request.method != "POST" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return response;
    }
    if request.target != control::PATH {
        return failure(400, "invalid_control_target");
    }
    let Ok(path) = std::env::var("CODETETHER_FORGEJO_WEBHOOK_FILE") else {
        return failure(503, "forgejo_control_not_configured");
    };
    let Ok(webhook) = webhook_config::Config::load(std::path::Path::new(&path)) else {
        return failure(503, "forgejo_control_configuration_unavailable");
    };
    let Ok(Some(config)) = Config::from_environment() else {
        return failure(503, "forgejo_control_configuration_unavailable");
    };
    let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
        return failure(503, "clock_unavailable");
    };
    handle(
        request,
        &webhook,
        &config,
        now.as_secs(),
        |bindings, control, credential| {
            runtime
                .control_enrolled_forgejo_workflow(bindings, control, credential)
                .map(|_| ())
        },
    )
}
fn handle(
    request: &Request,
    webhook: &webhook_config::Config,
    config: &Config,
    now: u64,
    mut dispatch: impl FnMut(&[Binding<'_>], &Control, &Request) -> Result<(), Error>,
) -> Response {
    let Ok(secret) = crate::forgejo::config::read(&webhook.signing_secret, 4096) else {
        return failure(503, "forgejo_control_secret_unavailable");
    };
    let control = match control::verify(request, secret.trim().as_bytes(), now) {
        Ok(value) => value,
        Err(
            control::Error::Expired
            | control::Error::Request(crate::forgejo::webhook::Error::Signature),
        ) => return failure(401, "invalid_or_expired_control"),
        Err(control::Error::Request(crate::forgejo::webhook::Error::Configuration)) => {
            return failure(503, "forgejo_control_secret_unavailable");
        }
        Err(control::Error::Request(crate::forgejo::webhook::Error::Limit)) => {
            return failure(413, "control_too_large");
        }
        Err(_) => return failure(400, "invalid_control"),
    };
    let mut bindings: Vec<_> = config
        .issues
        .iter()
        .filter(|b| {
            webhook.repositories.iter().any(|r| {
                r.tenant == b.tenant
                    && r.repository == b.repository
                    && r.workspace == b.workspace
                    && r.worker == b.worker
                    && r.model == b.model
            })
        })
        .map(|b| Binding {
            tenant: &b.tenant,
            repository: &b.repository,
            workspace: &b.workspace,
            worker: &b.worker,
            model: &b.model,
        })
        .collect();
    bindings.extend(
        config
            .remediations
            .iter()
            .filter(|b| {
                webhook.repositories.iter().any(|r| {
                    r.tenant == b.tenant
                        && r.repository == b.repository
                        && r.workspace == b.workspace
                        && r.worker == b.worker
                        && r.model == b.model
                })
            })
            .map(|b| Binding {
                tenant: &b.tenant,
                repository: &b.repository,
                workspace: &b.workspace,
                worker: &b.worker,
                model: &b.model,
            }),
    );
    if bindings.is_empty() {
        return failure(403, "control_repository_not_enrolled");
    }
    let Ok(service) = crate::forgejo::config::read(&config.service_token, 4096) else {
        return failure(503, "forgejo_service_unavailable");
    };
    if service.trim().is_empty() || service.trim().chars().any(char::is_control) {
        return failure(503, "forgejo_service_unavailable");
    }
    let credential = Request {
        method: "POST".into(),
        target: control::PATH.into(),
        headers: vec![Header {
            name: "Authorization".into(),
            value: format!("Bearer {}", service.trim()).into_bytes(),
        }],
        body: vec![],
        trailers: vec![],
    };
    match dispatch(&bindings, &control, &credential) {
        Ok(()) => no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("accepted".into(), Value::Bool(true)),
                ("task_id".into(), control.task().into()),
                (
                    "action".into(),
                    Value::String(
                        match control.signal().action {
                            crate::temporal::ControlAction::Cancel => "cancel",
                            crate::temporal::ControlAction::Retry => "retry",
                        }
                        .into(),
                    ),
                ),
            ])),
        )),
        Err(Error::Forbidden) => failure(403, "control_forbidden"),
        Err(Error::Conflict) => failure(409, "control_conflict"),
        Err(Error::Invalid) => failure(400, "invalid_control"),
        Err(Error::OutcomeUnknown) => failure(503, "control_outcome_unknown"),
        Err(Error::Unavailable) => failure(503, "control_unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn signed_native_route_uses_enrolled_scope_and_service_credentials() {
        let dir = std::env::temp_dir().join(format!(
            "native-control-{}",
            crate::ids::Uuid::generate().unwrap().hyphenated()
        ));
        fs::create_dir(&dir).unwrap();
        let secret = dir.join("secret");
        let service = dir.join("service");
        fs::write(&secret, "signing").unwrap();
        fs::write(&service, "trusted-service").unwrap();
        let wpath = dir.join("webhook.json");
        let cpath = dir.join("publication.json");
        fs::write(&wpath,format!(r#"{{"signing_secret_file":"{}","service_token_file":"{}","repositories":[{{"tenant_id":"tenant","repository":"owner/repo","workspace_id":"workspace","worker":"worker","model":"provider:model"}}]}}"#,secret.display(),service.display())).unwrap();
        fs::write(&cpath,format!(r#"{{"address":"127.0.0.1:3000","forgejo_token_file":"{}","service_token_file":"{}","interval_seconds":20,"bindings":[],"issue_repositories":[{{"tenant_id":"tenant","repository":"owner/repo","workspace_id":"workspace","worker":"worker","model":"provider:model","clone_url":"https://forgejo.example/owner/repo.git"}}]}}"#,secret.display(),service.display())).unwrap();
        let mut webhook = webhook_config::Config::load(&wpath).unwrap();
        let mut config = Config::load(&cpath).unwrap();
        let body=br#"{"action":"retry","task_id":7,"issued_at":1000,"request_id":"id","requested_by":"untrusted-attribution"}"#;
        let mut request = Request {
            method: "POST".into(),
            target: control::PATH.into(),
            body: body.to_vec(),
            trailers: vec![],
            headers: vec![
                Header {
                    name: "X-Forgejo-Signature".into(),
                    value: crate::hash::hmac(b"signing", body)
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>()
                        .into_bytes(),
                },
                Header {
                    name: "Authorization".into(),
                    value: b"Bearer incoming-untrusted".to_vec(),
                },
            ],
        };
        let response = handle(
            &request,
            &webhook,
            &config,
            1000,
            |bindings, control, credential| {
                assert_eq!(bindings.len(), 1);
                let b = &bindings[0];
                assert_eq!(
                    (b.tenant, b.repository, b.workspace, b.worker, b.model),
                    (
                        "tenant",
                        "owner/repo",
                        "workspace",
                        "worker",
                        "provider:model"
                    )
                );
                assert_eq!(control.request_id(), "id");
                assert_eq!(control.task(), 7);
                assert_eq!(
                    credential.header_values("authorization").next(),
                    Some(b"Bearer trusted-service".as_slice())
                );
                Ok(())
            },
        );
        assert_eq!(response.status, 200);
        for (error, status) in [
            (Error::Forbidden, 403),
            (Error::Conflict, 409),
            (Error::Invalid, 400),
            (Error::OutcomeUnknown, 503),
            (Error::Unavailable, 503),
        ] {
            assert_eq!(
                handle(&request, &webhook, &config, 1000, |_, _, _| Err(error)).status,
                status
            );
        }
        assert_eq!(
            handle(&request, &webhook, &config, 1301, |_, _, _| panic!()).status,
            401
        );
        request.body.push(b' ');
        assert_eq!(
            handle(&request, &webhook, &config, 1000, |_, _, _| panic!()).status,
            401
        );
        request.body.pop();
        webhook.repositories[0].workspace = "changed".into();
        assert_eq!(
            handle(&request, &webhook, &config, 1000, |_, _, _| panic!()).status,
            403
        );
        webhook = webhook_config::Config::load(&wpath).unwrap();
        config.issues.clear();
        assert_eq!(
            handle(&request, &webhook, &config, 1000, |_, _, _| panic!()).status,
            403
        );
        let source = fs::read_to_string(&cpath)
            .unwrap()
            .replace("issue_repositories", "remediation_repositories")
            .replace(
                r#""clone_url":"https://forgejo.example/owner/repo.git""#,
                &format!(
                    r#""provenance_key_id":"author-key","provenance_secret_file":"{}""#,
                    secret.display()
                ),
            );
        fs::write(&cpath, source).unwrap();
        let config = Config::load(&cpath).unwrap();
        assert_eq!(
            handle(&request, &webhook, &config, 1000, |bindings, _, _| {
                assert_eq!(bindings.len(), 1);
                assert_eq!(bindings[0].worker, "worker");
                Ok(())
            })
            .status,
            200
        );
        webhook.repositories[0].worker = "other".into();
        assert_eq!(
            handle(&request, &webhook, &config, 1000, |_, _, _| panic!()).status,
            403
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
