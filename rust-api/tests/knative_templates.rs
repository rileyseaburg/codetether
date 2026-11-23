use codetether_api::{
    json::{Object, Value, encode},
    knative_worker::{
        Error, Scope,
        template::{Workspace, render},
    },
};
use std::{path::Path, process::Command};
fn object(value: &Value) -> &Object {
    match value {
        Value::Object(v) => v,
        _ => panic!("expected object"),
    }
}
fn data<'a>(output: &'a str, key: &str) -> &'a str {
    output
        .split_once(&format!("  {key}: |\n"))
        .expect("template key")
        .1
        .lines()
        .next()
        .expect("JSON body")
        .trim()
}
#[test]
#[ignore = "requires Helm; renders local chart only, no cluster access"]
fn helm_json_templates_render_to_owned_native_resources() {
    let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../chart/a2a-server");
    for persistence in [false, true] {
        let output = Command::new("helm")
            .args(["template", "native-check"])
            .arg(&chart)
            .args([
                "--namespace",
                "native-workers",
                "--show-only",
                "templates/knative-worker-template.yaml",
                "--set",
                "knative.enabled=true",
                "--set",
            ])
            .arg(format!(
                "knative.worker.workspacePersistence.enabled={persistence}"
            ))
            .args(["--set", "knative.worker.vault.enabled=true"])
            .output()
            .expect("helm installed");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(!text.contains("service-template.yaml:"));
        assert!(!text.contains("trigger-template.yaml:"));
        let service = data(&text, "service-template.json");
        let trigger = data(&text, "trigger-template.json");
        // Replacement content must not itself undergo subsequent substitution.
        let scope = Scope {
            namespace: "native-workers",
            session: "session-1",
            tenant: "CODEBASE_ID",
            workspace: "workspace-1",
        };
        let workspace = Workspace {
            mount_path: "/workspace",
            base_path: "/workspace/repos",
            pvc_name: if persistence {
                Some("workspace-volume")
            } else {
                None
            },
        };
        let foreign = trigger.replace(
            "\"kind\":\"Service\"",
            "\"kind\":\"Service\",\"namespace\":\"elsewhere\"",
        );
        assert!(matches!(
            render(service, &foreign, &scope, &workspace),
            Err(Error::Forbidden)
        ));
        let rendered = render(service, trigger, &scope, &workspace).unwrap();
        let metadata = object(&object(&rendered.service)["metadata"]);
        let labels = object(&metadata["labels"]);
        assert_eq!(
            labels["codetether.run/tenant"],
            Value::String("CODEBASE_ID".into())
        );
        assert_eq!(
            labels["codetether.run/codebase"],
            Value::String("workspace-1".into())
        );
        let spec = object(&object(&rendered.trigger)["spec"]);
        let filter = object(&object(&spec["filter"])["attributes"]);
        assert_eq!(filter["tenant"], Value::String("CODEBASE_ID".into()));
        assert_eq!(filter["session"], Value::String("session-1".into()));
        assert!(encode(&rendered.service).contains("VAULT_K8S_SA_JWT_PATH"));
        if persistence {
            assert!(encode(&rendered.service).contains("workspace-volume"));
            let missing = Workspace {
                pvc_name: None,
                ..workspace
            };
            assert!(matches!(
                render(service, trigger, &scope, &missing),
                Err(Error::Invalid)
            ));
        }
        let wrong_namespace = Scope {
            namespace: "elsewhere",
            ..scope
        };
        assert!(matches!(
            render(service, trigger, &wrong_namespace, &workspace),
            Err(Error::Forbidden)
        ));
        let traversal = Workspace {
            base_path: "/workspace/../other",
            ..workspace
        };
        assert!(matches!(
            render(service, trigger, &scope, &traversal),
            Err(Error::Invalid)
        ));
    }
}
