#![cfg(target_os = "linux")]
use codetether_api::{job_bootstrap::Config, json::Value};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};
struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "ct-bootstrap-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn env(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "PATH".into(),
                format!("{}/bin:/usr/bin:/bin", self.0.display()),
            ),
            ("HOME".into(), self.0.display().to_string()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            ("GIT_CONFIG_COUNT".into(), "1".into()),
            (
                "GIT_CONFIG_KEY_0".into(),
                format!("url.file://{}/.insteadOf", self.0.display()),
            ),
            (
                "GIT_CONFIG_VALUE_0".into(),
                "https://fixture.invalid/".into(),
            ),
            (
                "JOB_WORKSPACE_ROOT".into(),
                self.0.join("jobs").display().to_string(),
            ),
            ("JOB_WORKSPACE_ID".into(), "workspace".into()),
            (
                "JOB_GIT_URL".into(),
                "https://fixture.invalid/origin".into(),
            ),
            ("JOB_GIT_BRANCH".into(), "feature".into()),
            ("JOB_TARGET_BRANCH".into(), "job-branch".into()),
            ("JOB_BASE_BRANCH".into(), "main".into()),
            ("CODETETHER_SERVER".into(), "https://api.invalid".into()),
        ])
    }
    fn origin(&self, conflict: bool) -> String {
        let origin = self.0.join("origin");
        fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-b", "main"]);
        fs::write(origin.join("file"), "original\n").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-m", "initial"]);
        git(&origin, &["checkout", "-b", "feature"]);
        fs::write(
            origin.join(if conflict { "file" } else { "feature" }),
            "feature\n",
        )
        .unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-m", "feature"]);
        let head = git(&origin, &["rev-parse", "HEAD"]);
        git(&origin, &["checkout", "main"]);
        fs::write(
            origin.join(if conflict { "file" } else { "base" }),
            "base\n",
        )
        .unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-m", "base"]);
        head
    }
}
fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}
#[test]
fn clone_checks_pin_creates_target_and_merges_base_without_rewriting_source() {
    let fixture = Fixture::new();
    let head = fixture.origin(false);
    let mut env = fixture.env();
    env.insert("JOB_EXPECTED_HEAD".into(), head.clone());
    let Value::Object(result) = Config::new(env).unwrap().prepare().unwrap() else {
        panic!()
    };
    assert_eq!(result["base_sync"], Value::String("merged".into()));
    assert_eq!(result["head"], Value::String(head));
    let workspace = fixture.0.join("jobs/workspace");
    assert_eq!(git(&workspace, &["branch", "--show-current"]), "job-branch");
    assert!(workspace.join("base").is_file());
    assert!(workspace.join("feature").is_file());
    assert!(git(&workspace, &["status", "--porcelain"]).is_empty());
    assert_eq!(
        git(&fixture.0.join("origin"), &["branch", "--show-current"]),
        "main"
    );
    assert!(matches!(
        Config::new(fixture.env()),
        Err("workspace_not_empty")
    ));
}
#[test]
fn moved_head_and_conflicts_preserve_the_cloned_work() {
    let fixture = Fixture::new();
    let head = fixture.origin(true);
    let mut env = fixture.env();
    env.insert("JOB_EXPECTED_HEAD".into(), head.clone());
    let Value::Object(result) = Config::new(env).unwrap().prepare().unwrap() else {
        panic!()
    };
    assert_eq!(result["base_sync"], Value::String("conflict".into()));
    let workspace = fixture.0.join("jobs/workspace");
    assert_eq!(git(&workspace, &["rev-parse", "HEAD"]), head);
    assert!(!workspace.join(".git/MERGE_HEAD").exists());
    let mut env = fixture.env();
    env.insert("JOB_WORKSPACE_ID".into(), "wrong-pin".into());
    env.insert("JOB_EXPECTED_HEAD".into(), "0".repeat(40));
    assert_eq!(
        Config::new(env).unwrap().prepare(),
        Err("remote_head_advanced")
    );
    assert!(fixture.0.join("jobs/wrong-pin/file").is_file());
}
#[test]
fn invalid_inputs_and_existing_destinations_are_rejected() {
    let fixture = Fixture::new();
    for (key, value) in [
        ("JOB_WORKSPACE_ID", "../escape"),
        ("JOB_GIT_URL", "https://user:secret@fixture.invalid/origin"),
        ("CODETETHER_SERVER", "https://host/';exit"),
        ("JOB_GIT_BRANCH", "--upload-pack=bad"),
        ("JOB_EXPECTED_HEAD", "not-a-sha"),
        ("JOB_CLONE_TIMEOUT_SECONDS", "0"),
    ] {
        let mut env = fixture.env();
        env.insert(key.into(), value.into());
        assert!(Config::new(env).is_err(), "{key}");
    }
    fs::create_dir_all(fixture.0.join("jobs")).unwrap();
    std::os::unix::fs::symlink("missing", fixture.0.join("jobs/workspace")).unwrap();
    assert!(matches!(
        Config::new(fixture.env()),
        Err("workspace_not_empty")
    ));
}
#[test]
fn hook_installation_keeps_custom_hooks_and_rejects_failures() {
    let fixture = Fixture::new();
    let env = fixture.env();
    let config = Config::new(env).unwrap();
    let repo = fixture.0.join("hooks");
    fs::create_dir_all(repo.join(".githooks")).unwrap();
    fs::create_dir_all(repo.join(".git/hooks")).unwrap();
    fs::create_dir_all(repo.join("scripts/dev")).unwrap();
    fs::create_dir_all(fixture.0.join("bin")).unwrap();
    fs::write(
        repo.join(".pre-commit-config.yaml"),
        "default_install_hook_types: [pre-commit, post-commit]\n",
    )
    .unwrap();
    fs::write(repo.join(".githooks/pre-push"), "owned\n").unwrap();
    fs::write(repo.join(".githooks/post-commit"), "owned\n").unwrap();
    fs::write(
        repo.join(".git/hooks/post-commit"),
        "File generated by pre-commit\n",
    )
    .unwrap();
    fs::write(repo.join(".git/hooks/pre-push"), "custom\n").unwrap();
    fs::write(
        repo.join("scripts/dev/install-pre-push-cache-gate.sh"),
        "#!/bin/sh\nprintf installed > installed-gate\n",
    )
    .unwrap();
    let tool = fixture.0.join("bin/pre-commit");
    fs::write(
        &tool,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > installed-precommit\n",
    )
    .unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        config.install_hooks(&repo).unwrap(),
        vec!["pre-push", "pre-commit"]
    );
    assert!(!repo.join(".git/hooks/post-commit").exists());
    assert_eq!(
        fs::read_to_string(repo.join(".git/hooks/pre-push")).unwrap(),
        "custom\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("installed-precommit")).unwrap(),
        "install\n--install-hooks\n--hook-type\npre-commit\n"
    );
    fs::write(tool, "#!/bin/sh\nexit 1\n").unwrap();
    assert_eq!(
        config.install_hooks(&repo),
        Err("workspace_hooks_unavailable")
    );
    fs::remove_file(repo.join("scripts/dev/install-pre-push-cache-gate.sh")).unwrap();
    assert_eq!(
        config.install_hooks(&repo),
        Err("workspace_hooks_unavailable")
    );
}

