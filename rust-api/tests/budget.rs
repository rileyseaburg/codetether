use codetether_api::{
    billing::budget::{self, Database, Decision, Error, SQL},
    json::{self, Object, Value},
};
struct Store {
    calls: usize,
    row: Result<Option<Object>, Error>,
}
impl Database for Store {
    fn budget(&mut self, sql: &str, parameters: &[Value]) -> Result<Option<Object>, Error> {
        self.calls += 1;
        assert_eq!(sql, SQL);
        assert_eq!(
            parameters,
            &[Value::String("tenant".into()), Value::from(10000_u64)]
        );
        self.row.clone()
    }
}
fn row() -> Object {
    let Value::Object(row) = json::parse(r#"{"allowed":false,"reason":"Prepaid balance exhausted. Add credits to continue.","balance_micro_cents":-1,"monthly_spend_micro_cents":9007199254740993,"monthly_limit_cents":null,"billing_model":"prepaid"}"#).unwrap() else { panic!() };
    row
}
#[test]
fn budget_preserves_integer_precision_and_database_decision() {
    let source = row();
    let mut store = Store {
        calls: 0,
        row: Ok(Some(source.clone())),
    };
    assert_eq!(
        budget::check(&mut store, "tenant", 10000)
            .unwrap()
            .to_value(),
        Value::Object(source)
    );
    assert_eq!(store.calls, 1);
}
#[test]
fn missing_or_failed_lookup_never_grants_access() {
    let mut store = Store {
        calls: 0,
        row: Ok(None),
    };
    assert!(!budget::check(&mut store, "tenant", 10000).unwrap().allowed);
    store.row = Err(Error::Unavailable);
    assert_eq!(
        budget::check(&mut store, "tenant", 10000),
        Err(Error::Unavailable)
    );
    assert_eq!(store.calls, 2);
    assert_eq!(
        budget::check(&mut store, "", 10000),
        Err(Error::InvalidRequest)
    );
    assert_eq!(
        budget::check(&mut store, "tenant", u32::MAX),
        Err(Error::InvalidRequest)
    );
    assert_eq!(store.calls, 2);
}
#[test]
fn malformed_budget_rows_do_not_default_to_allow() {
    for key in [
        "allowed",
        "reason",
        "balance_micro_cents",
        "monthly_spend_micro_cents",
        "monthly_limit_cents",
        "billing_model",
    ] {
        let mut bad = row();
        bad.remove(key);
        assert_eq!(Decision::from_row(&bad), Err(Error::InvalidResponse));
        bad.insert(key.into(), Value::Array(vec![]));
        assert_eq!(Decision::from_row(&bad), Err(Error::InvalidResponse));
    }
}
