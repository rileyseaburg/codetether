//! Cronjob inspection; configured backend metadata does not assert scheduler health.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    cron::Driver,
    http::{Request, Response},
    json::Value,
    policy::access::IdentityVerifier,
};
use std::collections::BTreeSet;
pub fn route(path: &str) -> Option<Option<String>> {
    if path == "/v1/cronjobs" {
        return Some(None);
    }
    crate::conversations::worker_sync_http::segment(path.strip_prefix("/v1/cronjobs/")?).map(Some)
}
pub fn configured_driver() -> Driver {
    let enabled = std::env::var("KNATIVE_ENABLED").is_ok_and(|v| v.eq_ignore_ascii_case("true"));
    crate::cron::Runtime::from_lookup("default", enabled, |key| std::env::var(key).ok()).driver
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    driver: Driver,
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
    let Some((page, size, enabled)) = filter(request, id.is_some()) else {
        return failure(422, "invalid_cronjob_filter");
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
            include_str!("../../sql/cronjob_read.sql"),
            &[
                Some(&tenant),
                id.as_deref(),
                Some(if enabled { "true" } else { "false" }),
                Some(&size.to_string()),
                Some(&offset.to_string()),
                Some(&page.to_string()),
                Some(driver.as_str()),
            ],
        )?
        .ok_or(Error::Unavailable)?;
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(row)
    })();
    match result {
        Ok(row) if row.get("too_large") == Some(&Value::Bool(true)) => {
            failure(413, "cronjob_page_too_large")
        }
        Ok(mut row) if id.is_some() => match row.remove("items") {
            Some(Value::Array(mut items)) if items.len() == 1 => {
                no_store(Response::json(200, &items.remove(0)))
            }
            Some(Value::Array(items)) if items.is_empty() => failure(404, "cronjob_not_found"),
            _ => failure(503, "cronjobs_unavailable"),
        },
        Ok(row) => no_store(Response::json(200, &Value::Object(row))),
        Err(_) => failure(503, "cronjobs_unavailable"),
    }
}
fn filter(request: &Request, detail: bool) -> Option<(i32, i32, bool)> {
    if !request.body.is_empty() || (detail && request.target.contains('?')) {
        return None;
    }
    let (mut page, mut size, mut enabled) = (1, 20, false);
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
        let value = decode(value)?;
        if !seen.insert(key.clone()) {
            return None;
        }
        match key.as_str() {
            "enabled_only" => {
                enabled = match value.as_str() {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => return None,
                }
            }
            "page" => {
                page = value.parse().ok()?;
                if page < 1 {
                    return None;
                }
            }
            "page_size" => {
                size = value.parse().ok()?;
                if !(1..=100).contains(&size) {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some((page, size, enabled))
}
