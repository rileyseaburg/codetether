//! Tenant-owned cronjob history with stable pagination and bounded responses.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response},
    json::Value,
    policy::access::IdentityVerifier,
};
use std::collections::BTreeSet;
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/cronjobs/")?.strip_suffix("/runs")?,
    )
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let (tenant, _) = match authorize(identity, &services, "cronjobs:read") {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    let Some(id) = route(request.path()) else {
        return failure(404, "not_found");
    };
    let Some((page, size)) = pagination(request) else {
        return failure(422, "invalid_pagination");
    };
    let offset = (i64::from(page) - 1) * i64::from(size);
    let result = (|| {
        let mut connection = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let setting = connection
            .query("SET LOCAL statement_timeout='15s'", &[])
            .map_err(|_| Error::Unavailable)?;
        if setting.command != "SET" || setting.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        let row = one(
            &mut connection,
            include_str!("../../sql/cronjob_history.sql"),
            &[
                Some(&id),
                Some(&tenant),
                Some(&size.to_string()),
                Some(&offset.to_string()),
                Some(&page.to_string()),
            ],
        )?;
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(row)
    })();
    match result {
        Ok(Some(row)) if row.get("too_large") == Some(&Value::Bool(true)) => {
            failure(413, "history_page_too_large")
        }
        Ok(Some(row)) => no_store(Response::json(200, &Value::Object(row))),
        Ok(None) => failure(404, "cronjob_not_found"),
        Err(_) => failure(503, "history_unavailable"),
    }
}
fn pagination(request: &Request) -> Option<(i32, i32)> {
    if !request.body.is_empty() {
        return None;
    }
    let mut page = 1;
    let mut size = 20;
    let mut seen = BTreeSet::new();
    for part in request
        .target
        .split_once('?')
        .map_or("", |(_, query)| query)
        .split('&')
        .filter(|v| !v.is_empty())
    {
        let (key, value) = part.split_once('=')?;
        let decode = crate::conversations::session_listing_http::decode;
        let key = decode(key)?;
        let value = decode(value)?.parse::<i32>().ok()?;
        if !seen.insert(key.clone()) || value < 1 {
            return None;
        }
        match key.as_str() {
            "page" => page = value,
            "page_size" if value <= 100 => size = value,
            _ => return None,
        }
    }
    Some((page, size))
}
