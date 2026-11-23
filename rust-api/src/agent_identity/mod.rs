//! Pure provisioning contracts. Persona names never imply authorization.
use crate::{
    json::{self, Object, Value},
    keycloak_admin::valid_realm,
};
use std::collections::BTreeSet;
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Configuration,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub provisioning_id: String,
    pub persona_id: String,
    pub display_name: String,
    pub realm_name: String,
    pub realm_roles: Vec<String>,
    pub groups: Vec<String>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Workload {
    pub namespace: String,
    pub service_account: String,
    pub client_id: String,
    pub username: String,
    pub email: String,
    pub spiffe_id: String,
}
fn field(o: &Object, name: &str, max: usize) -> Result<String, Error> {
    match o.get(name) {
        Some(Value::String(s))
            if !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control) =>
        {
            Ok(s.clone())
        }
        _ => Err(Error::Invalid),
    }
}
fn claims(o: &Object, name: &str) -> Result<Vec<String>, Error> {
    let Some(Value::Array(a)) = o.get(name) else {
        return Err(Error::Invalid);
    };
    if a.len() > 1024 {
        return Err(Error::Invalid);
    }
    let mut result = BTreeSet::new();
    for v in a {
        let Value::String(s) = v else {
            return Err(Error::Invalid);
        };
        let s = s.trim().to_lowercase();
        if s.is_empty() {
            continue;
        }
        if s.len() > 63
            || !s.as_bytes()[0].is_ascii_alphanumeric()
            || !s
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        {
            return Err(Error::Invalid);
        }
        result.insert(s);
    }
    if result.is_empty() {
        return Err(Error::Invalid);
    }
    Ok(result.into_iter().collect())
}
impl Request {
    pub fn parse(body: &[u8], catalog: &Value) -> Result<Self, Error> {
        if body.len() > 65536 {
            return Err(Error::Invalid);
        }
        let Value::Object(o) = json::parse(std::str::from_utf8(body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        if o.keys().any(|k| {
            !matches!(
                k.as_str(),
                "provisioning_id"
                    | "persona_id"
                    | "display_name"
                    | "realm_name"
                    | "realm_roles"
                    | "groups"
            )
        }) {
            return Err(Error::Invalid);
        }
        let Value::Object(catalog) = catalog else {
            return Err(Error::Configuration);
        };
        let Some(Value::Object(known)) = catalog.get("roles") else {
            return Err(Error::Configuration);
        };
        let roles = claims(&o, "realm_roles")?;
        if roles
            .iter()
            .any(|s| matches!(s.as_str(), "admin" | "a2a-admin") || !known.contains_key(s))
        {
            return Err(Error::Invalid);
        }
        let realm = field(&o, "realm_name", 255)?;
        if !valid_realm(&realm) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            provisioning_id: field(&o, "provisioning_id", 255)?,
            persona_id: field(&o, "persona_id", 255)?,
            display_name: field(&o, "display_name", 100)?,
            realm_name: realm,
            realm_roles: roles,
            groups: claims(&o, "groups")?,
        })
    }
    pub fn workload(&self, namespace: &str, trust_domain: &str) -> Result<Workload, Error> {
        let trust = trust_domain.trim().to_ascii_lowercase();
        let label = |s: &str| {
            !s.is_empty()
                && s.len() <= 63
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !s.starts_with('-')
                && !s.ends_with('-')
        };
        if !label(namespace) || trust.len() > 253 || !trust.split('.').all(label) {
            return Err(Error::Configuration);
        }
        let mut persona = String::new();
        for ch in self.persona_id.to_lowercase().chars() {
            if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
                persona.push(ch)
            } else if !persona.is_empty() && !persona.ends_with('-') {
                persona.push('-')
            }
        }
        let persona = persona.trim_end_matches('-');
        if persona.is_empty() {
            return Err(Error::Invalid);
        }
        let digest = digest(self.provisioning_id.as_bytes());
        let short = &digest[..10];
        let service_account = format!("ct-agent-{}-{short}", &persona[..persona.len().min(34)]);
        let username = format!("ct-{}-{short}", &persona[..persona.len().min(24)]);
        Ok(Workload {
            namespace: namespace.into(),
            client_id: service_account.clone(),
            email: format!("{username}@agents.invalid"),
            username,
            spiffe_id: format!("spiffe://{trust}/ns/{namespace}/sa/{service_account}"),
            service_account,
        })
    }
    pub fn receipt(
        &self,
        workload: &Workload,
        subject: &str,
        catalog: &Value,
    ) -> Result<Value, Error> {
        if subject.is_empty() || subject.len() > 256 || subject.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        let strings =
            |a: &Vec<String>| Value::Array(a.iter().cloned().map(Value::String).collect());
        Ok(Value::Object(Object::from([
            (
                "provisioning_id".into(),
                Value::String(self.provisioning_id.clone()),
            ),
            ("persona_id".into(), Value::String(self.persona_id.clone())),
            (
                "spiffe_id".into(),
                Value::String(workload.spiffe_id.clone()),
            ),
            ("keycloak_subject".into(), Value::String(subject.into())),
            ("username".into(), Value::String(workload.username.clone())),
            (
                "display_name".into(),
                Value::String(self.display_name.clone()),
            ),
            ("email".into(), Value::String(workload.email.clone())),
            (
                "keycloak_realm".into(),
                Value::String(self.realm_name.clone()),
            ),
            ("realm_roles".into(), strings(&self.realm_roles)),
            ("groups".into(), strings(&self.groups)),
            (
                "opa_policy_binding_id".into(),
                Value::String(format!(
                    "spiffe-keycloak:sha256:{}",
                    digest(format!("{}:{subject}", workload.spiffe_id).as_bytes())
                )),
            ),
            (
                "opa_policy_revision".into(),
                Value::String(format!(
                    "sha256:{}",
                    digest(policy_json(catalog)?.as_bytes())
                )),
            ),
            (
                "provenance_id".into(),
                Value::String(format!(
                    "ctprov_{}",
                    &digest(self.provisioning_id.as_bytes())[..32]
                )),
            ),
        ])))
    }
}
fn digest(b: &[u8]) -> String {
    crate::hash::sha256(b)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
// Match Python json.dumps(sort_keys=True, separators=(',', ':'), ensure_ascii=True).
fn policy_json(value: &Value) -> Result<String, Error> {
    Ok(match value {
        Value::Object(o) => {
            let mut fields: Vec<_> = o.iter().collect();
            fields.sort_by(|a, b| a.0.cmp(b.0));
            format!(
                "{{{}}}",
                fields
                    .into_iter()
                    .map(|(k, v)| Ok(format!(
                        "{}:{}",
                        policy_json(&Value::String(k.clone()))?,
                        policy_json(v)?
                    )))
                    .collect::<Result<Vec<_>, Error>>()?
                    .join(",")
            )
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter()
                .map(policy_json)
                .collect::<Result<Vec<_>, _>>()?
                .join(",")
        ),
        Value::String(_) => {
            let mut result = String::new();
            for ch in json::encode(value).chars() {
                if ch.is_ascii() && ch != '\u{7f}' {
                    result.push(ch)
                } else {
                    for unit in ch.encode_utf16(&mut [0; 2]) {
                        result.push_str(&format!("\\u{unit:04x}"))
                    }
                }
            }
            result
        }
        Value::Number(_) => {
            let s = crate::protocol::models::python_text(value);
            if matches!(s.as_str(), "inf" | "-inf" | "nan") {
                return Err(Error::Configuration);
            }
            s
        }
        _ => json::encode(value),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Object {
        let Value::Object(o) = json::parse(include_str!(
            "../../tests/fixtures/agent_identity_contract.json"
        ))
        .unwrap() else {
            panic!()
        };
        o
    }
    #[test]
    fn matches_python_names_authority_and_receipt_hashes() {
        let f = fixture();
        let catalog = f.get("catalog").unwrap();
        let request =
            Request::parse(json::encode(f.get("request").unwrap()).as_bytes(), catalog).unwrap();
        assert_eq!(request.realm_roles, vec!["line-manager"]);
        assert_eq!(request.groups, vec!["engineering"]);
        let w = request.workload("a2a-server", " CODETETHER.RUN ").unwrap();
        assert_eq!(
            Some(&Value::String(w.service_account.clone())),
            f.get("service_account")
        );
        assert_eq!(w.client_id, w.service_account);
        assert_eq!(
            request.receipt(&w, "keycloak-subject", catalog).unwrap(),
            *f.get("receipt").unwrap()
        );
        assert_eq!(w, request.workload("a2a-server", "codetether.run").unwrap());
    }
    #[test]
    fn refuses_privileged_unknown_and_missing_authority() {
        let f = fixture();
        let Value::Object(mut body) = f.get("request").unwrap().clone() else {
            panic!()
        };
        for roles in [
            r#"["admin"]"#,
            r#"["a2a-admin"]"#,
            r#"["made-up"]"#,
            "[]",
            r#"["   "]"#,
            r#"["line-manager",false]"#,
        ] {
            body.insert("realm_roles".into(), json::parse(roles).unwrap());
            assert_eq!(
                Request::parse(
                    json::encode(&Value::Object(body.clone())).as_bytes(),
                    f.get("catalog").unwrap()
                ),
                Err(Error::Invalid)
            );
        }
        body.insert(
            "realm_roles".into(),
            json::parse(r#"["line-manager"]"#).unwrap(),
        );
        body.insert("groups".into(), Value::Array(vec![]));
        assert_eq!(
            Request::parse(
                json::encode(&Value::Object(body)).as_bytes(),
                f.get("catalog").unwrap()
            ),
            Err(Error::Invalid)
        );
    }
    #[test]
    fn namespace_and_trust_domain_cannot_change_the_spiffe_path() {
        let f = fixture();
        let mut request = Request::parse(
            json::encode(f.get("request").unwrap()).as_bytes(),
            f.get("catalog").unwrap(),
        )
        .unwrap();
        for (ns, trust) in [
            ("../other", "codetether.run"),
            ("a2a-server", "evil/path"),
            ("a2a-server", "a..b"),
            ("a2a-server", ""),
            ("-bad", "codetether.run"),
        ] {
            assert_eq!(request.workload(ns, trust), Err(Error::Configuration));
        }
        request.persona_id = "!!!".into();
        assert_eq!(
            request.workload("a2a-server", "codetether.run"),
            Err(Error::Invalid)
        );
        request.persona_id = "a".repeat(255);
        let w = request.workload("a2a-server", "codetether.run").unwrap();
        assert!(w.service_account.len() <= 63);
        assert!(w.username.len() <= 40);
        request.provisioning_id = "different".into();
        assert_ne!(w, request.workload("a2a-server", "codetether.run").unwrap());
    }
}

pub mod kubernetes;

pub mod keycloak_client;

pub mod keycloak_account;

pub mod keycloak_groups;

pub mod forgejo;
