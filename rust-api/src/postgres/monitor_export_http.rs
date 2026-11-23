//! Private snapshot staging followed by authorization-checked file delivery.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    execution_rest::{access_failure, failure},
    loop_http::Services,
    monitor_export::{self, Format},
    monitor_http::authorize,
};
use crate::{
    http::{Outgoing, Request, Response, download::Download},
    ids::Uuid,
};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    sync::Arc,
    time::{Duration, Instant},
};
pub fn recognizes(path: &str) -> bool {
    matches!(path, "/v1/monitor/export/json" | "/v1/monitor/export/csv")
}
fn scope<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
) -> Result<(String, String), Response> {
    let identity = runtime
        .authentication
        .authenticate(request)
        .map_err(access_failure)?;
    authorize(
        &identity,
        &Services {
            database: &runtime.database,
            opa: &runtime.opa,
            roles: &runtime.roles,
        },
        "monitor:read",
    )
    .map_err(|e| {
        failure(
            if e == Error::Forbidden { 403 } else { 503 },
            "monitor_export_unavailable",
        )
    })
}
fn query(request: &Request) -> Result<Option<u64>, ()> {
    if !request.body.is_empty() || request.target.len() > 16384 {
        return Err(());
    }
    let mut limit = 10000;
    let mut all = false;
    let mut seen = BTreeSet::new();
    let decode = crate::conversations::session_listing_http::decode;
    for part in request
        .target
        .split_once('?')
        .map_or("", |(_, v)| v)
        .split('&')
        .filter(|v| !v.is_empty())
    {
        let (key, value) = part.split_once('=').ok_or(())?;
        let key = decode(key).ok_or(())?;
        let value = decode(value).ok_or(())?;
        if !seen.insert(key.clone()) {
            return Err(());
        }
        match key.as_str() {
            "limit" => {
                limit = value.parse().map_err(|_| ())?;
                if limit == 0 {
                    return Err(());
                }
            }
            "all_messages" => {
                all = match value.as_str() {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => return Err(()),
                }
            }
            _ => return Err(()),
        }
    }
    Ok(if all { None } else { Some(limit) })
}
fn temporary() -> std::io::Result<File> {
    let path =
        std::env::temp_dir().join(format!(".codetether-export-{}", Uuid::generate()?.simple()));
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path)?;
    // Only the open descriptor survives, including on export failure or abort.
    fs::remove_file(path)?;
    Ok(file)
}
pub fn handle<A: Authenticate + Send + Sync + 'static>(
    runtime: &Arc<Runtime<A>>,
    request: Request,
) -> Outgoing {
    let binding = match scope(runtime, &request) {
        Ok(b) => b,
        Err(r) => return r.into(),
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r.into();
    }
    let limit = match query(&request) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_monitor_export_query").into(),
    };
    let (format, mime, name) = match request.path() {
        "/v1/monitor/export/json" => (Format::Json, "application/json", "a2a-logs.json"),
        "/v1/monitor/export/csv" => (Format::Csv, "text/csv; charset=utf-8", "a2a-logs.csv"),
        _ => return failure(404, "not_found").into(),
    };
    let until = Instant::now() + Duration::from_secs(900);
    let mut file = match temporary() {
        Ok(f) => f,
        Err(_) => return failure(503, "monitor_export_staging_unavailable").into(),
    };
    if let Err(e) = monitor_export::write(
        &runtime.database,
        &binding.0,
        format,
        limit,
        &mut file,
        |_| {
            if Instant::now() >= until {
                return Err(Error::Unavailable);
            }
            if scope(runtime, &request).map_err(|response| {
                if response.status == 503 {
                    Error::Unavailable
                } else {
                    Error::Forbidden
                }
            })? != binding
            {
                return Err(Error::Forbidden);
            }
            Ok(())
        },
    ) {
        return failure(
            if e == Error::Forbidden { 403 } else { 503 },
            "monitor_export_unavailable",
        )
        .into();
    }
    let runtime = Arc::clone(runtime);
    match Download::new(
        file,
        vec![
            ("Content-Type".into(), mime.into()),
            (
                "Content-Disposition".into(),
                format!("attachment; filename=\"{name}\""),
            ),
            ("Cache-Control".into(), "no-store".into()),
        ],
        until.saturating_duration_since(Instant::now()),
        move || scope(&runtime, &request).is_ok_and(|current| current == binding),
    ) {
        Ok(download) => Outgoing::Download(download),
        Err(_) => failure(503, "monitor_export_unavailable").into(),
    }
}
