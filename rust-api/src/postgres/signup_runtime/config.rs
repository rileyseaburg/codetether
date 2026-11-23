use super::*;
use crate::{
    identity::tenant_realm::{Import, Input},
    json,
};
use std::{path::Path, time::Duration};
impl Settings {
    pub fn load(path: &Path) -> Result<Self, &'static str> {
        let raw = crate::forgejo::config::read(path, 32768)
            .map_err(|_| "unavailable signup configuration")?;
        Self::parse(&raw, |p| {
            crate::forgejo::config::read(p, 4096).map_err(|_| ())
        })
        .map_err(|_| "invalid signup configuration")
    }
    fn parse(raw: &str, mut read: impl FnMut(&Path) -> Result<String, ()>) -> Result<Self, ()> {
        let Value::Object(o) = json::parse(raw).map_err(|_| ())? else {
            return Err(());
        };
        let fields = [
            "vault_address",
            "vault_token_file",
            "vault_mount",
            "keycloak_address",
            "keycloak_gateway_token_file",
            "service_secret_version",
            "service_realm",
            "service_client",
            "domain",
            "public_keycloak_origin",
            "web_redirects",
            "web_origins",
            "mobile_redirects",
            "allowed_plans",
            "requests_per_minute",
        ];
        if o.len() != fields.len() || o.keys().any(|k| !fields.contains(&k.as_str())) {
            return Err(());
        }
        let text = |k| match o.get(k) {
            Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
            _ => Err(()),
        };
        let list = |k| match o.get(k) {
            Some(Value::Array(v)) => v
                .iter()
                .map(|v| match v {
                    Value::String(s) => Ok(s.clone()),
                    _ => Err(()),
                })
                .collect::<Result<Vec<_>, _>>(),
            _ => Err(()),
        };
        let client = |key| {
            let a: std::net::SocketAddr = text(key)?.parse().map_err(|_| ())?;
            if a.port() == 0 {
                return Err(());
            }
            LocalClient::new(a, Duration::from_secs(15)).map_err(|_| ())
        };
        let mut token = |key| {
            let p = text(key)?;
            if !Path::new(&p).is_absolute() {
                return Err(());
            }
            let t = read(Path::new(&p))?;
            Ok(t.trim_end_matches(['\r', '\n']).to_owned())
        };
        let vault = Store::new(
            client("vault_address")?,
            token("vault_token_file")?,
            text("vault_mount")?,
        )
        .map_err(|_| ())?;
        let keycloak = client("keycloak_address")?
            .with_bearer(&token("keycloak_gateway_token_file")?)
            .map_err(|_| ())?;
        let service_secret = vault
            .resolve(&text("service_secret_version")?)
            .map_err(|_| ())?;
        let service_realm = text("service_realm")?;
        let service_client = text("service_client")?;
        if service_realm.len() > 255
            || service_realm == "."
            || service_realm == ".."
            || !service_realm
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            || service_client.len() > 255
            || service_client.chars().any(char::is_control)
        {
            return Err(());
        }
        let domain = text("domain")?;
        let public_keycloak_origin = text("public_keycloak_origin")?;
        if !crate::identity::tenant_realm::uri(&public_keycloak_origin, false, true) {
            return Err(());
        }
        let web_redirects = list("web_redirects")?;
        let web_origins = list("web_origins")?;
        let mobile_redirects = list("mobile_redirects")?;
        if web_origins.is_empty() {
            return Err(());
        }
        Import::new(Input {
            slug: "config-validation",
            domain: &domain,
            tenant_id: "validate",
            operation_id: "validate",
            admin_id: "validate",
            email: "validate@example.test",
            password: "validation-only",
            first_name: "",
            last_name: "",
            email_verified: false,
            api_secret: "validation-only-secret-not-transmitted",
            web_redirects: &web_redirects.iter().map(String::as_str).collect::<Vec<_>>(),
            web_origins: &web_origins.iter().map(String::as_str).collect::<Vec<_>>(),
            mobile_redirects: &mobile_redirects
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        })
        .map_err(|_| ())?;
        let plans = list("allowed_plans")?
            .iter()
            .map(|p| Plan::parse(p).ok_or(()))
            .collect::<Result<Vec<_>, _>>()?;
        if plans.is_empty() || plans.len() > 3 {
            return Err(());
        }
        let limit = match o.get("requests_per_minute") {
            Some(Value::Number(n)) => n.as_str().parse::<u32>().map_err(|_| ())?,
            _ => return Err(()),
        };
        if !(1..=10000).contains(&limit) {
            return Err(());
        }
        Ok(Self {
            vault,
            keycloak,
            service_secret,
            service_realm,
            service_client,
            domain,
            public_keycloak_origin,
            web_redirects,
            web_origins,
            mobile_redirects,
            plans,
            limit,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn valid() -> String {
        r#"{"vault_address":"127.0.0.1:8200","vault_token_file":"/fixture/token","vault_mount":"secret","keycloak_address":"127.0.0.1:8080","keycloak_gateway_token_file":"/fixture/gateway","service_secret_version":"/v1/secret/data/service/keycloak?version=1","service_realm":"master","service_client":"provisioner","domain":"example.test","public_keycloak_origin":"https://auth.example.test","web_redirects":["https://app.example.test/callback"],"web_origins":["https://app.example.test"],"mobile_redirects":["codetether://callback/app"],"allowed_plans":["free"],"requests_per_minute":10}"#.into()
    }
    #[test]
    fn validates_destinations_versions_and_explicit_public_plans() {
        assert!(Settings::parse(&valid(), |_| Ok("synthetic-token\n".into())).is_ok());
        for (before, after) in [
            ("127.0.0.1:8200", "192.168.50.1:8200"),
            ("127.0.0.1:8200", "127.0.0.1:0"),
            ("/fixture/token", "relative-token"),
            ("?version=1", "?version=0"),
            (
                "https://app.example.test/callback",
                "https://app.example.test/*",
            ),
            ("\"free\"", "\"admin\""),
            ("\"requests_per_minute\":10", "\"requests_per_minute\":0"),
            ("https://auth.example.test", "http://auth.example.test"),
        ] {
            assert!(
                Settings::parse(&valid().replace(before, after), |_| Ok(
                    "synthetic-token".into()
                ))
                .is_err(),
                "{before}"
            );
        }
        assert!(Settings::parse(&valid(), |_| Err(())).is_err());
    }
}
