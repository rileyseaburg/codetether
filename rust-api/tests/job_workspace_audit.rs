#![cfg(target_os = "linux")]
use codetether_api::job_supervisor::audit::{Evidence, audit};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Fixture(PathBuf);
static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "ct-audit-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-b", "main"]);
        fs::write(root.join("tracked"), "initial\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "initial"]);
        git(&root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        Self(root)
    }
    fn audit(&self) -> Result<Evidence, &'static str> {
        audit(
            &self.0,
            Instant::now() + Duration::from_secs(15),
            &AtomicBool::new(false),
        )
    }
}
fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("/usr/bin/git")
        .args(args)
        .current_dir(path)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Audit Test")
        .env("GIT_COMMITTER_NAME", "Audit Test")
        .env("GIT_AUTHOR_EMAIL", "audit@example.invalid")
        .env("GIT_COMMITTER_EMAIL", "audit@example.invalid")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn detects_dirty_files_stashes_and_unpushed_branches_without_mutation() {
    let f = Fixture::new();
    let head = git(&f.0, &["rev-parse", "HEAD"]);
    let result = f.audit().unwrap();
    assert!(result.cleanup_eligible());
    assert_eq!(result.head_sha, head);
    assert_eq!(result.local_branch_heads["refs/heads/main"], head);

    fs::write(f.0.join("untracked"), "keep me").unwrap();
    assert!(!f.audit().unwrap().cleanup_eligible());
    assert_eq!(
        fs::read_to_string(f.0.join("untracked")).unwrap(),
        "keep me"
    );
    fs::remove_file(f.0.join("untracked")).unwrap();
    fs::write(f.0.join("tracked"), "work in progress\n").unwrap();
    git(&f.0, &["stash", "push", "-m", "keep stash"]);
    let result = f.audit().unwrap();
    assert!(!result.stash_empty);
    assert!(!result.workspace_clean);
    assert!(!result.cleanup_eligible());
    assert!(!git(&f.0, &["stash", "list"]).is_empty());
    git(&f.0, &["stash", "pop"]);
    git(&f.0, &["checkout", "-b", "other"]);
    git(&f.0, &["add", "."]);
    git(&f.0, &["commit", "-m", "local work"]);
    let other_head = git(&f.0, &["rev-parse", "HEAD"]);
    git(&f.0, &["checkout", "main"]);
    let result = f.audit().unwrap();
    assert!(result.workspace_clean);
    assert!(result.unpushed);
    assert!(!result.cleanup_eligible());
    assert_eq!(result.local_branch_heads["refs/heads/other"], other_head);
    assert_eq!(git(&f.0, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&f.0, &["rev-parse", "refs/remotes/origin/main"]), head);
}

#[test]
fn refuses_unknown_or_unsupported_repository_state() {
    let f = Fixture::new();
    git(&f.0, &["update-ref", "-d", "refs/remotes/origin/main"]);
    assert_eq!(f.audit(), Err("audit_refs_missing"));
    git(&f.0, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&f.0, &["checkout", "--detach"]);
    assert_eq!(f.audit(), Err("audit_detached_head"));
    git(&f.0, &["checkout", "main"]);
    for entry in [
        "modules",
        "shallow",
        "info/grafts",
        "objects/info/alternates",
    ] {
        let path = f.0.join(".git").join(entry);
        fs::write(&path, "").unwrap();
        assert_eq!(f.audit(), Err("audit_git_layout_unsupported"), "{entry}");
        fs::remove_file(path).unwrap();
    }
    let marker = f.0.join("filter-ran");
    git(
        &f.0,
        &[
            "config",
            "filter.danger.clean",
            &format!("touch {}", marker.display()),
        ],
    );
    assert_eq!(f.audit(), Err("audit_filters_or_partial_clone"));
    assert!(!marker.exists());
    git(&f.0, &["config", "--remove-section", "filter.danger"]);
    git(&f.0, &["config", "remote.origin.promisor", "true"]);
    assert_eq!(f.audit(), Err("audit_filters_or_partial_clone"));
}

