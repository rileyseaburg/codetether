//! Tenant-bound access to the conversion forwarding queue.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response},
    json::{self, Value},
    policy::access::IdentityVerifier,
};
use std::collections::BTreeSet;

pub fn matches(path: &str) -> bool {
    path == "/v1/analytics/pending-conversions"
        || path
            .strip_prefix("/v1/analytics/mark-forwarded/")
            .is_some_and(|s| !s.is_empty() && !s.contains('/'))
}
struct Input {
    platform: String,
    limit: u32,
    id: Option<String>,
    response: Option<String>,
}
impl Input {
    fn parse(request: &Request) -> Result<Self, ()> {
        let id = request
            .path()
            .strip_prefix("/v1/analytics/mark-forwarded/")
            .map(str::to_owned);
        if let Some(id) = &id
            && (id.len() != 36
                || !id.bytes().enumerate().all(|(i, b)| {
                    if [8, 13, 18, 23].contains(&i) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                }))
        {
            return Err(());
        }
        let mut input = Self {
            platform: "x".into(),
            limit: 100,
            id,
            response: None,
        };
        let mut seen = BTreeSet::new();
        for pair in request
            .target
            .split_once('?')
            .map_or("", |(_, q)| q)
            .split('&')
            .filter(|s| !s.is_empty())
        {
            let (k, v) = pair.split_once('=').ok_or(())?;
            let decode = crate::conversations::session_listing_http::decode;
            let k = decode(k).ok_or(())?;
            let v = decode(v).ok_or(())?;
            if !seen.insert(k.clone()) {
                return Err(());
            }
            match k.as_str() {
                "platform" if ["x", "fb", "google"].contains(&v.as_str()) => input.platform = v,
                "limit" if input.id.is_none() => {
                    input.limit = v.parse().map_err(|_| ())?;
                    if !(1..=1000).contains(&input.limit) {
                        return Err(());
                    }
                }
                _ => return Err(()),
            }
        }
        if !request.body.is_empty() {
            if input.id.is_none() || request.body.len() > 65536 {
                return Err(());
            }
            let value =
                json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?;
            match value {
                Value::Null => {}
                Value::Object(ref o) if o.is_empty() => {}
                Value::Object(_) => input.response = Some(json::encode(&value)),
                _ => return Err(()),
            }
        }
        Ok(input)
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let (tenant, _) = match authorize(identity, &services, "analytics:admin") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let method = if request.path() == "/v1/analytics/pending-conversions" {
        "GET"
    } else {
        "POST"
    };
    if request.method != method {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), method.into()));
        return r;
    }
    let input = match Input::parse(request) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_conversion_request"),
    };
    let result = (|| {
        let mut connection = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let result = connection
            .query("SET LOCAL statement_timeout='15s'", &[])
            .map_err(|_| Error::Unavailable)?;
        if result.command != "SET" || result.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        // Platform is selected exclusively from the three literals in Input::parse.
        let p = &input.platform;
        let result = if let Some(id) = &input.id {
            let sql = format!(
                "WITH marked AS (UPDATE analytics_conversions c SET {p}_forwarded=TRUE,{p}_forwarded_at=NOW(),{p}_response=$3::jsonb FROM analytics_events e WHERE c.id=$2::uuid AND e.id=c.event_id AND e.tenant_id=$1 RETURNING c.id) SELECT jsonb_build_object('status','marked','conversion_id',id,'platform','{p}') FROM marked"
            );
            one(
                &mut connection,
                &sql,
                &[Some(&tenant), Some(id), input.response.as_deref()],
            )?
            .map(Value::Object)
        } else {
            let sql = format!(
                "SELECT jsonb_build_object('rows',COALESCE(jsonb_agg(to_jsonb(q) ORDER BY q.occurred_at,q.id),'[]'::jsonb)) FROM (SELECT c.id,c.event_id,c.conversion_type,c.conversion_value,c.currency,c.email,c.phone,c.user_id,c.workspace_id,c.x_click_id,c.fb_click_id,c.google_click_id,c.occurred_at FROM analytics_conversions c JOIN analytics_events e ON e.id=c.event_id AND e.tenant_id=$1 WHERE c.{p}_forwarded=FALSE ORDER BY c.occurred_at,c.id LIMIT $2::int) q"
            );
            let mut row = one(
                &mut connection,
                &sql,
                &[Some(&tenant), Some(&input.limit.to_string())],
            )?
            .ok_or(Error::Unavailable)?;
            Some(row.remove("rows").ok_or(Error::Unavailable)?)
        };
        command(&mut connection, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(result)
    })();
    match result {
        Ok(Some(v)) => no_store(Response::json(200, &v)),
        Ok(None) => failure(404, "conversion_not_found"),
        Err(_) => failure(503, "conversion_queue_unavailable"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_platform_uuid_and_body() {
        let req = |target: &str, body: &str| Request {
            method: "POST".into(),
            target: target.into(),
            headers: vec![],
            trailers: vec![],
            body: body.as_bytes().to_vec(),
        };
        let mark = "/v1/analytics/mark-forwarded/11111111-0000-0000-0000-000000000001";
        assert!(Input::parse(&req(mark, r#"{"ok":true}"#)).is_ok());
        for suffix in [
            "?platform=x;DROP",
            "?platform=unknown",
            "?limit=1",
            "?platform=x&platform=fb",
        ] {
            assert!(Input::parse(&req(&format!("{mark}{suffix}"), "")).is_err());
        }
        for body in ["[]", "true", r#"{"a":1,"a":2}"#] {
            assert!(Input::parse(&req(mark, body)).is_err());
        }
        assert!(Input::parse(&req("/v1/analytics/mark-forwarded/not-uuid", "")).is_err());
        assert!(Input::parse(&req("/v1/analytics/pending-conversions?limit=0", "")).is_err());
    }
}
