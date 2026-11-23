//! Read-only workspace evidence. Cached remote refs are not proof of remote
//! durability; this audit never fetches, pushes, resets, or deletes anything.
use crate::job_process::{Error, Invocation};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq, Eq)]
pub struct Evidence {
    pub workspace_clean: bool,
    pub stash_empty: bool,
    pub unpushed: bool,
    pub head_sha: String,
    pub local_branch_heads: BTreeMap<String, String>,
}

impl Evidence {
    /// Eligibility under the local-ref heuristic only. Callers must separately
    /// establish successful task completion and confirmed worker shutdown.
    pub fn cleanup_eligible(&self) -> bool {
        self.workspace_clean && self.stash_empty && !self.unpushed
    }
}

/// Inspect a canonical, standalone checkout before the supplied deadline.
/// Errors contain fixed diagnostic codes, never Git stderr or file contents.
pub fn audit(
    workspace: &Path,
    deadline: Instant,
    terminated: &AtomicBool,
) -> Result<Evidence, &'static str> {
    check_deadline(deadline, terminated)?;
    if !workspace.is_absolute() || workspace.canonicalize().ok().as_deref() != Some(workspace) {
        return Err("audit_workspace_invalid");
    }
    let git_dir = workspace.join(".git");
    if !git_dir.is_dir()
        || git_dir.is_symlink()
        || [
            "modules",
            "shallow",
            "info/grafts",
            "objects/info/alternates",
        ]
        .iter()
        .any(|name| git_dir.join(name).symlink_metadata().is_ok())
    {
        return Err("audit_git_layout_unsupported");
    }
    let reader = Reader {
        workspace,
        deadline,
        terminated,
    };
    let root = reader.git(&["rev-parse", "--show-toplevel"], &[0])?;
    if Path::new(root.trim()).canonicalize().ok().as_deref() != Some(workspace) {
        return Err("audit_workspace_not_root");
    }
    if !reader
        .git(
            &[
                "config",
                "--local",
                "--includes",
                "--name-only",
                "--get-regexp",
                r"^(filter\.|remote\..*\.promisor$|extensions\.partialclone$)",
            ],
            &[0, 1],
        )?
        .is_empty()
    {
        return Err("audit_filters_or_partial_clone");
    }
    if reader
        .git(&["rev-parse", "--is-shallow-repository"], &[0])?
        .trim()
        != "false"
    {
        return Err("audit_shallow_repository");
    }
    if !reader
        .git(&["symbolic-ref", "--quiet", "HEAD"], &[0, 1])?
        .starts_with("refs/heads/")
    {
        return Err("audit_detached_head");
    }
    let clean = reader
        .git(
            &[
                "status",
                "--porcelain",
                "--untracked-files=normal",
                "--ignore-submodules=none",
            ],
            &[0],
        )?
        .trim()
        .is_empty();
    let stash_empty = reader
        .git(
            &["stash", "list", "--format=%gd", "--no-show-signature"],
            &[0],
        )?
        .trim()
        .is_empty();
    let head_sha = reader.git(&["rev-parse", "HEAD"], &[0])?.trim().to_owned();
    if !object_id(&head_sha) {
        return Err("audit_head_invalid");
    }
    let records = reader.git(
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/heads",
        ],
        &[0],
    )?;
    let mut local_branch_heads = BTreeMap::new();
    for record in records.lines() {
        let (branch, sha) = record.split_once(' ').ok_or("audit_branch_invalid")?;
        if !branch.starts_with("refs/heads/")
            || branch.chars().any(char::is_control)
            || local_branch_heads.contains_key(branch)
        {
            return Err("audit_branch_invalid");
        }
        if !object_id(sha) {
            return Err("audit_head_invalid");
        }
        reader.git(&["check-ref-format", branch], &[0])?;
        local_branch_heads.insert(branch.to_owned(), sha.to_owned());
    }
    if local_branch_heads.is_empty()
        || reader
            .git(
                &["for-each-ref", "--format=%(refname)", "refs/remotes"],
                &[0],
            )?
            .trim()
            .is_empty()
    {
        return Err("audit_refs_missing");
    }
    let mut unpushed = false;
    for branch in local_branch_heads.keys() {
        let count = reader.git(&["rev-list", "--count", branch, "--not", "--remotes"], &[0])?;
        let count = count.trim();
        if count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) {
            return Err("audit_count_invalid");
        }
        unpushed |= count.bytes().any(|b| b != b'0');
    }
    check_deadline(deadline, terminated)?;
    Ok(Evidence {
        workspace_clean: clean && stash_empty,
        stash_empty,
        unpushed,
        head_sha,
        local_branch_heads,
    })
}

fn object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn check_deadline(deadline: Instant, terminated: &AtomicBool) -> Result<(), &'static str> {
    if terminated.load(Ordering::Acquire) || Instant::now() >= deadline {
        Err("audit_deadline_or_termination")
    } else {
        Ok(())
    }
}

struct Reader<'a> {
    workspace: &'a Path,
    deadline: Instant,
    terminated: &'a AtomicBool,
}

impl Reader<'_> {
    fn git(&self, args: &[&str], allowed: &[i32]) -> Result<String, &'static str> {
        check_deadline(self.deadline, self.terminated)?;
        // Explicit environment also excludes GIT_CONFIG_COUNT, GIT_DIR,
        // GIT_WORK_TREE, loader overrides, and credential-bearing variables.
        let environment = [
            ("PATH", "/usr/bin:/bin"),
            ("LC_ALL", "C"),
            ("GIT_OPTIONAL_LOCKS", "0"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ]
        .into_iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)))
        .chain(std::iter::once((
            OsString::from("GIT_CEILING_DIRECTORIES"),
            self.workspace
                .parent()
                .ok_or("audit_workspace_invalid")?
                .as_os_str()
                .to_owned(),
        )))
        .collect();
        let arguments = [
            "--no-pager",
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "log.showSignature=false",
        ]
        .into_iter()
        .chain(args.iter().copied())
        .map(OsString::from)
        .collect();
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining < Duration::from_millis(1) {
            return Err("audit_deadline_or_termination");
        }
        let output = Invocation {
            executable: "/usr/bin/git".into(),
            arguments,
            directory: self.workspace.to_owned(),
            environment,
            timeout: remaining.min(Duration::from_secs(5)),
            output_limit: 1024 * 1024,
        }
        .run()
        .map_err(|e| {
            if e == Error::Timeout {
                "audit_git_timeout"
            } else {
                "audit_git_failed"
            }
        })?;
        check_deadline(self.deadline, self.terminated)?;
        if !output
            .status
            .code()
            .is_some_and(|code| allowed.contains(&code))
        {
            return Err("audit_git_failed");
        }
        String::from_utf8(output.stdout).map_err(|_| "audit_git_failed")
    }
}
