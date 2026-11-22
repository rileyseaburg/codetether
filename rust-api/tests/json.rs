use codetether_api::json::{Value, encode, parse};

#[test]
fn objects_preserve_insertion_order_but_compare_by_fields() {
    let value = parse(r#"{"z":1,"a":2}"#).unwrap();
    assert_eq!(encode(&value), r#"{"z":1,"a":2}"#);
    assert_eq!(value, parse(r#"{"a":2,"z":1}"#).unwrap());
    let Value::Object(mut object) = value else {
        unreachable!()
    };
    object.insert("z".into(), 3_i64.into());
    assert_eq!(encode(&Value::Object(object.clone())), r#"{"z":3,"a":2}"#);
    object.remove("z");
    object.insert("z".into(), 4_i64.into());
    assert_eq!(encode(&Value::Object(object)), r#"{"a":2,"z":4}"#);
}

#[test]
fn preserves_api_values_and_exact_numbers() {
    let input = r#"{"task_id":"abc","progress":0.25,"count":9007199254740993,"huge":1e400,"output":[null,true,false,"hello"]}"#;
    let value = parse(input).unwrap();
    let encoded = encode(&value);
    assert!(encoded.contains("9007199254740993"));
    assert!(encoded.contains("1e400"));
    assert_eq!(parse(&encoded).unwrap(), value);
}

#[test]
fn decodes_unicode_and_all_json_escapes() {
    assert_eq!(
        parse(r#""é\uD83D\uDE80\u0000\"\\\/\b\f\n\r\t""#).unwrap(),
        Value::String("é🚀\0\"\\/\u{8}\u{c}\n\r\t".into())
    );
    for scalar in 0..=0x10ffff {
        if let Some(ch) = char::from_u32(scalar) {
            let value = Value::String(ch.to_string());
            assert_eq!(parse(&encode(&value)).unwrap(), value);
        }
    }
}

#[test]
fn rejects_ambiguous_or_malformed_input() {
    for input in [
        "",
        " ",
        "null null",
        "[1,]",
        "{\"a\":1,}",
        "{a:1}",
        r#"{"role":"viewer","role":"admin"}"#,
        r#"{"a":1,"\u0061":2}"#,
        "01",
        "-01",
        "-",
        "+1",
        "1.",
        ".5",
        "1e",
        "1e+",
        "NaN",
        "Infinity",
        "TRUE",
        "\u{a0}null",
        "\u{feff}null",
        "\"\n\"",
        r#""\x00""#,
        r#""\uD800""#,
        r#""\uDC00""#,
        r#""\uD800\u0041""#,
        r#""\ué000""#,
        r#""\é""#,
        "\"unterminated",
        "[",
        "{",
        "truex",
    ] {
        assert!(parse(input).is_err(), "accepted {input:?}");
    }
}

#[test]
fn accepts_number_grammar_and_whitespace() {
    for number in [
        "0", "-0", "1", "-12", "0.5", "-0.125", "1e0", "1E+2", "1e-9",
    ] {
        assert_eq!(
            encode(&parse(&format!(" \r\n\t{number} \n")).unwrap()),
            number
        );
    }
}

#[test]
fn enforces_resource_limits_and_redacts_errors() {
    let nested = format!("{}0{}", "[".repeat(64), "]".repeat(64));
    assert!(parse(&nested).is_ok());
    assert!(parse(&format!("[{nested}]")).is_err());
    assert!(parse(&" ".repeat(1024 * 1024 + 1)).is_err());
    let error = parse(r#"{"secret":"do-not-log-this",}"#).unwrap_err();
    assert!(!format!("{error:?} {error}").contains("do-not-log-this"));
}
