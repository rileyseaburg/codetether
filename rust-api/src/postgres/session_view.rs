//! Expiring task-scoped transcript links, compatible with the legacy HMAC format.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::failure,
    usage,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub fn route(path: &str) -> Option<String> {
    let raw = path.strip_prefix("/sessions/tasks/")?;
    if raw.is_empty() || raw.contains('/') {
        return None;
    }
    crate::conversations::worker_sync_http::segment(raw)
}
pub fn signature(task: &str, expires: i64, secret: &str) -> String {
    crate::hash::hmac(secret.as_bytes(), format!("{task}:{expires}").as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn verify(
    request: &Request,
    task: &str,
    now: &Timestamp,
    secret: Option<&str>,
) -> Result<usize, u16> {
    if !request.body.is_empty() {
        return Err(422);
    }
    let mut expires = None;
    let mut signed = None;
    let mut limit = None;
    for pair in request
        .target
        .split_once('?')
        .map_or("", |(_, s)| s)
        .split('&')
        .filter(|s| !s.is_empty())
    {
        let (k, v) = pair.split_once('=').ok_or(422_u16)?;
        let decode = crate::conversations::session_listing_http::decode;
        let v = decode(v).ok_or(422_u16)?;
        match decode(k).as_deref() {
            Some("expires") if expires.is_none() => {
                expires = Some(v.parse::<i64>().map_err(|_| 422_u16)?)
            }
            Some("signature") if signed.is_none() => signed = Some(v),
            Some("limit") if limit.is_none() => {
                limit = Some(v.parse::<usize>().map_err(|_| 422_u16)?)
            }
            _ => return Err(422),
        }
    }
    let expires = expires.ok_or(422_u16)?;
    let end = Timestamp::from_epoch_seconds(expires as f64).map_err(|_| 422_u16)?;
    if now.elapsed_utc_micros(&end) >= 1_000_000 {
        return Err(410);
    }
    let secret = secret.filter(|s| !s.is_empty()).ok_or(503_u16)?;
    let expected = signature(task, expires, secret);
    let signed = signed.ok_or(422_u16)?;
    if signed.len() != expected.len()
        || signed
            .bytes()
            .zip(expected.bytes())
            .fold(0_u8, |diff, (a, b)| diff | (a ^ b))
            != 0
    {
        return Err(403);
    }
    let limit = limit.unwrap_or(1000);
    if !(1..=5000).contains(&limit) {
        return Err(422);
    }
    Ok(limit)
}
fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
fn redact(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(k, v)| {
                    let sensitive = [
                        "authorization",
                        "cookie",
                        "password",
                        "passwd",
                        "secret",
                        "token",
                        "api_key",
                        "apikey",
                        "private_key",
                        "access_token",
                        "refresh_token",
                    ]
                    .contains(&k.to_ascii_lowercase().as_str());
                    (
                        k.clone(),
                        if sensitive {
                            Value::String("[REDACTED]".into())
                        } else {
                            redact(v)
                        },
                    )
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(redact).collect()),
        _ => value.clone(),
    }
}
fn text(fields: &Object, key: &str) -> String {
    match fields.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => json::encode(v),
    }
}
fn render(task: &Object, session: Option<&str>, messages: &[Value]) -> Result<String, Error> {
    let mut html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>CodeTether Agent session</title><style>body{{font:16px system-ui;background:#0d1117;color:#e6edf3;margin:2rem auto;max-width:1000px;padding:1rem}}article{{background:#161b22;border:1px solid #30363d;padding:1rem;margin:1rem 0}}pre,.content{{white-space:pre-wrap;overflow-wrap:anywhere}}footer,small{{color:#8b949e}}</style></head><body><main><h1>CodeTether Agent · View session</h1><p>Task {} · Status {} · Session {} · Read-only transcript</p>",
        escape(&text(task, "id")),
        escape(&text(task, "status")),
        escape(session.unwrap_or("pending"))
    );
    if let Some(Value::Object(metadata)) = task.get("metadata") {
        let repo = metadata
            .get("repo")
            .or_else(|| metadata.get("forgejo_repo"));
        if let Some(Value::String(repo)) = repo {
            html.push_str(&format!("<p>{}</p>", escape(repo)));
        }
        if let Some(number) = metadata
            .get("pr_number")
            .or_else(|| metadata.get("issue_number"))
        {
            html.push_str(&format!("<p>#{}</p>", escape(&json::encode(number))));
        }
    }
    for message in messages {
        let Value::Object(message) = message else {
            return Err(Error::Unavailable);
        };
        html.push_str(&format!("<article><header><strong>{}</strong> <small>{}</small></header><div class=\"content\">{}</div><footer>Model: {}</footer>",escape(&text(message,"role")),escape(&text(message,"created_at")),escape(&text(message,"content")),escape(&text(message,"model"))));
        if let Some(Value::Array(tools)) = message.get("tool_calls") {
            for tool in tools {
                html.push_str(&format!(
                    "<details><summary>Tool call</summary><pre>{}</pre></details>",
                    escape(&json::encode(&redact(tool)))
                ));
            }
        }
        html.push_str("</article>");
        if html.len() > 4 * 1024 * 1024 {
            return Err(Error::Unavailable);
        }
    }
    if messages.is_empty() {
        html.push_str(
            "<p>No persisted messages are available yet. Refresh while the agent is running.</p>",
        );
    }
    html.push_str("</main></body></html>");
    Ok(html)
}
pub fn handle(
    request: &Request,
    database: &usage::Config,
    now: &Timestamp,
    secret: Option<&str>,
) -> Response {
    let Some(task_id) = route(request.path()) else {
        return failure(404, "not_found");
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    let limit = match verify(request, &task_id, now, secret) {
        Ok(v) => v,
        Err(status) => return failure(status, "invalid_session_link"),
    };
    let result = (|| {
        let mut conn = database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        for sql in [
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY",
            "SET LOCAL statement_timeout='15s'",
        ] {
            let r = conn.query(sql, &[]).map_err(|_| Error::Unavailable)?;
            if r.command != "SET" || r.transaction != Transaction::InTransaction {
                return Err(Error::Unavailable);
            }
        }
        let Some(task) = one(
            &mut conn,
            "SELECT jsonb_build_object('id',id,'status',status,'metadata',metadata,'tenant_id',tenant_id,'workspace_id',workspace_id,'session_id',COALESCE(NULLIF(to_jsonb(t)->>'session_id',''),NULLIF(metadata->>'session_id',''),NULLIF(metadata->>'resume_session_id',''))) FROM tasks t WHERE id=$1",
            &[Some(&task_id)],
        )?
        else {
            return Ok((404, None));
        };
        let tenant = text(&task, "tenant_id");
        let workspace = text(&task, "workspace_id");
        let session = text(&task, "session_id");
        if tenant.is_empty() {
            return Ok((403, None));
        }
        let mut messages = vec![];
        if !session.is_empty() {
            if one(&mut conn,"SELECT jsonb_build_object('id',s.id) FROM sessions s JOIN workspaces w ON w.id=s.workspace_id WHERE s.id=$1 AND s.workspace_id=$2 AND s.tenant_id=$3 AND w.tenant_id=$3",&[Some(&session),Some(&workspace),Some(&tenant)])?.is_none(){return Ok((403,None));}
            let mut row=one(&mut conn,"SELECT jsonb_build_object('messages',COALESCE(jsonb_agg(to_jsonb(m) ORDER BY created_at,id),'[]'::jsonb)) FROM (SELECT id,role,content,model,created_at,tool_calls FROM session_messages WHERE session_id=$1 ORDER BY created_at,id LIMIT $2::integer) m",&[Some(&session),Some(&limit.to_string())])?.ok_or(Error::Unavailable)?;
            let Some(Value::Array(rows)) = row.remove("messages") else {
                return Err(Error::Unavailable);
            };
            messages = rows;
        }
        let html = render(
            &task,
            (!session.is_empty()).then_some(session.as_str()),
            &messages,
        )?;
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>((200, Some(html)))
    })();
    let (status, html) = match result {
        Ok(v) => v,
        Err(_) => return failure(503, "session_view_unavailable"),
    };
    let Some(html) = html else {
        return failure(status, "session_view_unavailable");
    };
    Response{status,body:html.into_bytes(),headers:vec![("Content-Type".into(),"text/html; charset=utf-8".into()),("Cache-Control".into(),"private, no-store".into()),("Content-Security-Policy".into(),"default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'".into()),("Referrer-Policy".into(),"no-referrer".into()),("X-Content-Type-Options".into(),"nosniff".into())]}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signature_matches_python_hmac_and_redaction_is_recursive() {
        assert_eq!(
            signature("task-1", 2000000000, "test-secret"),
            "e7d7a9b30b9893e41c2bc8b525038dee34a2df57bd50a171a52236bcec5fd2b8"
        );
        let value =
            json::parse(r#"{"nested":[{"Authorization":"secret-value","name":"bash"}]}"#).unwrap();
        let cleaned = json::encode(&redact(&value));
        assert!(!cleaned.contains("secret-value"));
        assert!(cleaned.contains("[REDACTED]"));
        assert_eq!(escape("<script>&\"'"), "&lt;script&gt;&amp;&quot;&#39;");
    }
}
