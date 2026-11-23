use codetether_api::json::{self, Value};
use std::{
    fs,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn diagnostic_uses_runtime_verification_and_never_prints_tokens() {
    let Value::Object(fixture) = json::parse(include_str!("fixtures/spiffe-http.json")).unwrap()
    else {
        panic!()
    };
    let Value::Object(tokens) = &fixture["tokens"] else {
        panic!()
    };
    let Value::String(subject) = &fixture["subject"] else {
        panic!()
    };
    let token = |name: &str| {
        let Value::String(value) = &tokens[name] else {
            panic!()
        };
        value.as_str()
    };
    let dir = std::env::temp_dir().join(format!(
        "ct-svid-check-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let bundle = dir.join("bundle.json");
    fs::write(&bundle, json::encode(&fixture["bundle"])).unwrap();
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_codetether-svid-check"));
        cmd.env_clear()
            .env("SVID", token("valid"))
            .env("SPIFFE_BUNDLE_FILE", &bundle)
            .env("SPIFFE_BUNDLE_VALID_UNTIL", "4102444800")
            .env("SPIFFE_TRUST_DOMAIN", "example.org")
            .env("SPIFFE_AUDIENCE", "a2a-server")
            .env("SPIFFE_EXPECTED_ID", subject);
        cmd
    };
    let output = command().output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("validated spiffe_id={subject}\n")
    );
    for (key, value) in [
        ("SVID", token("expired")),
        ("SVID", "not-a-token"),
        ("SPIFFE_TRUST_DOMAIN", "foreign.org"),
        ("SPIFFE_AUDIENCE", "foreign-api"),
        ("SPIFFE_EXPECTED_ID", "spiffe://example.org/other-worker"),
        ("SPIFFE_BUNDLE_VALID_UNTIL", "1"),
        ("SPIFFE_ISSUER", "https://foreign.example"),
    ] {
        let output = command().env(key, value).output().unwrap();
        assert!(!output.status.success(), "accepted invalid {key}");
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains(token("valid")));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(token("expired")));
    }
    fs::write(&bundle, "invalid").unwrap();
    assert!(!command().output().unwrap().status.success());
    fs::remove_file(&bundle).unwrap();
    assert!(!command().output().unwrap().status.success());
}
