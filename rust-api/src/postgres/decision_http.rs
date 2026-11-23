//! Tenant-scoped audit history for human inspection of autonomous decisions.
use super::{
    Transaction,
    execution_claim::{Error, command, rows},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
use std::collections::BTreeSet;
pub const PATH: &str = "/v1/proactive/decisions";
pub const MARKETING_PATH: &str = "/v1/proactive/marketing/decisions";
struct Filter {
    source: Option<String>,
    kind: Option<String>,
    outcome: Option<String>,
    limit: u32,
    offset: u32,
}
impl Filter {
    fn parse(target: &str, marketing: bool) -> Result<Self, ()> {
        let mut result = Self {
            source: None,
            kind: None,
            outcome: None,
            limit: 50,
            offset: 0,
        };
        let mut seen = BTreeSet::new();
        for pair in target
            .split_once('?')
            .map_or("", |(_, query)| query)
            .split('&')
            .filter(|p| !p.is_empty())
        {
            let (key, value) = pair.split_once('=').ok_or(())?;
            let decode = crate::conversations::session_listing_http::decode;
            let key = decode(key).ok_or(())?;
            let value = decode(value).ok_or(())?;
            if !seen.insert(key.clone()) || value.contains('\0') {
                return Err(());
            }
            match key.as_str() {
                "limit" => {
                    result.limit = value.parse().map_err(|_| ())?;
                    if !(1..=200).contains(&result.limit) {
                        return Err(());
                    }
                }
                "offset" => {
                    result.offset = value.parse().map_err(|_| ())?;
                    if result.offset > i32::MAX as u32 {
                        return Err(());
                    }
                }
                "source" | "decision_type" | "outcome" if !marketing && value.len() <= 256 => {
                    if !value.is_empty() {
                        *match key.as_str() {
                            "source" => &mut result.source,
                            "decision_type" => &mut result.kind,
                            _ => &mut result.outcome,
                        } = Some(value);
                    }
                }
                _ => return Err(()),
            }
        }
        Ok(result)
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let marketing = request.path() == MARKETING_PATH;
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => return access_failure(error),
    };
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
    else {
        return failure(403, "tenant_required");
    };
    let input = match build_input(
        &user,
        if marketing {
            "proactive:read"
        } else {
            "decisions:read"
        },
        &Object::from([
            ("tenant_id".into(), Value::String(tenant.clone())),
            ("type".into(), Value::String("autonomous_decision".into())),
        ]),
        services.roles,
    ) {
        Ok(input) => input,
        Err(_) => return failure(401, "invalid_identity"),
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "policy_unavailable"),
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    let filter = match Filter::parse(&request.target, marketing) {
        Ok(filter) if request.body.is_empty() => filter,
        _ => return failure(422, "invalid_decision_filter"),
    };
    let result = (|| {
        let config = services.database;
        let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let data = rows(
            &mut connection,
            "SELECT to_jsonb(d) FROM autonomous_decisions d WHERE tenant_id=$1 AND ($2::text IS NULL OR source=$2) AND ($3::text IS NULL OR decision_type=$3) AND ($4::text IS NULL OR outcome=$4) AND (NOT $7::boolean OR source IN ('marketing_automation','marketing_orchestrator','marketing_loop')) ORDER BY created_at DESC,id LIMIT $5::integer OFFSET $6::integer",
            &[
                Some(tenant),
                filter.source.as_deref(),
                filter.kind.as_deref(),
                filter.outcome.as_deref(),
                Some(&filter.limit.to_string()),
                Some(&filter.offset.to_string()),
                Some(if marketing { "true" } else { "false" }),
            ],
        )?;
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(Value::Array(data.into_iter().map(Value::Object).collect()))
    })();
    match result {
        Ok(data) if json::encode(&data).len() <= 1024 * 1024 => {
            no_store(Response::json(200, &data))
        }
        Ok(_) => failure(413, "decision_page_too_large"),
        Err(_) => failure(503, "decisions_unavailable"),
    }
}
