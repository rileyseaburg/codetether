use super::*;
use crate::{
    instance_scaling::Plan as Tier,
    tenant_instance::{Config, Routing, Scope, api},
};
use std::{path::Path, time::Duration};
pub(super) struct Instance {
    probe: Option<crate::http::client::proxy::ProbeProxy>,
    client: LocalClient,
    cluster: String,
    domain: String,
    pod: Object,
    port: u16,
    routing: Route,
    service_account: Option<api::ServiceAccount>,
    secret_copies: Vec<crate::tenant_instance::secret::Copy>,
}
enum Route {
    Gateway {
        name: String,
        namespace: String,
        section: String,
        controller: String,
    },
    Ingress {
        class: String,
        issuer: String,
    },
}
impl Instance {
    pub(super) fn parse(
        v: &Value,
        mut read: impl FnMut(&Path) -> Result<String, ()>,
    ) -> Result<Self, ()> {
        let Value::Object(o) = v else {
            return Err(());
        };
        let fields = [
            "address",
            "token_file",
            "cluster",
            "domain",
            "pod",
            "port",
            "routing",
        ];
        if fields.iter().any(|k| !o.contains_key(*k))
            || o.keys().any(|k| {
                !fields.contains(&k.as_str())
                    && k != "secret_copies"
                    && k != "service_account"
                    && k != "readiness_proxy"
            })
        {
            return Err(());
        }
        let text = |k| string(o, k).map(str::to_owned);
        let address: std::net::SocketAddr = text("address")?.parse().map_err(|_| ())?;
        if address.port() == 0 {
            return Err(());
        }
        let path = text("token_file")?;
        if !Path::new(&path).is_absolute() {
            return Err(());
        }
        let token = read(Path::new(&path))?;
        let client = LocalClient::new(address, Duration::from_secs(15))
            .map_err(|_| ())?
            .with_bearer(token.trim_end_matches(['\r', '\n']))
            .map_err(|_| ())?;
        let cluster = text("cluster")?;
        if cluster.len() > 255 || cluster.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(());
        }
        let Some(Value::Object(pod)) = o.get("pod") else {
            return Err(());
        };
        let Some(Value::Number(port)) = o.get("port") else {
            return Err(());
        };
        let port = port.as_str().parse::<u16>().map_err(|_| ())?;
        let Some(Value::Object(route)) = o.get("routing") else {
            return Err(());
        };
        let routing = match string(route, "kind")? {
            "gateway" if route.len() == 5 => {
                let controller = string(route, "controller")?.to_owned();
                if controller.len() > 253
                    || controller
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace())
                {
                    return Err(());
                }
                Route::Gateway {
                    name: string(route, "name")?.into(),
                    namespace: string(route, "namespace")?.into(),
                    section: string(route, "section")?.into(),
                    controller,
                }
            }
            "ingress" if route.len() == 3 => Route::Ingress {
                class: string(route, "class")?.into(),
                issuer: string(route, "issuer")?.into(),
            },
            _ => return Err(()),
        };
        let secret_copies = match o.get("secret_copies") {
            None => Vec::new(),
            Some(Value::Array(copies)) if copies.len() <= 16 => copies
                .iter()
                .map(|v| {
                    use crate::tenant_instance::secret::{Copy, Kind};
                    let Value::Object(o) = v else {
                        return Err(());
                    };
                    if o.len() != 6 {
                        return Err(());
                    }
                    let kind = match string(o, "type")? {
                        "Opaque" => Kind::Opaque,
                        "kubernetes.io/dockerconfigjson" => Kind::DockerConfigJson,
                        "kubernetes.io/dockercfg" => Kind::DockerConfig,
                        _ => return Err(()),
                    };
                    Ok(Copy {
                        source_namespace: string(o, "source_namespace")?.into(),
                        source_name: string(o, "source_name")?.into(),
                        source_uid: string(o, "source_uid")?.into(),
                        source_version: string(o, "source_version")?.into(),
                        target: string(o, "target")?.into(),
                        kind,
                    })
                })
                .collect::<Result<Vec<_>, ()>>()?,
            _ => return Err(()),
        };
        crate::tenant_instance::secret::prepare_copies(
            &secret_copies,
            Scope {
                tenant: "validate",
                user: "validate",
                slug: "validate",
            },
            "validate",
        )
        .map_err(|_| ())?;
        let service_account = match o.get("service_account") {
            None => None,
            Some(Value::Object(account)) if account.len() == 2 => {
                let name = string(account, "name")?.to_owned();
                let Some(Value::Bool(automount_token)) = account.get("automount_token") else {
                    return Err(());
                };
                if pod.get("serviceAccountName") != Some(&Value::String(name.clone())) {
                    return Err(());
                }
                let account = api::ServiceAccount {
                    name,
                    automount_token: *automount_token,
                };
                api::prepare_service_account(
                    Scope {
                        tenant: "validate",
                        user: "validate",
                        slug: "validate",
                    },
                    &account,
                    "validate",
                )
                .map_err(|_| ())?;
                Some(account)
            }
            _ => return Err(()),
        };
        let probe = match o.get("readiness_proxy") {
            None => None,
            Some(Value::Object(proxy)) if proxy.len() == 2 => {
                let address = string(proxy, "address")?.parse().map_err(|_| ())?;
                let path = Path::new(string(proxy, "token_file")?);
                if !path.is_absolute() {
                    return Err(());
                }
                let token = read(path)?;
                Some(
                    crate::http::client::proxy::ProbeProxy::new(
                        address,
                        Duration::from_secs(15),
                        token.trim_end_matches(['\r', '\n']),
                    )
                    .map_err(|_| ())?,
                )
            }
            _ => return Err(()),
        };
        let result = Self {
            probe,
            service_account,
            secret_copies,
            client,
            cluster,
            domain: text("domain")?,
            pod: pod.clone(),
            port,
            routing,
        };
        api::prepare(
            Scope {
                tenant: "validate",
                user: "validate",
                slug: "validate",
            },
            result.borrow().config,
            Tier::Free,
            "validate",
        )
        .map_err(|_| ())?;
        Ok(result)
    }
    pub(super) fn borrow(&self) -> super::super::tenant_signup_stored::Instance<'_> {
        let (routing, gateway_controller) = match &self.routing {
            Route::Gateway {
                name,
                namespace,
                section,
                controller,
            } => (
                Routing::Gateway {
                    name,
                    namespace,
                    section,
                },
                Some(controller.as_str()),
            ),
            Route::Ingress { class, issuer } => (Routing::Ingress { class, issuer }, None),
        };
        super::super::tenant_signup_stored::Instance {
            probe: self.probe.as_ref(),
            client: &self.client,
            cluster: &self.cluster,
            config: Config {
                pod: &self.pod,
                domain: &self.domain,
                port: self.port,
                routing,
            },
            gateway_controller,
            secret_copies: &self.secret_copies,
            service_account: self.service_account.as_ref(),
        }
    }
    pub(super) fn intent(&self, attempt: &crate::tenant_signup::Attempt) -> Result<Value, ()> {
        let tier = match attempt.input.plan {
            Plan::Free => Tier::Free,
            Plan::Pro => Tier::Pro,
            Plan::Enterprise => Tier::Enterprise,
        };
        let borrowed = self.borrow();
        let resources = api::prepare(
            Scope {
                tenant: &attempt.tenant_id,
                user: &attempt.user_id,
                slug: &attempt.slug,
            },
            borrowed.config,
            tier,
            &attempt.operation_id,
        )
        .map_err(|_| ())?;
        let mut intent = Object::from([
            ("cluster".into(), Value::String(self.cluster.clone())),
            (
                "controller".into(),
                borrowed
                    .gateway_controller
                    .map(|s| Value::String(s.into()))
                    .unwrap_or(Value::Null),
            ),
            (
                "resources".into(),
                Value::Array(resources.iter().map(|r| r.intent().clone()).collect()),
            ),
        ]);
        if let Some(proxy) = &self.probe {
            intent.insert(
                "readiness_probe".into(),
                Value::Object(Object::from([
                    ("gateway".into(), Value::String(proxy.address().to_string())),
                    (
                        "url".into(),
                        Value::String(format!(
                            "https://{}.{}/health/ready",
                            attempt.slug, self.domain
                        )),
                    ),
                ])),
            );
        }
        let copies = crate::tenant_instance::secret::prepare_copies(
            &self.secret_copies,
            Scope {
                tenant: &attempt.tenant_id,
                user: &attempt.user_id,
                slug: &attempt.slug,
            },
            &attempt.operation_id,
        )
        .map_err(|_| ())?;
        if !copies.is_empty() {
            intent.insert(
                "secret_copies".into(),
                Value::Array(copies.iter().map(|p| p.intent()).collect()),
            );
        }
        if let Some(account) = &self.service_account {
            let account = api::prepare_service_account(
                Scope {
                    tenant: &attempt.tenant_id,
                    user: &attempt.user_id,
                    slug: &attempt.slug,
                },
                account,
                &attempt.operation_id,
            )
            .map_err(|_| ())?;
            intent.insert("service_account".into(), account.intent().clone());
        }
        Ok(Value::Object(intent))
    }
}
fn string<'a>(o: &'a Object, key: &str) -> Result<&'a str, ()> {
    match o.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Ok(s),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;
    fn fixture() -> Value {
        json::parse(r#"{"address":"127.0.0.1:8090","token_file":"/fixture/kube","cluster":"cluster-1","domain":"example.test","port":8000,"pod":{"containers":[{"name":"a2a-server","image":"example/native:test"}]},"routing":{"kind":"gateway","name":"edge","namespace":"network","section":"https","controller":"example.test/controller"}}"#).unwrap()
    }
    #[test]
    fn readiness_proxy_is_explicit_loopback_and_policy_contains_no_credential() {
        let Value::Object(mut root) = fixture() else {
            panic!()
        };
        root.insert(
            "readiness_proxy".into(),
            json::parse(r#"{"address":"127.0.0.1:8092","token_file":"/fixture/probe"}"#).unwrap(),
        );
        let instance = Instance::parse(&Value::Object(root.clone()), |_| {
            Ok("synthetic-secret".into())
        })
        .unwrap();
        assert!(instance.borrow().probe.is_some());
        let attempt=crate::tenant_signup::Input::parse(br#"{"org_name":"Example Org","admin_email":"owner@example.test","admin_password":"test-password","plan":"pro"}"#).unwrap().new_attempt().unwrap();
        let intent = json::encode(&instance.intent(&attempt).unwrap());
        assert!(intent.contains("127.0.0.1:8092"));
        assert!(intent.contains(&format!(
            "https://{}.example.test/health/ready",
            attempt.slug
        )));
        assert!(!intent.contains("synthetic-secret"));
        for value in [
            r#"{"address":"192.0.2.1:8092","token_file":"/fixture/probe"}"#,
            r#"{"address":"127.0.0.1:0","token_file":"/fixture/probe"}"#,
            r#"{"address":"127.0.0.1:8092","token_file":"relative"}"#,
            r#"{"address":"127.0.0.1:8092","token_file":"/fixture/probe","token":"inline"}"#,
            "null",
        ] {
            root.insert("readiness_proxy".into(), json::parse(value).unwrap());
            assert!(Instance::parse(&Value::Object(root.clone()), |_| Ok("token".into())).is_err());
        }
    }
    #[test]
    fn instance_settings_validate_gateway_destination_and_pod_before_signup() {
        let instance = Instance::parse(&fixture(), |_| Ok("synthetic-token\n".into())).unwrap();
        assert_eq!(instance.borrow().cluster, "cluster-1");
        let attempt=crate::tenant_signup::Input::parse(br#"{"org_name":"Example Org","admin_email":"owner@example.test","admin_password":"test-password","plan":"pro"}"#).unwrap().new_attempt().unwrap();
        let intent = json::encode(&instance.intent(&attempt).unwrap());
        assert!(intent.contains(&attempt.tenant_id));
        assert!(intent.contains("500m"));
        assert!(!intent.contains("synthetic-token"));
        for (before, after) in [
            ("127.0.0.1:8090", "192.168.50.1:8090"),
            ("127.0.0.1:8090", "127.0.0.1:0"),
            ("/fixture/kube", "relative"),
            ("cluster-1", "bad cluster"),
            ("example.test/controller", "bad controller"),
            ("a2a-server", "wrong-container"),
            ("\"port\":8000", "\"port\":0"),
            ("\"section\":\"https\"", "\"section\":\"\""),
        ] {
            let changed = json::parse(&json::encode(&fixture()).replace(before, after)).unwrap();
            assert!(
                Instance::parse(&changed, |_| Ok("synthetic-token".into())).is_err(),
                "{before}"
            );
        }
        assert!(Instance::parse(&fixture(), |_| Err(())).is_err());
        let Value::Object(mut root) = fixture() else {
            panic!()
        };
        root.insert(
            "routing".into(),
            json::parse(r#"{"kind":"ingress","class":"nginx","issuer":"letsencrypt"}"#).unwrap(),
        );
        assert!(
            Instance::parse(&Value::Object(root), |_| Ok("synthetic-token".into()))
                .unwrap()
                .borrow()
                .gateway_controller
                .is_none()
        );
    }
}

#[cfg(test)]
mod secret_tests {
    use super::*;
    use crate::json;
    #[test]
    fn configured_copies_are_bounded_unique_and_reference_only() {
        let Value::Object(mut root)=json::parse(r#"{"address":"127.0.0.1:8090","token_file":"/fixture/kube","cluster":"cluster-1","domain":"example.test","port":8000,"pod":{"containers":[{"name":"a2a-server","image":"example/native:test"}]},"routing":{"kind":"ingress","class":"nginx","issuer":"letsencrypt"}}"#).unwrap() else {panic!()};
        let copy=json::parse(r#"{"source_namespace":"operators","source_name":"registry","source_uid":"source-1","source_version":"42","target":"pull-secret","type":"kubernetes.io/dockerconfigjson"}"#).unwrap();
        root.insert("secret_copies".into(), Value::Array(vec![copy.clone()]));
        let configured = Instance::parse(&Value::Object(root.clone()), |_| {
            Ok("synthetic-token".into())
        })
        .unwrap();
        assert_eq!(configured.borrow().secret_copies.len(), 1);
        for copies in [vec![copy.clone(), copy.clone()], vec![copy.clone(); 17]] {
            root.insert("secret_copies".into(), Value::Array(copies));
            assert!(
                Instance::parse(&Value::Object(root.clone()), |_| Ok(
                    "synthetic-token".into()
                ))
                .is_err()
            );
        }
        for (key, value) in [
            ("source_namespace", "../escape"),
            ("source_version", ""),
            ("target", "bad/name"),
            ("type", "kubernetes.io/service-account-token"),
            ("data", "credential"),
        ] {
            let Value::Object(mut bad) = copy.clone() else {
                panic!()
            };
            bad.insert(key.into(), Value::String(value.into()));
            root.insert(
                "secret_copies".into(),
                Value::Array(vec![Value::Object(bad)]),
            );
            assert!(
                Instance::parse(&Value::Object(root.clone()), |_| Ok(
                    "synthetic-token".into()
                ))
                .is_err(),
                "{key}"
            );
        }
    }
}

#[cfg(test)]
mod account_tests {
    use super::*;
    use crate::json;
    #[test]
    fn managed_account_requires_matching_pod_and_explicit_token_setting() {
        let raw = r#"{"address":"127.0.0.1:8090","token_file":"/fixture/kube","cluster":"cluster-1","domain":"example.test","port":8000,"pod":{"serviceAccountName":"tenant-runtime","containers":[{"name":"a2a-server","image":"example/native:test"}]},"routing":{"kind":"ingress","class":"nginx","issuer":"letsencrypt"},"service_account":{"name":"tenant-runtime","automount_token":false}}"#;
        let instance =
            Instance::parse(&json::parse(raw).unwrap(), |_| Ok("synthetic-token".into())).unwrap();
        assert!(!instance.borrow().service_account.unwrap().automount_token);
        for (from, to) in [
            ("\"name\":\"tenant-runtime\"", "\"name\":\"other\""),
            ("tenant-runtime", "default"),
            ("\"automount_token\":false", "\"automount_token\":\"false\""),
            ("\"automount_token\":false", "\"unexpected\":false"),
        ] {
            assert!(
                Instance::parse(&json::parse(&raw.replace(from, to)).unwrap(), |_| Ok(
                    "synthetic-token".into()
                ))
                .is_err(),
                "{from}"
            );
        }
    }
}
