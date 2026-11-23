//! Deployment checks use Helm and OPA, never a Python runtime.
use std::{fs, path::PathBuf, process::Command};
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}
#[test]
fn chart_policy_copy_matches_canonical_sources() {
    let root = root();
    for entry in fs::read_dir(root.join("policies")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "rego") || path.file_name().unwrap() == "data.json"
        {
            let bundled = root
                .join("chart/a2a-server/policies")
                .join(path.file_name().unwrap());
            assert_eq!(
                fs::read(&path).unwrap(),
                fs::read(bundled).unwrap(),
                "policy drift: {}",
                path.display()
            );
        }
    }
}
#[test]
fn helm_includes_complete_bundle_and_sidecar_in_every_deployment_mode() {
    for (enabled, bluegreen, mode, count) in [
        (true, false, "legacy", 1),
        (true, true, "legacy", 3),
        (true, true, "bluegreen", 3),
        (false, false, "legacy", 0),
        (false, true, "legacy", 0),
    ] {
        let output = Command::new("helm")
            .current_dir(root())
            .args([
                "template",
                "policy-check",
                "chart/a2a-server",
                "--set",
                &format!("opa.enabled={enabled}"),
                "--set",
                &format!("blueGreen.enabled={bluegreen}"),
                "--set",
                &format!("blueGreen.mode={mode}"),
            ])
            .output()
            .expect("helm must be on PATH");
        assert!(
            output.status.success(),
            "helm failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rendered = String::from_utf8(output.stdout).unwrap();
        let deployments = if bluegreen { 3 } else { 1 };
        assert_eq!(rendered.matches("- /app/codetether-api\n").count(), deployments);
        assert_eq!(rendered.matches("--check-live").count(), deployments * 2);
        assert_eq!(rendered.matches("--check-ready").count(), deployments);
        assert!(!rendered.contains("- run_server.py\n"));
        assert_eq!(
            rendered.matches("mountPath: /policies\n").count(),
            count,
            "{enabled} {bluegreen} {mode}"
        );
        assert_eq!(rendered.matches("checksum/opa:").count(), count);
        assert_eq!(
            rendered.matches("- name: opa\n          image:").count(),
            count
        );
        if enabled {
            for name in [
                "access.rego",
                "authz.rego",
                "api_keys.rego",
                "tenants.rego",
                "provenance.rego",
                "data.json",
            ] {
                assert!(
                    rendered.contains(&format!("  {name}: |-")),
                    "missing {name}"
                );
                let source = fs::read_to_string(root().join("policies").join(name)).unwrap();
                let indented = source
                    .lines()
                    .map(|line| format!("    {line}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    rendered.contains(&indented),
                    "rendered {name} differs from canonical source"
                );
            }
            assert!(!rendered.contains("  access_test.rego: |-"));
        } else {
            assert!(!rendered.contains("  access.rego: |-"));
        }
    }
}
