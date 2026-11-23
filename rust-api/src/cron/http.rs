//! Stateless cron preview; accepts the editor's JSON and legacy query parameters.
use super::{schedule::Schedule, timezone::Zone};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/cronjobs/validate-cron";

pub fn handle(request: &Request, now: &Timestamp) -> Response {
    if request.method != "POST" {
        let mut response = result(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return response;
    }
    let fields = match fields(request) {
        Some(fields) => fields,
        None => {
            return result(
                422,
                "expected expression and optional timezone in JSON or query parameters",
            );
        }
    };
    let Some(Value::String(expression)) = fields.get("expression") else {
        return result(422, "expression is required");
    };
    if expression.is_empty() || expression.len() > 100 {
        return result(422, "expression must contain 1 to 100 bytes");
    }
    let timezone = match fields.get("timezone") {
        None => "UTC",
        Some(Value::String(zone)) if !zone.is_empty() && zone.len() <= 50 => zone,
        _ => return result(422, "invalid timezone"),
    };
    let schedule = match Schedule::parse(expression) {
        Ok(schedule) => schedule,
        Err(_) => return result(200, "invalid five-field cron expression"),
    };
    let zone = if timezone == "UTC" {
        None
    } else {
        match Zone::system(timezone) {
            Ok(zone) => Some(zone),
            Err(_) => return result(200, "unknown or unavailable timezone"),
        }
    };
    let mut after = now.clone();
    let mut runs = Vec::with_capacity(5);
    for _ in 0..5 {
        after = match zone.as_ref().map_or_else(
            || schedule.next_utc(&after),
            |zone| schedule.next_in_zone(&after, zone),
        ) {
            Ok(next) => next,
            Err(_) => return result(200, "no next occurrence in the supported calendar"),
        };
        runs.push(Value::String(after.isoformat()));
    }
    no_store(Response::json(
        200,
        &Value::Object(Object::from([
            ("valid".into(), Value::Bool(true)),
            ("next_runs".into(), Value::Array(runs)),
        ])),
    ))
}
fn fields(request: &Request) -> Option<Object> {
    let fields = if request.body.is_empty() {
        let (_, query) = request.target.split_once('?')?;
        if query.len() > 4096 {
            return None;
        }
        let mut fields = Object::new();
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=')?;
            let decode = crate::conversations::session_listing_http::decode;
            let key = decode(key)?;
            if fields.contains_key(&key) {
                return None;
            }
            fields.insert(key, Value::String(decode(value)?));
        }
        fields
    } else {
        if request.target.contains('?') || request.body.len() > 4096 {
            return None;
        }
        let Value::Object(fields) = json::parse(std::str::from_utf8(&request.body).ok()?).ok()?
        else {
            return None;
        };
        fields
    };
    if fields
        .keys()
        .any(|key| !matches!(key.as_str(), "expression" | "timezone"))
    {
        return None;
    }
    Some(fields)
}
fn result(status: u16, error: &str) -> Response {
    no_store(Response::json(
        status,
        &Value::Object(Object::from([
            ("valid".into(), Value::Bool(false)),
            ("error".into(), Value::String(error.into())),
        ])),
    ))
}
fn no_store(mut response: Response) -> Response {
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}
#[cfg(test)]
mod tests {
    use super::*;
    fn request(body: &str) -> Request {
        Request {
            method: "POST".into(),
            target: PATH.into(),
            body: body.as_bytes().to_vec(),
            headers: vec![],
            trailers: vec![],
        }
    }
    #[test]
    fn editor_json_and_legacy_query_return_same_five_occurrences() {
        let now = Timestamp::from_value(&Value::String("2026-01-03T00:00:00Z".into())).unwrap();
        let json = handle(
            &request(r#"{"expression":"0 0 * * *","timezone":"Asia/Kathmandu"}"#),
            &now,
        );
        assert_eq!(json.status, 200);
        let mut query = request("");
        query
            .target
            .push_str("?expression=0+0+*+*+*&timezone=Asia%2FKathmandu");
        assert_eq!(handle(&query, &now).body, json.body);
        let Value::Object(result) = json::parse(std::str::from_utf8(&json.body).unwrap()).unwrap()
        else {
            panic!()
        };
        let Value::Array(runs) = &result["next_runs"] else {
            panic!()
        };
        assert_eq!(runs.len(), 5);
        assert_eq!(runs[0], Value::String("2026-01-03T18:15:00+00:00".into()));
        assert_eq!(runs[4], Value::String("2026-01-07T18:15:00+00:00".into()));
    }
    #[test]
    fn rejects_ambiguous_requests_and_invalid_schedules() {
        let now = Timestamp::from_epoch_seconds(0.0).unwrap();
        for body in [
            "{}",
            "[]",
            r#"{"expression":3}"#,
            r#"{"expression":"* * * * *","tenant_id":"other"}"#,
        ] {
            assert_eq!(handle(&request(body), &now).status, 422);
        }
        for body in [
            r#"{"expression":"invalid"}"#,
            r#"{"expression":"* * * * *","timezone":"../UTC"}"#,
            r#"{"expression":"0 0 30 2 *"}"#,
        ] {
            let response = handle(&request(body), &now);
            assert_eq!(response.status, 200);
            assert!(
                std::str::from_utf8(&response.body)
                    .unwrap()
                    .contains("\"valid\":false")
            );
        }
        let mut mixed = request(r#"{"expression":"* * * * *"}"#);
        mixed.target.push_str("?expression=0+0+*+*+*");
        assert_eq!(handle(&mixed, &now).status, 422);
        mixed.body.clear();
        mixed.target.push_str("&expression=0+0+*+*+*");
        assert_eq!(handle(&mixed, &now).status, 422);
    }
}
