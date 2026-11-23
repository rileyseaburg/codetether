//! Tenant DNS and tunnel operations through an operator-owned HTTPS gateway.
//! The caller must serialize all writers to the configured tunnel and journal
//! attempts before calling; uncertain writes are never automatically retried.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Conflict,
    Rejected(u16),
    Unknown,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub phase: &'static str,
    pub cause: Error,
    /// A confirmed DNS receipt remains available if tunnel configuration fails.
    pub dns_record_id: Option<String>,
}
pub struct Config {
    zone: String,
    account: String,
    tunnel: String,
    domain: String,
    service: String,
    no_tls_verify: bool,
}
fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}
fn identifier(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}
impl Config {
    pub fn new(
        zone: String,
        account: String,
        tunnel: String,
        domain: String,
        service: String,
        no_tls_verify: bool,
    ) -> Result<Self, Error> {
        if ![&zone, &account, &tunnel].iter().all(|s| identifier(s))
            || domain.len() > 253
            || !domain.contains('.')
            || !domain.split('.').all(label)
            || service.len() > 2048
            || !(service.starts_with("https://") || service.starts_with("http://"))
            || service.split_once("://").is_none_or(|(_, s)| s.is_empty())
            || service.bytes().any(|b| b <= 32 || b >= 127)
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            zone,
            account,
            tunnel,
            domain,
            service,
            no_tls_verify,
        })
    }
    pub(crate) fn hostname(&self, subdomain: &str, tenant: &str) -> Result<String, Error> {
        if !label(subdomain)
            || tenant.is_empty()
            || tenant.len() > 255
            || tenant.chars().any(char::is_control)
        {
            return Err(Error::Invalid);
        }
        let name = format!("{subdomain}.{}", self.domain);
        if name.len() > 253 {
            return Err(Error::Invalid);
        }
        Ok(name)
    }
    fn dns_path(&self) -> String {
        format!("/client/v4/zones/{}/dns_records", self.zone)
    }
    fn tunnel_path(&self) -> String {
        format!(
            "/client/v4/accounts/{}/cfd_tunnel/{}/configurations",
            self.account, self.tunnel
        )
    }
    fn rule(&self, hostname: &str) -> Value {
        Value::Object(Object::from([
            ("hostname".into(), Value::String(hostname.into())),
            ("service".into(), Value::String(self.service.clone())),
            (
                "originRequest".into(),
                Value::Object(Object::from([(
                    "noTLSVerify".into(),
                    Value::Bool(self.no_tls_verify),
                )])),
            ),
        ]))
    }
}
fn string<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    match o.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Unknown),
    }
}
fn object(v: &Value) -> Result<&Object, Error> {
    match v {
        Value::Object(o) => Ok(o),
        _ => Err(Error::Unknown),
    }
}
fn request(
    client: &LocalClient,
    method: &str,
    path: &str,
    body: Option<&Value>,
    authorize: &mut impl FnMut() -> bool,
) -> Result<Value, Error> {
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let encoded = body.map(json::encode).unwrap_or_default();
    let response = match method {
        "GET" => client.get_json(path),
        "POST" => client.post_json(path, encoded.as_bytes()),
        "PUT" => client.put_json(path, encoded.as_bytes()),
        "DELETE" => client.delete_json(path, &[]),
        _ => return Err(Error::Invalid),
    }
    .map_err(|_| Error::Unknown)?;
    if !(200..300).contains(&response.status) {
        return Err(Error::Rejected(response.status));
    }
    let value = json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Unknown)?)
        .map_err(|_| Error::Unknown)?;
    let data = object(&value)?;
    if data.get("success") != Some(&Value::Bool(true)) {
        return Err(Error::Unknown);
    }
    data.get("result").cloned().ok_or(Error::Unknown)
}
fn record(config: &Config, value: &Value, hostname: &str, tenant: &str) -> Result<String, Error> {
    let o = object(value)?;
    if string(o, "type")? != "CNAME"
        || string(o, "name")? != hostname
        || string(o, "content")? != config.domain
        || string(o, "comment")? != format!("Tenant: {tenant}")
        || o.get("proxied") != Some(&Value::Bool(true))
    {
        return Err(Error::Conflict);
    }
    let id = string(o, "id")?;
    if !identifier(id) {
        return Err(Error::Unknown);
    }
    Ok(id.into())
}
fn find(
    config: &Config,
    client: &LocalClient,
    hostname: &str,
    tenant: &str,
    authorize: &mut impl FnMut() -> bool,
) -> Result<Option<String>, Error> {
    let result = request(
        client,
        "GET",
        &format!(
            "{}?name={hostname}&type=CNAME&per_page=2",
            config.dns_path()
        ),
        None,
        authorize,
    )?;
    match result {
        Value::Array(records) if records.is_empty() => Ok(None),
        Value::Array(records) if records.len() == 1 => {
            record(config, &records[0], hostname, tenant).map(Some)
        }
        Value::Array(_) => Err(Error::Conflict),
        _ => Err(Error::Unknown),
    }
}
fn routing(
    config: &Config,
    result: &Value,
    hostname: &str,
) -> Result<(Object, Vec<Value>, Option<usize>), Error> {
    let current = object(result)?.get("config").ok_or(Error::Unknown)?;
    let mut current = object(current)?.clone();
    let Some(Value::Array(ingress)) = current.remove("ingress") else {
        return Err(Error::Unknown);
    };
    // A valid remotely managed tunnel ends in a catch-all. Never manufacture one
    // or reorder other hosts/path routes when the upstream configuration is bad.
    if ingress.is_empty() || ingress.len() > 10000 || ingress.iter().any(|v| object(v).is_err()) {
        return Err(Error::Unknown);
    }
    let last = object(ingress.last().ok_or(Error::Unknown)?)?;
    if last.contains_key("hostname")
        || last.contains_key("path")
        || string(last, "service").is_err()
    {
        return Err(Error::Conflict);
    }
    if ingress[..ingress.len() - 1].iter().any(|v| {
        let o = object(v).expect("ingress objects validated above");
        !o.contains_key("hostname") && !o.contains_key("path")
    }) {
        return Err(Error::Conflict);
    }
    let expected = config.rule(hostname);
    let matches: Vec<usize> = ingress
        .iter()
        .enumerate()
        .filter_map(|(i, v)| {
            (object(v).ok()?.get("hostname") == Some(&Value::String(hostname.into()))).then_some(i)
        })
        .collect();
    if matches.len() > 1 {
        return Err(Error::Conflict);
    }
    let index = matches.first().copied();
    if index.is_some_and(|i| ingress[i] != expected) {
        return Err(Error::Conflict);
    }
    Ok((current, ingress, index))
}
fn tunnel(
    config: &Config,
    client: &LocalClient,
    hostname: &str,
    remove: bool,
    authorize: &mut impl FnMut() -> bool,
) -> Result<(), Error> {
    let result = request(client, "GET", &config.tunnel_path(), None, authorize)?;
    let (mut current, mut ingress, index) = routing(config, &result, hostname)?;
    let expected = config.rule(hostname);
    if let Some(i) = index {
        if !remove {
            return Ok(());
        }
        ingress.remove(i);
    } else if remove {
        return Ok(());
    } else {
        ingress.insert(ingress.len() - 1, expected);
    }
    current.insert("ingress".into(), Value::Array(ingress));
    let expected = Value::Object(current);
    let body = Value::Object(Object::from([("config".into(), expected.clone())]));
    let receipt = request(client, "PUT", &config.tunnel_path(), Some(&body), authorize)?;
    if object(&receipt)?.get("config") != Some(&expected) {
        return Err(Error::Unknown);
    }
    Ok(())
}
/// Creates/reuses only a matching tenant-tagged record, then configures ingress.
/// Caller-owned durable operation admission and tunnel-wide serialization are
/// required. The transport itself does not implement workflow retries.
pub fn setup(
    config: &Config,
    client: &LocalClient,
    subdomain: &str,
    tenant: &str,
    mut authorize: impl FnMut() -> bool,
) -> Result<String, Failure> {
    let fail = |cause| Failure {
        phase: "dns",
        cause,
        dns_record_id: None,
    };
    let hostname = config.hostname(subdomain, tenant).map_err(fail)?;
    let id = match find(config, client, &hostname, tenant, &mut authorize).map_err(fail)? {
        Some(id) => id,
        None => {
            let body = Value::Object(Object::from([
                ("type".into(), Value::String("CNAME".into())),
                ("name".into(), Value::String(hostname.clone())),
                ("content".into(), Value::String(config.domain.clone())),
                ("proxied".into(), Value::Bool(true)),
                ("comment".into(), Value::String(format!("Tenant: {tenant}"))),
            ]));
            let result = request(
                client,
                "POST",
                &config.dns_path(),
                Some(&body),
                &mut authorize,
            )
            .map_err(fail)?;
            record(config, &result, &hostname, tenant).map_err(fail)?
        }
    };
    tunnel(config, client, &hostname, false, &mut authorize).map_err(|cause| Failure {
        phase: "tunnel",
        cause,
        dns_record_id: Some(id.clone()),
    })?;
    Ok(id)
}
/// Removes ingress first and then the matching tenant-owned DNS record. A
/// failed or uncertain ingress update prevents DNS deletion.
pub fn remove(
    config: &Config,
    client: &LocalClient,
    subdomain: &str,
    tenant: &str,
    mut authorize: impl FnMut() -> bool,
) -> Result<(), Failure> {
    let fail = |cause| Failure {
        phase: "dns",
        cause,
        dns_record_id: None,
    };
    let hostname = config.hostname(subdomain, tenant).map_err(fail)?;
    let id = find(config, client, &hostname, tenant, &mut authorize).map_err(fail)?;
    tunnel(config, client, &hostname, true, &mut authorize).map_err(|cause| Failure {
        phase: "tunnel",
        cause,
        dns_record_id: id.clone(),
    })?;
    if let Some(id) = id {
        let fail = |cause| Failure {
            phase: "dns_delete",
            cause,
            dns_record_id: Some(id.clone()),
        };
        let receipt = request(
            client,
            "DELETE",
            &format!("{}/{}", config.dns_path(), id),
            None,
            &mut authorize,
        )
        .map_err(fail)?;
        if string(object(&receipt).map_err(fail)?, "id").map_err(fail)? != id {
            return Err(fail(Error::Unknown));
        }
    }
    Ok(())
}