#[test]
fn bootstrap_cli_records_private_metadata_without_following_result_symlinks() {
    let fixture = Fixture::new();
    fixture.origin(false);
    let result_path = fixture.0.join("result.json");
    let victim = fixture.0.join("preserve");
    fs::write(&victim, "keep me").unwrap();
    std::os::unix::fs::symlink(&victim, &result_path).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_codetether-job-bootstrap"))
        .env_clear()
        .envs(fixture.env())
        .env("JOB_BOOTSTRAP_RESULT_PATH", &result_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me");
    assert!(
        !fs::symlink_metadata(&result_path)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::metadata(&result_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::read(&result_path).unwrap(), output.stdout);
    let mut env = fixture.env();
    env.insert("JOB_WORKSPACE_ID".into(), "bad-url".into());
    env.insert(
        "JOB_GIT_URL".into(),
        "https://user:do-not-print@fixture.invalid/origin".into(),
    );
    let failed = Command::new(env!("CARGO_BIN_EXE_codetether-job-bootstrap"))
        .env_clear()
        .envs(env)
        .env("JOB_BOOTSTRAP_RESULT_PATH", &result_path)
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(!String::from_utf8_lossy(&failed.stdout).contains("do-not-print"));
    assert!(!String::from_utf8_lossy(&failed.stderr).contains("do-not-print"));
}

#[test]
fn hook_timeout_is_reported_without_exposing_tool_output() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.0.join("bin")).unwrap();
    let tool = fixture.0.join("bin/pre-commit");
    fs::write(&tool, "#!/bin/sh\necho private-hook-output >&2\nsleep 5\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let repo = fixture.0.join("hooks");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join(".pre-commit-config.yaml"), "repos: []\n").unwrap();
    let mut env = fixture.env();
    env.insert("JOB_HOOK_INSTALL_TIMEOUT_SECONDS".into(), "1".into());
    assert_eq!(
        Config::new(env).unwrap().install_hooks(&repo),
        Err("workspace_bootstrap_timeout")
    );
}
