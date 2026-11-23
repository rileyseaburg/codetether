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
        assert_eq!(
            rendered.matches("- /app/codetether-api\n").count(),
            deployments * 4 // Server command plus three exec probes.
        );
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

#[test]
fn native_identity_mounts_and_settings_cover_every_server_deployment() {
    for (bluegreen, mode, count) in [
        (false, "legacy", 1),
        (true, "legacy", 3),
        (true, "bluegreen", 3),
    ] {
        let output = Command::new("helm").current_dir(root()).args([
            "template", "identity-check", "chart/a2a-server", "--set",
            &format!("blueGreen.enabled={bluegreen},blueGreen.mode={mode}"),
            "--set", "nativeIdentity.keycloak.existingSecret=trusted-keycloak,nativeIdentity.keycloak.validUntil=4102444800",
            "--set", "nativeIdentity.spiffe.existingSecret=trusted-spiffe,nativeIdentity.spiffe.validUntil=4102444800,spiffe.enabled=true",
        ]).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rendered = String::from_utf8(output.stdout).unwrap();
        for field in [
            "OPA_ADDR",
            "CODETETHER_POLICY_DATA_FILE",
            "KEYCLOAK_AUDIENCE",
            "CODETETHER_JWKS_FILE",
            "CODETETHER_JWKS_VALID_UNTIL",
            "SPIFFE_BUNDLE_FILE",
            "SPIFFE_BUNDLE_VALID_UNTIL",
        ] {
            assert_eq!(
                rendered.matches(&format!("- name: {field}\n")).count(),
                count,
                "{field}"
            );
        }
        for directory in ["/var/run/codetether-keycloak", "/var/run/codetether-spiffe"] {
            assert_eq!(
                rendered
                    .matches(&format!(
                        "mountPath: {directory}\n              readOnly: true"
                    ))
                    .count(),
                count
            );
        }
        for name in ["trusted-keycloak", "trusted-spiffe"] {
            assert_eq!(
                rendered.matches(&format!("secretName: \"{name}\"")).count(),
                count
            );
        }
        assert!(!rendered.contains("- name: SPIFFE_ISSUER\n"));
        assert!(!rendered.contains("subPath:"));
    }
    for settings in [
        "nativeIdentity.keycloak.existingSecret=keys",
        "nativeIdentity.keycloak.existingSecret=keys,nativeIdentity.keycloak.validUntil=-1",
        "nativeIdentity.spiffe.existingSecret=keys,nativeIdentity.spiffe.validUntil=4102444800",
        "nativeIdentity.spiffe.existingSecret=keys,spiffe.enabled=true",
    ] {
        let output = Command::new("helm")
            .current_dir(root())
            .args([
                "template",
                "identity-check",
                "chart/a2a-server",
                "--set",
                settings,
            ])
            .output()
            .unwrap();
        assert!(!output.status.success(), "accepted {settings}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("native"));
    }
}
