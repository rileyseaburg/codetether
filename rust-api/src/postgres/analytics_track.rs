//! Atomic analytics event, attribution, and conversion ingestion.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn matches(path: &str) -> bool {
    matches!(path, "/v1/analytics/track" | "/v1/analytics/page")
}
fn body(request: &Request, now: &Timestamp) -> Result<String, ()> {
    if request.body.len() > 65536 || request.target.contains('?') {
        return Err(());
    }
    let Value::Object(mut fields) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?
    else {
        return Err(());
    };
    let page = request.path() == "/v1/analytics/page";
    for (key, value) in fields.iter() {
        match key.as_str() {
            "properties" if !page => {
                let Value::Object(p) = value else {
                    return Err(());
                };
                for key in ["email", "phone"] {
                    if let Some(v) = p.get(key)
                        && !matches!(v, Value::Null | Value::String(_))
                    {
                        return Err(());
                    }
                }
            }
            "conversion_value" if !page => match value {
                Value::Null => {}
                Value::Number(n) => {
                    let n = n.as_str().parse::<f64>().map_err(|_| ())?;
                    if !n.is_finite() || n.abs() > 99999999.99 {
                        return Err(());
                    }
                }
                _ => return Err(()),
            },
            "timestamp" if !page => {
                if value != &Value::Null {
                    Timestamp::from_value(value).map_err(|_| ())?;
                }
            }
            "anonymous_id" | "user_id" | "workspace_id" | "session_id" | "event_type"
            | "referrer" | "utm_source" | "utm_medium" | "utm_campaign" | "utm_term"
            | "utm_content" | "landing_page" | "page_url" | "page_title" | "x_click_id"
            | "fb_click_id" | "google_click_id" | "currency" => {
                if page
                    && matches!(
                        key.as_str(),
                        "workspace_id" | "event_type" | "landing_page" | "currency"
                    )
                {
                    return Err(());
                }
                match value {
                    Value::Null
                        if !matches!(key.as_str(), "anonymous_id" | "event_type" | "currency") => {}
                    Value::String(s) if s.len() <= 8192 && !s.chars().any(char::is_control) => {}
                    _ => return Err(()),
                }
            }
            _ => return Err(()),
        }
    }
    for key in if page {
        vec!["anonymous_id", "page_url"]
    } else {
        vec!["anonymous_id", "event_type"]
    } {
        if !matches!(fields.get(key),Some(Value::String(s)) if !s.is_empty()) {
            return Err(());
        }
    }
    if page {
        fields.insert("event_type".into(), Value::String("page_view".into()));
        fields.insert("landing_page".into(), fields["page_url"].clone());
    }
    let Value::String(event) = &fields["event_type"] else {
        return Err(());
    };
    let category = match event.as_str() {
        "signup_completed" | "trial_started" | "first_success" | "paid" | "upgrade" => "conversion",
        "page_view" | "click" | "scroll" | "focus" => "engagement",
        "session_start" | "return_visit" | "feature_used" => "retention",
        _ => "system",
    };
    fields.insert("event_category".into(), Value::String(category.into()));
    if matches!(fields.get("timestamp"), None | Some(Value::Null)) {
        fields.insert("timestamp".into(), Value::String(now.isoformat()));
    }
    let timestamp = Timestamp::from_value(&fields["timestamp"]).map_err(|_| ())?;
    fields.insert("timestamp".into(), Value::String(timestamp.isoformat()));
    if !fields.contains_key("currency") {
        fields.insert("currency".into(), Value::String("USD".into()));
    }
    if !fields.contains_key("properties") {
        fields.insert("properties".into(), Value::Object(Object::new()));
    }
    Ok(json::encode(&Value::Object(fields)))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    let (tenant, _) = match authorize(identity, &services, "analytics:write") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let body = match body(request, now) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_analytics_event"),
    };
    let agent = request
        .header_values("user-agent")
        .next()
        .and_then(|v| std::str::from_utf8(v).ok())
        .filter(|s| s.len() <= 8192 && !s.chars().any(char::is_control));
    let result = (|| {
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let result = conn
            .query("SET LOCAL statement_timeout='15s'", &[])
            .map_err(|_| Error::Unavailable)?;
        if result.command != "SET" || result.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        let value = one(
            &mut conn,
            include_str!("../../sql/analytics_track.sql"),
            &[Some(&tenant), Some(&body), agent],
        )?;
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    match result {
        Ok(Some(v)) => no_store(Response::json(200, &Value::Object(v))),
        Ok(None) => failure(409, "analytics_identity_unavailable"),
        Err(_) => failure(503, "analytics_ingestion_unavailable"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_and_normalizes_events() {
        let now = Timestamp::from_epoch_seconds(1000.0).unwrap();
        let request = |text: &str| Request {
            method: "POST".into(),
            target: "/v1/analytics/track".into(),
            body: text.as_bytes().to_vec(),
            headers: vec![],
            trailers: vec![],
        };
        let normalized = body(
            &request(r#"{"anonymous_id":"visitor","event_type":"paid","timestamp":1000}"#),
            &now,
        )
        .unwrap();
        assert!(normalized.contains("conversion"));
        assert!(normalized.contains("1970-01-01"));
        for text in [
            "{}",
            r#"{"anonymous_id":"a","event_type":"paid","conversion_value":1e100}"#,
            r#"{"anonymous_id":"a","event_type":"paid","tenant_id":"foreign"}"#,
            r#"{"anonymous_id":"a","event_type":"paid","properties":{"email":false}}"#,
        ] {
            assert!(body(&request(text), &now).is_err());
        }
        let mut page = request(r#"{"anonymous_id":"visitor","page_url":"https://example.test"}"#);
        page.target = "/v1/analytics/page".into();
        let normalized = body(&page, &now).unwrap();
        assert!(normalized.contains("page_view"));
        assert!(normalized.contains("landing_page"));
    }
}
