//! Immutable workload authority binding, committed before receipt publication.
//! Callers must authorize provisioning and verify external identity ownership.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
};
use crate::{
    identity::spiffe::SpiffeId,
    json::{self, Object, Value},
};
fn digest(value: &str) -> String {
    crate::hash::sha256(value.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn field<'a>(o: &'a Object, key: &str, max: usize) -> Result<&'a str, Error> {
    text(o, key)?
        .filter(|s| !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control))
        .ok_or(Error::Invalid)
}
fn claims(o: &Object, key: &str) -> Result<Value, Error> {
    let Some(Value::Array(values)) = o.get(key) else {
        return Err(Error::Invalid);
    };
    if values.is_empty() || values.len() > 1024 {
        return Err(Error::Invalid);
    }
    let mut last = None;
    for v in values {
        let Value::String(s) = v else {
            return Err(Error::Invalid);
        };
        if s.is_empty()
            || s.len() > 63
            || !s.as_bytes()[0].is_ascii_alphanumeric()
            || !s
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
            || last.is_some_and(|p: &String| p >= s)
            || (key == "realm_roles" && matches!(s.as_str(), "admin" | "a2a-admin"))
        {
            return Err(Error::Invalid);
        }
        last = Some(s);
    }
    Ok(Value::Array(values.clone()))
}
fn expected(receipt: &Value) -> Result<Object, Error> {
    let Value::Object(o) = receipt else {
        return Err(Error::Invalid);
    };
    let mut row = Object::new();
    for key in [
        "provisioning_id",
        "persona_id",
        "spiffe_id",
        "keycloak_subject",
        "keycloak_realm",
    ] {
        row.insert(
            key.into(),
            Value::String(field(o, key, if key == "spiffe_id" { 2048 } else { 255 })?.into()),
        );
    }
    let spiffe = field(o, "spiffe_id", 2048)?;
    SpiffeId::parse(spiffe).map_err(|_| Error::Invalid)?;
    if !crate::keycloak_admin::valid_realm(field(o, "keycloak_realm", 255)?) {
        return Err(Error::Invalid);
    }
    let binding = format!(
        "spiffe-keycloak:sha256:{}",
        digest(&format!("{spiffe}:{}", field(o, "keycloak_subject", 255)?))
    );
    let provenance = format!(
        "ctprov_{}",
        &digest(field(o, "provisioning_id", 255)?)[..32]
    );
    if field(o, "opa_policy_binding_id", 128)? != binding
        || field(o, "provenance_id", 128)? != provenance
    {
        return Err(Error::Invalid);
    }
    let revision = field(o, "opa_policy_revision", 128)?;
    if !revision.strip_prefix("sha256:").is_some_and(|h| {
        h.len() == 64
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(Error::Invalid);
    }
    row.insert("policy_binding_id".into(), Value::String(binding));
    row.insert("provenance_id".into(), Value::String(provenance));
    row.insert("policy_revision".into(), Value::String(revision.into()));
    row.insert("roles".into(), claims(o, "realm_roles")?);
    row.insert("groups".into(), claims(o, "groups")?);
    Ok(row)
}
/// Insert once or return an exact replay. All unique identities and the realm's
/// tenant mapping must agree; conflicts never overwrite prior authority.
pub fn save(config: &Config, receipt: &Value) -> Result<Object, Error> {
    let mut expected = expected(receipt)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let realm = field(&expected, "keycloak_realm", 255)?.to_string();
    let tenant = one(
        &mut c,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE realm_name=$1 FOR SHARE",
        &[Some(&realm)],
    )?;
    expected.insert(
        "tenant_id".into(),
        tenant
            .and_then(|o| o.get("id").cloned())
            .unwrap_or(Value::Null),
    );
    let encoded = json::encode(&Value::Object(expected.clone()));
    c.query("INSERT INTO agent_identity_bindings(provisioning_id,persona_id,spiffe_id,keycloak_subject,keycloak_realm,roles,groups,policy_binding_id,policy_revision,provenance_id,tenant_id) SELECT r->>'provisioning_id',r->>'persona_id',r->>'spiffe_id',r->>'keycloak_subject',r->>'keycloak_realm',ARRAY(SELECT jsonb_array_elements_text(r->'roles')),ARRAY(SELECT jsonb_array_elements_text(r->'groups')),r->>'policy_binding_id',r->>'policy_revision',r->>'provenance_id',r->>'tenant_id' FROM (SELECT $1::jsonb AS r) x ON CONFLICT DO NOTHING",&[Some(&encoded)]).map_err(|_|Error::Unavailable)?;
    let matches = rows(
        &mut c,
        "SELECT to_jsonb(b) FROM agent_identity_bindings b WHERE provisioning_id=$1 OR spiffe_id=$2 OR keycloak_subject=$3 OR policy_binding_id=$4 OR provenance_id=$5 FOR SHARE",
        &[
            text(&expected, "provisioning_id")?,
            text(&expected, "spiffe_id")?,
            text(&expected, "keycloak_subject")?,
            text(&expected, "policy_binding_id")?,
            text(&expected, "provenance_id")?,
        ],
    )?;
    if matches.len() != 1 || expected.iter().any(|(k, v)| matches[0].get(k) != Some(v)) {
        return Err(Error::Conflict);
    }
    command(&mut c, "COMMIT", Transaction::Idle)?;
    Ok(expected)
}
