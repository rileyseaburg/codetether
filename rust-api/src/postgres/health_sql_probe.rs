//! Explicit tenant/query grants using independent PostgreSQL reader credentials.
use super::{
    Transaction,
    execution_claim::{command, one},
    usage::Config,
};
use crate::json::{self, Object, Value};
use std::{io::Read, time::Duration};

pub struct Targets {
    entries: Vec<Target>,
}
struct Target {
    tenant: String,
    query: String,
    database: Config,
}
#[derive(Debug)]
pub enum Error {
    Invalid,
    Unavailable,
}
impl Targets {
    pub fn from_env() -> Result<Option<Self>, Error> {
        let Some(path) = std::env::var_os("CODETETHER_HEALTH_SQL_TARGETS_FILE") else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .map_err(|_| Error::Unavailable)?
            .take(65537)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Unavailable)?;
        Self::parse(std::str::from_utf8(&bytes).map_err(|_| Error::Invalid)?).map(Some)
    }
    pub fn parse(source: &str) -> Result<Self, Error> {
        if source.len() > 65536 {
            return Err(Error::Invalid);
        }
        let Value::Array(values) = json::parse(source).map_err(|_| Error::Invalid)? else {
            return Err(Error::Invalid);
        };
        if values.is_empty() || values.len() > 64 {
            return Err(Error::Invalid);
        }
        let mut entries: Vec<Target> = Vec::new();
        for value in values {
            let Value::Object(row) = value else {
                return Err(Error::Invalid);
            };
            if row
                .keys()
                .any(|k| !matches!(k.as_str(), "tenant_id" | "query" | "database_url"))
            {
                return Err(Error::Invalid);
            }
            let field = |key| match row.get(key) {
                Some(Value::String(s)) if !s.is_empty() && !s.contains('\0') => Ok(s.clone()),
                _ => Err(Error::Invalid),
            };
            let tenant = field("tenant_id")?;
            let query = field("query")?;
            // A single SELECT expression is embedded as a materialized read-only source.
            if tenant.len() > 1024
                || query.len() > 16384
                || query.contains(';')
                || !query
                    .trim_start()
                    .get(..6)
                    .is_some_and(|s| s.eq_ignore_ascii_case("SELECT"))
            {
                return Err(Error::Invalid);
            }
            let database = Config::from_url(&field("database_url")?, Duration::from_secs(6))
                .map_err(|_| Error::Invalid)?;
            if entries
                .iter()
                .any(|t| t.tenant == tenant && t.query == query)
            {
                return Err(Error::Invalid);
            }
            entries.push(Target {
                tenant,
                query,
                database,
            });
        }
        Ok(Self { entries })
    }
    pub fn evaluate(&self, tenant: &str, config: Option<&Value>) -> (&'static str, Value) {
        let failure = |message: &str| {
            (
                "failed",
                Value::Object(Object::from([(
                    "error".into(),
                    Value::String(message.into()),
                )])),
            )
        };
        let Some(Value::Object(config)) = config else {
            return failure("Invalid SQL health configuration");
        };
        let Some(Value::String(query)) = config.get("query") else {
            return failure("No query specified");
        };
        let Some(target) = self
            .entries
            .iter()
            .find(|t| t.tenant == tenant && t.query == *query)
        else {
            return failure("SQL health query is not configured for this tenant");
        };
        let bound = |key| match config.get(key) {
            None | Some(Value::Null) => Some("NULL".to_owned()),
            Some(Value::Number(n)) => Some(n.as_str().to_owned()),
            _ => None,
        };
        let (Some(min), Some(max)) = (bound("threshold_min"), bound("threshold_max")) else {
            return failure("Invalid SQL health threshold");
        };
        match run(target, &min, &max) {
            Ok((value, degraded)) => (
                if degraded { "degraded" } else { "healthy" },
                Value::Object(Object::from([("query_result".into(), value)])),
            ),
            Err(()) => failure("SQL health query failed"),
        }
    }
}
fn run(target: &Target, min: &str, max: &str) -> Result<(Value, bool), ()> {
    let mut connection = target.database.connect().map_err(|_| ())?;
    statement(&mut connection, "BEGIN READ ONLY", "BEGIN")?;
    statement(&mut connection, "SET LOCAL statement_timeout = '5s'", "SET")?;
    statement(&mut connection, "SET LOCAL lock_timeout = '1s'", "SET")?;
    let role=one(&mut connection,"SELECT jsonb_build_object('allowed',NOT (rolsuper OR rolbypassrls OR rolcreaterole OR rolcreatedb OR rolreplication)) FROM pg_roles WHERE rolname=current_user",&[]).map_err(|_|())?.ok_or(())?;
    if role.get("allowed") != Some(&Value::Bool(true)) {
        return Err(());
    }
    one(&mut connection,"SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true),'legacy_tenant',set_config('app.current_tenant',$1,true))",&[Some(&target.tenant)]).map_err(|_|())?;
    let sql = format!(
        "WITH probe AS MATERIALIZED ({}) SELECT jsonb_build_object('value',to_jsonb(value),'comparable',to_jsonb(value) IS NULL OR jsonb_typeof(to_jsonb(value))='null' OR jsonb_typeof(to_jsonb(value))='number' OR ({min}::numeric IS NULL AND {max}::numeric IS NULL),'degraded',CASE WHEN jsonb_typeof(to_jsonb(value))='number' THEN COALESCE((to_jsonb(value)::text)::numeric < {min}::numeric,false) OR COALESCE((to_jsonb(value)::text)::numeric > {max}::numeric,false) ELSE false END) FROM probe AS result(value) LIMIT 1",
        target.query
    );
    let result = one(&mut connection, &sql, &[]).map_err(|_| ())?;
    let measured = match result {
        None => (Value::Null, false),
        Some(row) => {
            if row.get("comparable") != Some(&Value::Bool(true)) {
                return Err(());
            }
            let Some(Value::Bool(degraded)) = row.get("degraded") else {
                return Err(());
            };
            (row.get("value").ok_or(())?.clone(), *degraded)
        }
    };
    if json::encode(&measured.0).len() > 65536 {
        return Err(());
    }
    command(&mut connection, "ROLLBACK", Transaction::Idle).map_err(|_| ())?;
    Ok(measured)
}

