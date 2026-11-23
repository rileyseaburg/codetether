//! Administrative email settings; credentials are encrypted by PostgreSQL pgcrypto.
use super::{
    Transaction,
    admin_directory::authorize,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
};
pub fn matches(path: &str) -> bool {
    route(path).is_some()
}
fn route(path: &str) -> Option<(&str, bool)> {
    let tail = path.strip_prefix("/v1/admin/tenants/")?;
    let (tenant, action) = tail.split_once('/')?;
    if tenant.is_empty()
        || tenant.len() > 1024
        || !tenant
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return None;
    }
    Some((
        tenant,
        match action {
            "email-settings" => false,
            "email-stats" => true,
            _ => return None,
        },
    ))
}
struct Settings {
    provider: String,
    key: String,
    email: String,
    name: Option<String>,
    reply: Option<String>,
    enabled: bool,
    limit: u32,
}
impl Settings {
    fn parse(body: &[u8]) -> Result<Self, Error> {
        if body.len() > 16384 {
            return Err(Error::Invalid);
        }
        let Value::Object(o) = json::parse(std::str::from_utf8(body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        if o.keys().any(|k| {
            ![
                "provider",
                "api_key",
                "from_email",
                "from_name",
                "reply_to_domain",
                "enabled",
                "daily_limit",
            ]
            .contains(&k.as_str())
        }) {
            return Err(Error::Invalid);
        }
        let string = |key: &str, max: usize| -> Result<Option<String>, Error> {
            match o.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s))
                    if !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control) =>
                {
                    Ok(Some(s.clone()))
                }
                _ => Err(Error::Invalid),
            }
        };
        let email = string("from_email", 320)?.ok_or(Error::Invalid)?;
        if !email.contains('@') || email.chars().any(char::is_whitespace) {
            return Err(Error::Invalid);
        }
        let enabled = match o.get("enabled") {
            None => true,
            Some(Value::Bool(b)) => *b,
            _ => return Err(Error::Invalid),
        };
        let limit = match o.get("daily_limit") {
            None => 1000,
            Some(Value::Number(n)) => n.as_str().parse::<u32>().map_err(|_| Error::Invalid)?,
            _ => return Err(Error::Invalid),
        };
        if limit > i32::MAX as u32 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            provider: string("provider", 64)?.unwrap_or_else(|| "sendgrid".into()),
            key: string("api_key", 8192)?.ok_or(Error::Invalid)?,
            email,
            name: string("from_name", 256)?,
            reply: string("reply_to_domain", 253)?,
            enabled,
            limit,
        })
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    if let Err(e) = authorize(identity, &services) {
        return failure(
            if e == Error::Forbidden { 403 } else { 503 },
            "admin_email_denied",
        );
    }
    let Some((tenant, stats)) = route(request.path()) else {
        return failure(404, "not_found");
    };
    if request.method != "GET" && (stats || request.method != "POST") {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push((
            "Allow".into(),
            if stats { "GET" } else { "GET, POST" }.into(),
        ));
        return r;
    }
    let query = request.target.split_once('?').map(|(_, q)| q);
    let days = match query {
        None => 30,
        Some(q) if stats => match q.strip_prefix("days=").and_then(|s| s.parse::<u32>().ok()) {
            Some(n) if (1..=3650).contains(&n) => n,
            _ => return failure(422, "invalid_email_query"),
        },
        _ => return failure(422, "invalid_email_query"),
    };
    let settings = if request.method == "POST" {
        match Settings::parse(&request.body) {
            Ok(s) => Some(s),
            Err(_) => return failure(422, "invalid_email_settings"),
        }
    } else {
        if !request.body.is_empty() {
            return failure(422, "invalid_email_query");
        }
        None
    };
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        if c.batch("SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'")
            .map_err(|_| Error::Unavailable)?
            != Transaction::InTransaction
        {
            return Err(Error::Unavailable);
        }
        one(
            &mut c,
            "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
            &[Some(tenant)],
        )?;
        if let Some(s) = settings {
            if one(
                &mut c,
                "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR KEY SHARE",
                &[Some(tenant)],
            )?
            .is_none()
            {
                return Ok(None);
            }
            authorize(identity, &services)?;
            one(
                &mut c,
                include_str!("../../sql/admin_email_update.sql"),
                &[
                    Some(tenant),
                    Some(&s.provider),
                    Some(&s.key),
                    Some(&s.email),
                    s.name.as_deref(),
                    s.reply.as_deref(),
                    Some(if s.enabled { "true" } else { "false" }),
                    Some(&s.limit.to_string()),
                ],
            )?;
        }
        let row = if stats {
            one(
                &mut c,
                include_str!("../../sql/admin_email_stats.sql"),
                &[Some(tenant), Some(&days.to_string())],
            )?
        } else {
            one(
                &mut c,
                include_str!("../../sql/admin_email_settings.sql"),
                &[Some(tenant)],
            )?
        };
        command(&mut c, "COMMIT", Transaction::Idle)?;
        Ok::<Option<Object>, Error>(row)
    })();
    match result {
        Ok(Some(row)) => no_store(Response::json(200, &Value::Object(row))),
        Ok(None) => failure(404, "email_settings_not_found"),
        Err(Error::Forbidden) => failure(403, "admin_email_denied"),
        Err(_) => failure(503, "admin_email_unavailable"),
    }
}
