use codetether_api::{
    conversations::records::{MessageRecord, SessionRecord},
    json::{self, Object, Value},
};
fn obj(v: &Value) -> &Object {
    let Value::Object(o) = v else { panic!() };
    o
}
#[test]
fn records_match_python_database_conversion_and_keep_private_ownership() {
    let fixture = json::parse(include_str!("fixtures/conversation_records.json")).unwrap();
    for kind in ["session", "message"] {
        let Value::Array(cases) = &obj(&fixture)[kind] else {
            panic!()
        };
        for (index, case) in cases.iter().enumerate() {
            let case = obj(case);
            let row = obj(&case["row"]);
            let value = if kind == "session" {
                SessionRecord::from_row(row).map(|v| v.to_value())
            } else {
                MessageRecord::from_row(row).map(|v| v.to_value())
            };
            if case.contains_key("invalid") {
                assert!(value.is_err(), "{kind} {index}");
            } else {
                assert_eq!(value.unwrap(), case["expected"], "{kind} {index}");
            }
        }
    }
    let Value::Array(cases) = &obj(&fixture)["session"] else {
        panic!()
    };
    let row = obj(&obj(&cases[0])["row"]);
    let record = SessionRecord::from_row(row).unwrap();
    let resource = record.resource().unwrap();
    assert_eq!(resource.tenant_id.as_deref(), Some("tenant"));
    assert_eq!(resource.workspace_id, "w");
    assert!(!obj(&record.to_value()).contains_key("tenant_id"));
    let mut row = row.clone();
    row.insert("id".into(), Value::Null);
    assert!(SessionRecord::from_row(&row).is_err());
}
