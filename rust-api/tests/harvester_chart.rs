//! Run explicitly with --ignored; requires Helm but no cluster.
use codetether_api::json::{self, Value};
use std::process::Command;
fn render(extra: &[&str]) -> std::process::Output {
    let chart = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../chart/a2a-server");
    let mut c = Command::new("helm");
    c.args(["template", "review"]).arg(chart).args([
        "--set", "harvester.enabled=true", "--set", "taskJobs.enabled=true",
        "--set", "harvester.vault.enabled=true", "--set", "harvester.reviewAccess.enabled=true",
        "--set", "harvester.reviewAccess.vaultOrigin=https://vault.example",
        "--set", "harvester.reviewAccess.apiBase=https://forge.example/api/v1",
        "--set", "harvester.reviewAccess.image=nginx@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ]).args(extra).output().unwrap()
}
fn get<'a>(v: &'a Value, key: &str) -> &'a Value {
    let Value::Object(o) = v else {
        panic!("object")
    };
    &o[key]
}
fn array(v: &Value) -> &Vec<Value> {
    let Value::Array(a) = v else { panic!("array") };
    a
}
#[test]
#[ignore = "requires Helm"]
fn native_review_gateway_renders_for_both_pod_types_and_spire_modes() {
    for spire in [false, true] {
        let output = render(&[
            "--set",
            &format!("spiffe.enabled={spire}"),
            "--set",
            &format!("spiffe.workloadApi.enabled={spire}"),
        ]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("proxy_ssl_verify on;"));
        assert!(text.contains("proxy_ssl_server_name on;"));
        assert!(text.contains("proxy_pass https://forge.example/api/v1/;"));
        assert!(text.contains("listen 127.0.0.1:8201;"));
        assert!(text.contains("listen 127.0.0.1:8202;"));
        let stateful = text
            .split("kind: StatefulSet")
            .nth(1)
            .unwrap()
            .split("\n---")
            .next()
            .unwrap();
        assert!(stateful.contains("name: review-gateway"));
        assert!(stateful.contains("restartPolicy: Always"));
        assert!(stateful.contains("CODETETHER_REVIEW_VAULT_GATEWAY"));
        let raw = text
            .split("job.json: |\n")
            .nth(1)
            .unwrap()
            .split("\n---")
            .next()
            .unwrap();
        let job = json::parse(raw.trim()).unwrap();
        let pod = get(get(get(&job, "spec"), "template"), "spec");
        let init = array(get(pod, "initContainers"));
        assert_eq!(init.len(), if spire { 2 } else { 1 });
        assert_eq!(
            get(&init[0], "name"),
            &Value::String("review-gateway".into())
        );
        assert_eq!(
            get(&init[0], "restartPolicy"),
            &Value::String("Always".into())
        );
        let worker = &array(get(pod, "containers"))[0];
        let env = array(get(worker, "env"));
        assert!(env.iter().any(|v| get(v, "name")
            == &Value::String("FORGEJO_REVIEW_API_BASE".into())
            && get(v, "value") == &Value::String("https://forge.example/api/v1".into())));
        assert!(
            array(get(pod, "volumes"))
                .iter()
                .any(|v| get(v, "name") == &Value::String("review-gateway-config".into()))
        );
    }
}
#[test]
#[ignore = "requires Helm"]
fn native_review_rejects_unsafe_configuration_and_can_be_disabled() {
    for setting in [
        "harvester.reviewAccess.vaultOrigin=http://vault.example",
        "harvester.reviewAccess.apiBase=https://forge.example/api/v1;bad",
        "harvester.reviewAccess.image=nginx:latest",
        "harvester.vault.tokenSecret.name=shared",
        "harvester.vault.enabled=false",
    ] {
        assert!(!render(&["--set", setting]).status.success(), "{setting}");
    }
    assert!(!render(&["--kube-version", "1.28.0"]).status.success());
    let output = render(&["--set", "harvester.reviewAccess.enabled=false"]);
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("name: review-gateway"));
}
