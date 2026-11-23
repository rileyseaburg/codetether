use super::*;
use codetether_api::{
    json::{self, Object, Value},
    postgres::{
        execution_claim::Error,
        health_queue::{self, Probes},
        health_sql_probe::Targets,
        usage,
    },
};
fn targets(db: &Database, query: &str, user: &str) -> Targets {
    Targets::parse(&json::encode(&Value::Array(vec![Value::Object(
        Object::from([
            ("tenant_id".into(), Value::String("sql-a".into())),
            ("query".into(), Value::String(query.into())),
            (
                "database_url".into(),
                Value::String(format!("postgresql://{user}@{}/postgres", db.tcp.unwrap())),
            ),
        ]),
    )])))
    .unwrap()
}
fn input(query: &str, max: Option<Value>) -> Value {
    let mut fields = Object::from([("query".into(), Value::String(query.into()))]);
    if let Some(max) = max {
        fields.insert("threshold_max".into(), max);
    }
    Value::Object(fields)
}
pub fn exercise() {
    let db = Database::start_transport(true);
    let config = usage::Config {
        endpoint: db.endpoint(),
        password: None,
        user: "postgres".into(),
        database: "postgres".into(),
        timeout: Duration::from_secs(5),
    };
    codetether_api::migrations::run(
        codetether_api::postgres::migrations::Database::from_config(&config).unwrap(),
        &codetether_api::migrations::bundled(),
    )
    .unwrap();
    let mut connection = db.connect();
    connection.batch(r#"CREATE ROLE health_reader LOGIN;
        CREATE TABLE health_samples(tenant_id text, value integer);
        INSERT INTO health_samples VALUES ('sql-a',1),('sql-b',2),('sql-b',3);
        ALTER TABLE health_samples ENABLE ROW LEVEL SECURITY;
        ALTER TABLE health_samples FORCE ROW LEVEL SECURITY;
        CREATE POLICY health_tenant ON health_samples USING (tenant_id=current_setting('app.current_tenant_id',true));
        GRANT SELECT,INSERT ON health_samples TO health_reader;
        CREATE FUNCTION health_write() RETURNS integer LANGUAGE plpgsql AS $$BEGIN INSERT INTO health_samples VALUES ('sql-a',4); RETURN 4; END$$;
        INSERT INTO tenants(id,realm_name) VALUES ('sql-a','sql-a'),('sql-b','sql-b');
        INSERT INTO health_checks(id,tenant_id,name,check_type,check_config,interval_seconds) VALUES
          ('sql-check','sql-a','SQL','db_query','{"query":"SELECT count(*) FROM health_samples","threshold_max":0}',30),
          ('sql-foreign','sql-b','SQL','db_query','{"query":"SELECT count(*) FROM health_samples","threshold_max":0}',30);"#).unwrap();
    for (query, max, status, expected) in [
        ("SELECT 42", None, "healthy", Some(Value::from(42_u64))),
        (
            "SELECT 42",
            Some(Value::from(10_u64)),
            "degraded",
            Some(Value::from(42_u64)),
        ),
        (
            "SELECT 9007199254740993::numeric",
            Some(Value::from(9007199254740992_u64)),
            "degraded",
            Some(Value::from(9007199254740993_u64)),
        ),
        (
            "SELECT NULL::integer",
            Some(Value::from(0_u64)),
            "healthy",
            Some(Value::Null),
        ),
        ("SELECT 1 WHERE false", None, "healthy", Some(Value::Null)),
        (
            "SELECT 'ready'::text",
            None,
            "healthy",
            Some(Value::String("ready".into())),
        ),
        (
            "SELECT 'ready'::text",
            Some(Value::from(1_u64)),
            "failed",
            None,
        ),
        (
            "SELECT count(*) FROM health_samples",
            None,
            "healthy",
            Some(Value::from(1_u64)),
        ),
        ("SELECT health_write()", None, "failed", None),
    ] {
        let target = targets(&db, query, "health_reader");
        let value = input(query, max);
        let (actual, result) = target.evaluate("sql-a", Some(&value));
        assert_eq!(actual, status, "{query}: {result:?}");
        if let Some(expected) = expected {
            let Value::Object(result) = result else {
                panic!()
            };
            assert_eq!(result["query_result"], expected);
        }
        assert_eq!(target.evaluate("sql-b", Some(&value)).0, "failed");
    }
    assert_eq!(
        targets(&db, "SELECT 1", "postgres")
            .evaluate("sql-a", Some(&input("SELECT 1", None)))
            .0,
        "failed"
    );
    assert_eq!(
        connection
            .query("SELECT count(*)::text FROM health_samples", &[])
            .unwrap()
            .rows,
        vec![vec![Some("3".into())]]
    );
    let target = targets(&db, "SELECT count(*) FROM health_samples", "health_reader");
    let now = codetether_api::timestamp::Timestamp::now_naive_utc().unwrap();
    let events = std::cell::RefCell::new(Vec::new());
    let attempts = std::cell::Cell::new(0);
    assert_eq!(
        health_queue::sweep_with_probes(
            &config,
            "sql-a",
            &now,
            10,
            Probes {
                http: None,
                sql: Some(&target)
            },
            || {
                attempts.set(attempts.get() + 1);
                if attempts.get() == 3 {
                    Err(Error::Forbidden)
                } else {
                    Ok(())
                }
            },
            |event| {
                events.borrow_mut().push(event.clone());
                Ok::<_, ()>(())
            }
        ),
        Err(Error::Forbidden)
    );
    assert!(events.borrow().is_empty());
    assert_eq!(
        connection
            .query(
                "SELECT count(*)::text FROM health_checks WHERE last_checked_at IS NOT NULL",
                &[]
            )
            .unwrap()
            .rows,
        vec![vec![Some("0".into())]]
    );
    let report = health_queue::sweep_with_probes(
        &config,
        "sql-a",
        &now,
        10,
        Probes {
            http: None,
            sql: Some(&target),
        },
        || Ok(()),
        |event| {
            events.borrow_mut().push(event.clone());
            Ok::<_, ()>(())
        },
    )
    .unwrap();
    assert_eq!((report.degraded, events.borrow().len()), (1, 1));
    assert_eq!(connection.query("SELECT count(*)::text FROM health_checks WHERE tenant_id='sql-b' AND last_checked_at IS NOT NULL",&[]).unwrap().rows,vec![vec![Some("0".into())]]);
}