fn statement(connection: &mut super::Session, sql: &str, tag: &str) -> Result<(), ()> {
    let result = connection.query(sql, &[]).map_err(|_| ())?;
    if result.command != tag || result.transaction != Transaction::InTransaction {
        return Err(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configuration_requires_bounded_unique_local_query_grants() {
        for source in [
            "[]",
            r#"[{"tenant_id":"a","query":"DELETE FROM tasks","database_url":"postgresql://reader@127.0.0.1/db"}]"#,
            r#"[{"tenant_id":"a","query":"SELECT 1; DELETE FROM tasks","database_url":"postgresql://reader@127.0.0.1/db"}]"#,
            r#"[{"tenant_id":"a","query":"SELECT 1","database_url":"postgresql://reader@192.0.2.1/db"}]"#,
            r#"[{"tenant_id":"a","query":"SELECT 1","database_url":"postgresql://reader@127.0.0.1/db","extra":true}]"#,
        ] {
            assert!(Targets::parse(source).is_err(), "{source}");
        }
        let entry = r#"{"tenant_id":"a","query":"SELECT 1","database_url":"postgresql://reader@127.0.0.1/db"}"#;
        assert!(Targets::parse(&format!("[{entry},{entry}]")).is_err());
        let target = Targets::parse(&format!("[{entry}]")).unwrap();
        let config = json::parse(r#"{"query":"SELECT 2"}"#).unwrap();
        assert_eq!(target.evaluate("a", Some(&config)).0, "failed");
    }
}
