use codetether_api::json::{Value, encode, parse};
use codetether_api::protocol::models::{
    Artifact, FileContent, Message, ModelError, Part, TaskStatusInfo, WireModel,
};

fn decode<T: WireModel>(value: &Value) -> Result<Value, ModelError> {
    T::from_value(value).map(|model| model.to_value())
}

#[test]
fn matches_python_wire_model_acceptance_and_output() {
    let Value::Array(cases) = parse(include_str!("fixtures/wire_models.json")).unwrap() else {
        panic!("fixtures")
    };
    assert_eq!(cases.len(), 393);
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else {
            panic!("case")
        };
        let Value::String(model) = &case["model"] else {
            panic!("model")
        };
        let result = match model.as_str() {
            "FileContent" => decode::<FileContent>(&case["input"]),
            "Part" => decode::<Part>(&case["input"]),
            "Message" => decode::<Message>(&case["input"]),
            "Artifact" => decode::<Artifact>(&case["input"]),
            "TaskStatusInfo" => decode::<TaskStatusInfo>(&case["input"]),
            _ => panic!("unknown model"),
        };
        if case["valid"] == Value::Bool(true) {
            let value = result.unwrap_or_else(|error| panic!("case {index} {model}: {error:?}"));
            assert_eq!(value, case["expected"], "case {index} {model}");
            assert_eq!(parse(&encode(&value)).unwrap(), value);
        } else {
            assert!(result.is_err(), "accepted invalid case {index} {model}");
        }
    }
}

#[test]
fn legacy_object_text_retains_input_order_and_escaping() {
    let input =
        parse(r#"{"type":"text","content":{"z":"can't","a":[null,true,"\u200b"]}}"#).unwrap();
    let part = Part::from_value(&input).unwrap();
    assert_eq!(
        part.text.as_deref(),
        Some("{'z': \"can't\", 'a': [None, True, '\\u200b']}")
    );
}

#[test]
fn validation_errors_do_not_echo_message_contents() {
    let input = parse(r#"{"role":"private-sentinel","parts":[]}"#).unwrap();
    let error = Message::from_value(&input).unwrap_err();
    assert_eq!(error.field, "role");
    assert!(!format!("{error:?}").contains("private-sentinel"));
}
