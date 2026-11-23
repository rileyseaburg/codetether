//! Reconstruct one isolated Job workspace from its authoritative Git remote.
use crate::{
    job_process::{Error as ProcessError, Invocation, Output},
    json::{Object, Value},
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
mod hooks;
pub type Error = &'static str;
pub struct Config {
    environment: BTreeMap<String, String>,
    root: PathBuf,
    workspace: String,
    url: String,
    branch: String,
    target: String,
    base: String,
    expected: String,
    helper: String,
    clone_timeout: Duration,
    hook_timeout: Duration,
}
impl Config {
    pub fn new(mut env: BTreeMap<String, String>) -> Result<Self, Error> {
        let required = |key: &str| {
            env.get(key)
                .filter(|s| !s.is_empty())
                .cloned()
                .ok_or("workspace_bootstrap_failed")
        };
        let workspace = required("JOB_WORKSPACE_ID")?;
        if workspace.len() > 128
            || !workspace
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            return Err("workspace_identifier_invalid");
        }
        let root = PathBuf::from(
            env.get("JOB_WORKSPACE_ROOT")
                .map(String::as_str)
                .unwrap_or("/var/lib/codetether/repos"),
        );
        if !root.is_absolute() {
            return Err("workspace_bootstrap_failed");
        }
        if fs::symlink_metadata(root.join(&workspace)).is_ok() {
            return Err("workspace_not_empty");
        }
        let url = required("JOB_GIT_URL")?;
        if !valid_url(&url, false) {
            return Err("git_url_invalid");
        }
        let server = required("CODETETHER_SERVER")?;
        if !valid_url(&server, true) {
            return Err("server_invalid");
        }
        let branch = required("JOB_GIT_BRANCH")?;
        let target = required("JOB_TARGET_BRANCH")?;
        let base = env.get("JOB_BASE_BRANCH").cloned().unwrap_or_default();
        for name in [&branch, &target, &base]
            .into_iter()
            .filter(|s| !s.is_empty())
        {
            if name.starts_with('-')
                || name.len() > 1024
                || name.chars().any(char::is_whitespace)
                || name.chars().any(char::is_control)
            {
                return Err("branch_invalid");
            }
        }
        let expected = env.get("JOB_EXPECTED_HEAD").cloned().unwrap_or_default();
        if !expected.is_empty()
            && (!(expected.len() == 40 || expected.len() == 64)
                || !expected.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("head_invalid");
        }
        let clone_timeout = seconds(&env, "JOB_CLONE_TIMEOUT_SECONDS", 3000)?;
        let hook_timeout = seconds(&env, "JOB_HOOK_INSTALL_TIMEOUT_SECONDS", 900)?;
        let helper = format!(
            "!codetether git-credential-helper --workspace-id {workspace} --server '{server}'"
        );
        env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
        env.insert("LC_ALL".into(), "C".into());
        Ok(Self {
            environment: env,
            root,
            workspace,
            url,
            branch,
            target,
            base,
            expected,
            helper,
            clone_timeout,
            hook_timeout,
        })
    }
    fn run(
        &self,
        program: &str,
        args: Vec<OsString>,
        path: &Path,
        timeout: Duration,
    ) -> Result<Output, Error> {
        let mut arguments = vec![OsString::from(program)];
        arguments.extend(args);
        Invocation {
            executable: "/usr/bin/env".into(),
            arguments,
            directory: path.into(),
            environment: self
                .environment
                .iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            timeout,
            output_limit: 1024 * 1024,
        }
        .run()
        .map_err(|e| match e {
            ProcessError::Timeout => "workspace_bootstrap_timeout",
            ProcessError::OutputLimit => "workspace_bootstrap_output_limit",
            _ => "workspace_bootstrap_failed",
        })
    }
    fn git(&self, path: &Path, args: &[&str], timeout: Duration) -> Result<String, Error> {
        let mut arguments = vec![
            "-c".into(),
            format!("credential.helper={}", self.helper).into(),
            "-c".into(),
            "credential.useHttpPath=true".into(),
        ];
        arguments.extend(args.iter().map(OsString::from));
        let result = self.run("git", arguments, path, timeout)?;
        if !result.status.success() {
            let text = String::from_utf8_lossy(&result.stderr);
            return Err(if text.contains("No space left on device") {
                "workspace_storage_exhausted"
            } else if text.contains("Authentication failed") {
                "workspace_git_auth_failed"
            } else {
                "git_bootstrap_failed"
            });
        }
        String::from_utf8(result.stdout)
            .map(|s| s.trim().to_owned())
            .map_err(|_| "git_bootstrap_failed")
    }
    pub fn prepare(&self) -> Result<Value, Error> {
        fs::create_dir_all(&self.root).map_err(|_| "workspace_bootstrap_failed")?;
        let git_time = Duration::from_secs(600);
        for name in [&self.branch, &self.target, &self.base]
            .into_iter()
            .filter(|s| !s.is_empty())
        {
            self.git(
                &self.root,
                &["check-ref-format", "--branch", name],
                git_time,
            )
            .map_err(|_| "branch_invalid")?;
        }
        let disk = self.run(
            "df",
            vec![
                "--output=avail".into(),
                "-B1".into(),
                self.root.as_os_str().to_owned(),
            ],
            &self.root,
            Duration::from_secs(10),
        )?;
        let free = String::from_utf8_lossy(&disk.stdout)
            .split_whitespace()
            .last()
            .and_then(|n| n.parse::<u64>().ok())
            .filter(|_| disk.status.success())
            .ok_or("workspace_bootstrap_failed")?;
        if free < 10 * 1024 * 1024 * 1024 {
            return Err("workspace_storage_insufficient");
        }
        let path = self.root.join(&self.workspace);
        fs::create_dir(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                "workspace_not_empty"
            } else {
                "workspace_bootstrap_failed"
            }
        })?;
        let destination = path.to_str().ok_or("workspace_bootstrap_failed")?;
        self.git(
            &self.root,
            &[
                "clone",
                "--no-tags",
                "--single-branch",
                "--branch",
                &self.branch,
                "--",
                &self.url,
                destination,
            ],
            self.clone_timeout,
        )?;
        let head = self.git(&path, &["rev-parse", "HEAD"], git_time)?;
        if !self.expected.is_empty() && !head.eq_ignore_ascii_case(&self.expected) {
            return Err("remote_head_advanced");
        }
        if self.branch != self.target {
            self.git(&path, &["checkout", "-b", &self.target], git_time)?;
        }
        self.git(
            &path,
            &["config", "credential.helper", &self.helper],
            git_time,
        )?;
        self.git(
            &path,
            &["config", "credential.useHttpPath", "true"],
            git_time,
        )?;
        let sync = self.sync_base(&path)?;
        let installed = self.install_hooks(&path)?;
        Ok(Value::Object(Object::from([
            (
                "diagnostic".into(),
                Value::String("workspace_bootstrapped".into()),
            ),
            ("head".into(), Value::String(head)),
            ("workspace".into(), Value::String(self.workspace.clone())),
            ("base_sync".into(), Value::String(sync.into())),
            (
                "hooks".into(),
                Value::Array(installed.into_iter().map(Value::String).collect()),
            ),
        ])))
    }
    fn sync_base(&self, path: &Path) -> Result<&'static str, Error> {
        if self.base.is_empty() || self.base == self.branch {
            return Ok("not_applicable");
        }
        let timeout = Duration::from_secs(600);
        let tip = format!("refs/remotes/origin/{}", self.base);
        self.git(
            path,
            &[
                "fetch",
                "--no-tags",
                "origin",
                &format!("+refs/heads/{}:{tip}", self.base),
            ],
            timeout,
        )?;
        if self.git(
            path,
            &["rev-list", "--count", &format!("HEAD..{tip}")],
            timeout,
        )? == "0"
        {
            return Ok("current");
        }
        if let Err(error) = self.git(
            path,
            &[
                "-c",
                "user.name=CodeTether Agent",
                "-c",
                "user.email=agent@codetether.run",
                "merge",
                "--no-edit",
                &tip,
            ],
            timeout,
        ) {
            let conflict = self
                .git(path, &["ls-files", "--unmerged"], timeout)
                .is_ok_and(|s| !s.is_empty());
            let aborted = self.git(path, &["merge", "--abort"], timeout);
            if conflict && aborted.is_ok() {
                return Ok("conflict");
            }
            return Err(error);
        }
        Ok("merged")
    }
}
fn seconds(env: &BTreeMap<String, String>, key: &str, default: u64) -> Result<Duration, Error> {
    let value = env
        .get(key)
        .map(|v| v.parse::<u64>())
        .transpose()
        .map_err(|_| "workspace_bootstrap_failed")?
        .unwrap_or(default);
    if !(1..=3600).contains(&value) {
        return Err("workspace_bootstrap_failed");
    }
    Ok(Duration::from_secs(value))
}
fn valid_url(value: &str, allow_http: bool) -> bool {
    let rest = value.strip_prefix("https://").or_else(|| {
        if allow_http {
            value.strip_prefix("http://")
        } else {
            None
        }
    });
    let Some(rest) = rest else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let (host, port) = authority
        .split_once(':')
        .map_or((authority, None), |(h, p)| (h, Some(p)));
    if host.is_empty()
        || host
            .split('.')
            .any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-'))
        || port.is_some_and(|p| {
            !p.bytes().all(|b| b.is_ascii_digit()) || !matches!(p.parse::<u16>(), Ok(1..))
        })
    {
        return false;
    }
    value.len() <= 4096
        && !rest.is_empty()
        && !rest.starts_with('/')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~:/".contains(&b))
}
