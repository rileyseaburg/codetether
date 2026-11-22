//! Durable workspace listing scoped to the verified caller before deduplication.
use super::{Session, Transaction, usage::Config};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{
        Opa, Rule,
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
use std::collections::BTreeMap;

pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    config: &Config,
    opa: &Opa,
    roles: &RoleConfig,
    now: &Timestamp,
) -> Option<Response> {
    if request.path() != "/v1/agent/workspaces/list" {
        return None;
    }
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => {
            return Some(failure(
                match error {
                    AccessError::Unauthenticated => 401,
                    AccessError::Forbidden => 403,
                    AccessError::Unavailable => 503,
                },
                "identity_unavailable",
            ));
        }
    };
    let Some(Value::String(tenant)) = user.get("tenant_id") else {
        return Some(failure(403, "tenant_required"));
    };
    if tenant.is_empty() {
        return Some(failure(403, "tenant_required"));
    }
    let resource = Object::from([("tenant_id".into(), Value::String(tenant.clone()))]);
    let input = match build_input(&user, "codebases:read", &resource, roles) {
        Ok(input) => input,
        Err(_) => return Some(failure(401, "invalid_identity")),
    };
    match opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return Some(failure(403, "forbidden")),
        Err(_) => return Some(failure(503, "policy_unavailable")),
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return Some(response);
    }
    let mut duplicates = None;
    for pair in request
        .target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
    {
        if let Some(("include_duplicates", value)) = pair.split_once('=') {
            if duplicates.is_some() {
                return Some(failure(422, "invalid_include_duplicates"));
            }
            duplicates = Some(match value {
                "true" | "1" => true,
                "false" | "0" => false,
                _ => return Some(failure(422, "invalid_include_duplicates")),
            });
        }
    }
    let result = (|| {
        let mut connection = Session::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| ())?;
        let now = now.isoformat();
        let result = connection
            .query(
                include_str!("../../sql/list_workspaces.sql"),
                &[Some(tenant), Some(&now)],
            )
            .map_err(|_| ())?;
        if result.transaction != Transaction::Idle
            || result.columns.len() != 1
            || !result.command.starts_with("SELECT ")
            || result.rows.len() > 4096
        {
            return Err(());
        }
        let mut rows = Vec::new();
        for row in result.rows {
            let [Some(raw)] = row.as_slice() else {
                return Err(());
            };
            let Value::Object(row) = json::parse(raw).map_err(|_| ())? else {
                return Err(());
            };
            for key in ["id", "name", "path"] {
                if !matches!(row.get(key), Some(Value::String(_))) {
                    return Err(());
                }
            }
            rows.push(row);
        }
        if !duplicates.unwrap_or(false) {
            rows = deduplicate(rows);
        }
        Ok(rows.into_iter().map(Value::Object).collect())
    })();
    Some(match result {
        Ok(rows) => no_store(Response::json(200, &Value::Array(rows))),
        Err(()) => failure(503, "workspace_listing_unavailable"),
    })
}
fn text<'a>(row: &'a Object, key: &str) -> &'a str {
    match row.get(key) {
        Some(Value::String(value)) => value,
        _ => "",
    }
}
fn deduplicate(rows: Vec<Object>) -> Vec<Object> {
    let mut groups: BTreeMap<String, Vec<Object>> = BTreeMap::new();
    let mut output = Vec::new();
    // SQL puts the preferred representative first. Paths are stored worker
    // paths, never expanded against the API process's home/current directory.
    for row in rows {
        let path = text(&row, "path");
        if path.is_empty() {
            output.push(row);
        } else {
            groups.entry(path.into()).or_default().push(row);
        }
    }
    for (_, group) in groups {
        let count = group.len();
        let mut rows = group.into_iter();
        let mut chosen = rows.next().expect("nonempty group");
        if count > 1 {
            chosen.insert(
                "aliases".into(),
                Value::Array(
                    rows.map(|row| Value::String(text(&row, "id").into()))
                        .collect(),
                ),
            );
            chosen.insert("duplicate_count".into(), Value::from(count as u64));
        }
        output.push(chosen);
    }
    output.sort_by(|a, b| {
        (text(a, "name"), text(a, "path"), text(a, "id")).cmp(&(
            text(b, "name"),
            text(b, "path"),
            text(b, "id"),
        ))
    });
    output
}
fn failure(status: u16, detail: &str) -> Response {
    no_store(Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    ))
}
fn no_store(mut response: Response) -> Response {
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}