/// Read-only evidence for durable provisioning recovery. This is not an atomic
/// provider snapshot; callers must serialize all writers to the shared tunnel.
#[derive(Debug, PartialEq, Eq)]
pub struct Observation {
    pub hostname: String,
    pub dns_record_id: Option<String>,
    pub ingress_configured: bool,
}
impl Observation {
    pub fn complete(&self) -> bool {
        self.dns_record_id.is_some() && self.ingress_configured
    }
}
/// Inspect exact tenant ownership and ingress intent without creating, updating,
/// or deleting anything. Missing pieces are reported as partial, never repaired.
pub fn inspect(
    config: &Config,
    client: &LocalClient,
    subdomain: &str,
    tenant: &str,
    mut authorize: impl FnMut() -> bool,
) -> Result<Observation, Error> {
    let hostname = config.hostname(subdomain, tenant)?;
    let first = find(config, client, &hostname, tenant, &mut authorize)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let result = request(client, "GET", &config.tunnel_path(), None, &mut authorize)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let (_, _, index) = routing(config, &result, &hostname)?;
    let last = find(config, client, &hostname, tenant, &mut authorize)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    if first != last {
        return Err(Error::Conflict);
    }
    Ok(Observation {
        hostname,
        dns_record_id: last,
        ingress_configured: index.is_some(),
    })
}

impl Config {
    pub(crate) fn coordination_key(&self) -> String {
        format!("{}/{}", self.account, self.tunnel)
    }
    pub(crate) fn intent(&self, subdomain: &str, tenant: &str) -> Result<Object, Error> {
        Ok(Object::from([
            ("zone".into(), Value::String(self.zone.clone())),
            ("account".into(), Value::String(self.account.clone())),
            ("tunnel".into(), Value::String(self.tunnel.clone())),
            ("domain".into(), Value::String(self.domain.clone())),
            (
                "hostname".into(),
                Value::String(self.hostname(subdomain, tenant)?),
            ),
            ("service".into(), Value::String(self.service.clone())),
            ("no_tls_verify".into(), Value::Bool(self.no_tls_verify)),
        ]))
    }
}