#[test]
fn rejects_symlinks_worktrees_and_expired_or_cancelled_audits() {
    let f = Fixture::new();
    assert_eq!(
        audit(&f.0, Instant::now(), &AtomicBool::new(false)),
        Err("audit_deadline_or_termination")
    );
    assert_eq!(
        audit(
            &f.0,
            Instant::now() + Duration::from_secs(15),
            &AtomicBool::new(true)
        ),
        Err("audit_deadline_or_termination")
    );
    let alias = f.0.join("alias");
    std::os::unix::fs::symlink(&f.0, &alias).unwrap();
    assert_eq!(
        audit(
            &alias,
            Instant::now() + Duration::from_secs(15),
            &AtomicBool::new(false)
        ),
        Err("audit_workspace_invalid")
    );
    fs::remove_file(alias).unwrap();
    let linked = f.0.join("linked");
    git(
        &f.0,
        &["worktree", "add", "-b", "linked", linked.to_str().unwrap()],
    );
    assert_eq!(
        audit(
            &linked,
            Instant::now() + Duration::from_secs(15),
            &AtomicBool::new(false)
        ),
        Err("audit_git_layout_unsupported")
    );
}

#[test]
fn does_not_run_repository_fsmonitor_or_contact_remote() {
    let f = Fixture::new();
    let marker = f.0.join(".git/fsmonitor-ran");
    let hook = f.0.join(".git/fsmonitor-hook");
    fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    git(&f.0, &["config", "core.fsmonitor", hook.to_str().unwrap()]);
    git(
        &f.0,
        &[
            "remote",
            "add",
            "origin",
            "https://127.0.0.1:1/must-not-connect",
        ],
    );
    assert!(f.audit().unwrap().cleanup_eligible());
    assert!(!marker.exists());
}

#[test]
fn pushed_branch_with_stale_tracking_refs_remains_ineligible() {
    let origin = Fixture::new();
    let checkout = origin.0.join("checkout");
    git(
        &origin.0,
        &[
            "clone",
            "--single-branch",
            "--branch",
            "main",
            ".",
            "checkout",
        ],
    );
    git(&checkout, &["checkout", "-b", "job/topic"]);
    fs::write(checkout.join("job-output"), "new commit\n").unwrap();
    git(&checkout, &["add", "."]);
    git(&checkout, &["commit", "-m", "job result"]);
    git(&checkout, &["push", "origin", "HEAD:refs/heads/job/topic"]);
    let result = audit(
        &checkout,
        Instant::now() + Duration::from_secs(15),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(result.unpushed);
    assert!(!result.cleanup_eligible());
    assert_eq!(
        result.local_branch_heads["refs/heads/job/topic"],
        git(&origin.0, &["rev-parse", "refs/heads/job/topic"])
    );
}

#[test]
fn supports_sha256_repositories_and_uninitialised_submodule_declarations() {
    let fixture = Fixture::new();
    let root = fixture.0.join("sha256");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "--object-format=sha256", "-b", "main"]);
    fs::write(
        root.join(".gitmodules"),
        "[submodule \"optional\"]\npath = optional\nurl = https://127.0.0.1:1/unused\n",
    )
    .unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "submodule declaration only"]);
    git(&root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let result = audit(
        &root,
        Instant::now() + Duration::from_secs(15),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(result.cleanup_eligible());
    assert_eq!(result.head_sha.len(), 64);
    assert_eq!(
        result.local_branch_heads["refs/heads/main"],
        result.head_sha
    );
}

#[test]
fn audit_executable_emits_metadata_and_fixed_errors() {
    use codetether_api::json::{self, Value};
    let f = Fixture::new();
    let binary = env!("CARGO_BIN_EXE_codetether-job-audit");
    let output = Command::new(binary)
        .arg(&f.0)
        .arg("15000")
        .env("GIT_DIR", "/nonexistent-secret-location")
        .env("CODETETHER_TOKEN", "never-print-this-token")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    let Value::Object(fields) = json::parse(&text).unwrap() else {
        panic!("expected object")
    };
    assert_eq!(fields.get("cleanup_eligible"), Some(&Value::Bool(true)));
    assert_eq!(
        fields.get("audit_diagnostic"),
        Some(&Value::String("audit_local_refs_only".into()))
    );
    assert!(!text.contains("never-print"));
    assert!(!text.contains("secret-location"));
    for args in [
        vec![],
        vec!["/private-workspace", "0"],
        vec!["/private-workspace", "3600001"],
        vec!["/private-workspace", "15000"],
    ] {
        let output = Command::new(binary).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap();
        let Value::Object(fields) = json::parse(&text).unwrap() else {
            panic!("expected object")
        };
        assert_eq!(fields.get("cleanup_eligible"), Some(&Value::Bool(false)));
        assert_eq!(fields.get("local_branch_heads"), Some(&Value::Null));
        assert!(!text.contains("private-workspace"));
    }
}
