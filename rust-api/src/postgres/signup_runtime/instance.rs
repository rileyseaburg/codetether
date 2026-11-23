use super::*;
use crate::{
    instance_scaling::Plan as Tier,
    tenant_instance::{Config, Routing, Scope, api},
};
use std::{path::Path, time::Duration};
pub(super) struct Instance {
    client: LocalClient,
    cluster: String,
    domain: String,
    pod: Object,
    port: u16,
    routing: Route,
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
        if o.len() != fields.len() || fields.iter().any(|k| !o.contains_key(*k)) {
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
        let result = Self {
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
            client: &self.client,
            cluster: &self.cluster,
            config: Config {
                pod: &self.pod,
                domain: &self.domain,
                port: self.port,
                routing,
            },
            gateway_controller,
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
        Ok(Value::Object(Object::from([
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
        ])))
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
