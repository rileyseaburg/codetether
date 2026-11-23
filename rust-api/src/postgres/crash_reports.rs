//! Best-effort public crash telemetry; reports never establish caller identity.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    usage,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/crash-reports";
fn body(request: &Request) -> Result<String, ()> {
    if request.body.len() > 128 * 1024 {
        return Err(());
    }
    let Value::Object(mut fields) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?
    else {
        return Err(());
    };
    for (key, value) in fields.iter() {
        match key.as_str() {
            "report_id" | "version" | "os" | "arch" | "timestamp" | "error" | "backtrace" => {
                match value {
                    Value::Null => {}
                    Value::String(s)
                        if !s.contains('\0')
                            && s.len()
                                <= if key == "backtrace" {
                                    96 * 1024
                                } else if key == "error" {
                                    16 * 1024
                                } else {
                                    1024
                                } => {}
                    _ => return Err(()),
                }
            }
            "context" if matches!(value, Value::Null | Value::Object(_)) => {}
            _ => return Err(()),
        }
    }
    let timestamp = fields
        .remove("timestamp")
        .and_then(|v| Timestamp::from_value(&v).ok())
        .map(|t| Value::String(t.isoformat()))
        .unwrap_or(Value::Null);
    fields.insert("client_ts".into(), timestamp);
    if matches!(fields.get("context"),Some(Value::Object(o)) if o.is_empty()) {
        fields.insert("context".into(), Value::Null);
    }
    Ok(json::encode(&Value::Object(fields)))
}
pub fn handle(request: &Request, database: &usage::Config) -> Response {
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let payload = match body(request) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_crash_report"),
    };
    let result = (|| {
        let mut conn = database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let result = conn
            .query("SET LOCAL statement_timeout='5s'", &[])
            .map_err(|_| Error::Unavailable)?;
        if result.command != "SET" || result.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        let row = one(
            &mut conn,
            "WITH input AS (SELECT $1::jsonb v), inserted AS (INSERT INTO crash_reports(report_id,version,os,arch,error,backtrace,context,client_ts) SELECT v->>'report_id',v->>'version',v->>'os',v->>'arch',v->>'error',v->>'backtrace',NULLIF(v->'context','null'::jsonb),(v->>'client_ts')::timestamptz FROM input RETURNING id) SELECT jsonb_build_object('persisted',true) FROM inserted",
            &[Some(&payload)],
        )?;
        if row.is_none() {
            return Err(Error::Unavailable);
        }
        command(&mut conn, "COMMIT", Transaction::Idle)
    })();
    no_store(Response::json(
        202,
        &Value::Object(Object::from([
            ("status".into(), Value::String("accepted".into())),
            ("persisted".into(), Value::Bool(result.is_ok())),
        ])),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_crash_payload_and_ignores_invalid_client_time() {
        let req = |s: &str| Request {
            method: "POST".into(),
            target: PATH.into(),
            body: s.as_bytes().to_vec(),
            headers: vec![],
            trailers: vec![],
        };
        let parsed = body(&req(
            r#"{"report_id":"r","timestamp":"invalid","context":{},"backtrace":"line1\nline2"}"#,
        ))
        .unwrap();
        assert!(parsed.contains("\"client_ts\":null"));
        assert!(parsed.contains("\"context\":null"));
        for s in [
            "[]",
            r#"{"error":false}"#,
            r#"{"context":[]}"#,
            r#"{"timestamp":1}"#,
            r#"{"error":"\u0000"}"#,
        ] {
            assert!(body(&req(s)).is_err());
        }
        assert!(
            body(&req(&format!(
                "{{\"backtrace\":\"{}\"}}",
                "x".repeat(100 * 1024)
            )))
            .is_err()
        );
    }
}
