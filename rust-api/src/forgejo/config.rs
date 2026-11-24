//! Operator-owned configuration; request/task metadata never supplies destinations.
mod remediation;
mod status;
use crate::json::{self, Object, Value};
use std::{
    fs::File,
    io::Read,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) struct Binding {
    pub(crate) tenant: String,
    pub(crate) task: String,
    pub(crate) repository: String,
    pub(crate) remote_task: u64,
    pub(crate) terminal_lifecycle: bool,
    pub(crate) terminal_issue: Option<u64>,
    pub(crate) temporal: Option<Temporal>,
    pub(crate) review: Option<Review>,
}
pub(crate) struct Temporal {
    pub(crate) address: SocketAddr,
    pub(crate) namespace: String,
    pub(crate) run_id: String,
    pub(crate) token_file: PathBuf,
}
pub(crate) struct Review {
    pub(crate) number: u64,
    pub(crate) model: String,
    pub(crate) priority: u32,
    pub(crate) timeout: u32,
}
pub(crate) struct OwnerReview {
    pub(crate) tenant: String,
    pub(crate) workspace: String,
    pub(crate) repository: String,
    pub(crate) number: u64,
    pub(crate) worker: String,
    pub(crate) model: String,
}
pub(crate) struct ReviewRepository {
    pub(crate) tenant:String, pub(crate) workspace:String, pub(crate) repository:String,
    pub(crate) worker:String, pub(crate) model:String,
}
pub(crate) struct AutoMerge {
    pub(crate) tenant: String,
    pub(crate) workspace: String,
    pub(crate) repository: String,
    pub(crate) review_workspace: Option<String>,
    pub(crate) api_base: String,
    pub(crate) required: Vec<String>,
}
pub(crate) struct IssueRepository {
    pub(crate) tenant: String,
    pub(crate) workspace: String,
    pub(crate) repository: String,
    pub(crate) worker: String,
    pub(crate) model: String,
    pub(crate) clone_url: String,
}
pub struct Config {
    pub(crate) statuses: Vec<IssueRepository>,
    pub(crate) remediations: Vec<remediation::Repository>,
    pub(crate) issues: Vec<IssueRepository>,
    pub(crate) address: SocketAddr,
    pub(crate) forgejo_token: PathBuf,
    pub(crate) service_token: PathBuf,
    pub(crate) interval: Duration,
    pub(crate) bindings: Vec<Binding>,
    pub(crate) owners: Vec<OwnerReview>,
    pub(crate) repositories: Vec<ReviewRepository>,
    pub(crate) recovery_api_base: Option<String>,
    pub(crate) legacy_inbox_api_base: Option<String>,
    pub(crate) merges: Vec<AutoMerge>,
    pub(crate) task_jobs: Vec<crate::task_jobs::config::Config>,
}
impl Config {
    pub fn from_environment() -> Result<Option<Self>, String> {
        match std::env::var("CODETETHER_FORGEJO_PUBLICATION_FILE") {
            Ok(path) => Self::load(Path::new(&path)).map(Some),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(_) => Err("invalid Forgejo publication configuration path".into()),
        }
    }
    pub fn load(path: &Path) -> Result<Self, String> {
        let source =
            read(path, 128 * 1024).map_err(|_| "cannot read Forgejo publication configuration")?;
        Self::parse(&source).map_err(|_| "invalid Forgejo publication configuration".into())
    }
    fn parse(source: &str) -> Result<Self, ()> {
        let Value::Object(mut root) = json::parse(source).map_err(|_| ())? else {
            return Err(());
        };
        let status_rows = root.remove("status_repositories");
        let remediations = remediation::parse(root.remove("remediation_repositories"))?;
        let issue_rows = match root.remove("issue_repositories") {
            None => Vec::new(),
            Some(Value::Array(rows)) if rows.len() <= 128 => rows,
            _ => return Err(()),
        };
        let task_jobs = crate::task_jobs::config::parse(root.remove("task_jobs"))?;
        let merge_rows = match root.remove("auto_merge") {
            None => Vec::new(),
            Some(Value::Array(rows)) if rows.len() <= 128 => rows,
            _ => return Err(()),
        };
        let recovery_api_base = match root.remove("recovery_api_base") {
            None => None,
            Some(Value::String(base)) => {
                let base = base.trim_end_matches('/');
                let rest = base.strip_prefix("https://").or_else(|| base.strip_prefix("http://")).ok_or(())?;
                if rest.is_empty() || rest.starts_with('/') || base.len() > 8192
                    || base.chars().any(|c| c.is_whitespace() || c.is_control() || "?#@".contains(c)) { return Err(()); }
                Some(base.to_owned())
            }
            _ => return Err(()),
        };
        let legacy_inbox_api_base = match root.remove("legacy_inbox_api_base") {
            None => None,
            Some(Value::String(base)) => {
                let base = base.trim_end_matches('/');
                let rest = base.strip_prefix("https://").or_else(|| base.strip_prefix("http://")).ok_or(())?;
                if rest.is_empty() || rest.starts_with('/') || base.len() > 8192
                    || base.chars().any(|c| c.is_whitespace() || c.is_control() || "?#@".contains(c)) { return Err(()); }
                Some(base.to_owned())
            }
            _ => return Err(()),
        };
        let repository_rows = match root.remove("review_repositories") {
            None => Vec::new(),
            Some(Value::Array(rows)) if rows.len() <= 128 => rows,
            _ => return Err(()),
        };
        let owner_rows = match root.remove("review_owners") {
            None => Vec::new(),
            Some(Value::Array(rows)) if rows.len()<=128 => rows,
            _ => return Err(()),
        };
        fields(
            &root,
            &[
                "address",
                "forgejo_token_file",
                "service_token_file",
                "interval_seconds",
                "bindings",
            ],
        )?;
        let address: SocketAddr = string(&root, "address")?.parse().map_err(|_| ())?;
        if !address.ip().is_loopback() || address.port() == 0 {
            return Err(());
        }
        let statuses = status::parse(status_rows, address)?;
        let forgejo_token = PathBuf::from(string(&root, "forgejo_token_file")?);
        let service_token = PathBuf::from(string(&root, "service_token_file")?);
        if !forgejo_token.is_absolute() || !service_token.is_absolute() {
            return Err(());
        }
        let interval = number(&root, "interval_seconds")?;
        if !(1..=3600).contains(&interval) {
            return Err(());
        }
        let Some(Value::Array(rows)) = root.get("bindings") else {
            return Err(());
        };
        if (statuses.is_empty() && remediations.is_empty() && rows.is_empty() && issue_rows.is_empty() && owner_rows.is_empty() && repository_rows.is_empty() && merge_rows.is_empty() && task_jobs.is_empty()) || statuses.len()+remediations.len()+issue_rows.len()+rows.len()+owner_rows.len()+repository_rows.len()+merge_rows.len()+task_jobs.len() > 128 {
            return Err(());
        }
        let mut issues = Vec::new();
        let mut issue_keys = std::collections::BTreeSet::new();
        for row in issue_rows {
            let Value::Object(row) = row else { return Err(()); };
            fields(&row, &["tenant_id","workspace_id","repository","worker","model","clone_url"])?;
            let tenant = string(&row,"tenant_id")?.to_owned();
            let workspace = string(&row,"workspace_id")?.to_owned();
            let repository = string(&row,"repository")?.to_owned();
            let worker = string(&row,"worker")?.to_owned();
            let model = string(&row,"model")?.to_owned();
            let clone_url = string(&row,"clone_url")?.to_owned();
            if [&tenant,&workspace,&worker,&model].iter().any(|s|s.len()>255)
                || matches!(workspace.as_str(),"global"|"__pending__")
                || !issue_keys.insert(repository.to_ascii_lowercase()) { return Err(()); }
            super::issue_plan::Client::new(address,&repository,&clone_url,"validation-only").map_err(|_|())?;
            issues.push(IssueRepository{tenant,workspace,repository,worker,model,clone_url});
        }
        let mut bindings = Vec::new();
        let mut local = std::collections::BTreeSet::new();
        let mut remote = std::collections::BTreeSet::new();
        for row in rows {
            let Value::Object(row) = row else {
                return Err(());
            };
            let mut required = row.clone();
            let review = match required.remove("review") {
                None => None,
                Some(Value::Object(settings)) => {
                    fields(
                        &settings,
                        &["number", "model", "priority", "timeout_seconds"],
                    )?;
                    let pr_number = number(&settings, "number")?;
                    let model = string(&settings, "model")?.to_owned();
                    let priority = number(&settings, "priority")?;
                    let timeout = number(&settings, "timeout_seconds")?;
                    if pr_number == 0
                        || pr_number > i64::MAX as u64
                        || model.len() > 255
                        || priority > 100
                        || !(1..=604800).contains(&timeout)
                    {
                        return Err(());
                    }
                    Some(Review {
                        number: pr_number,
                        model,
                        priority: priority as u32,
                        timeout: timeout as u32,
                    })
                }
                _ => return Err(()),
            };
            let temporal = match required.remove("temporal") {
                None => None,
                Some(Value::Object(settings)) => {
                    fields(&settings, &["address", "namespace", "run_id", "token_file"])?;
                    let address = string(&settings, "address")?.parse().map_err(|_| ())?;
                    let namespace = string(&settings, "namespace")?.to_owned();
                    crate::temporal::Client::new(address, &namespace, "validation-only")
                        .map_err(|_| ())?;
                    let run_id = string(&settings, "run_id")?.to_owned();
                    if run_id.len() > 255
                        || matches!(run_id.as_str(), "." | "..")
                        || !run_id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    {
                        return Err(());
                    }
                    let token_file = PathBuf::from(string(&settings, "token_file")?);
                    if !token_file.is_absolute() {
                        return Err(());
                    }
                    Some(Temporal {
                        address,
                        namespace,
                        run_id,
                        token_file,
                    })
                }
                _ => return Err(()),
            };
            let terminal_issue = match required.remove("terminal_issue") {
                None => None,
                Some(Value::Number(n)) => Some(
                    n.as_str()
                        .parse::<u64>()
                        .ok()
                        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
                        .ok_or(())?,
                ),
                _ => return Err(()),
            };
            let terminal_lifecycle = match required.remove("terminal_lifecycle") {
                None | Some(Value::Bool(false)) => false,
                Some(Value::Bool(true)) => true,
                _ => return Err(()),
            };
            fields(
                &required,
                &["tenant_id", "task_id", "repository", "remote_task_id"],
            )?;
            let tenant = string(row, "tenant_id")?.to_owned();
            let task = string(row, "task_id")?.to_owned();
            let repository = string(row, "repository")?.to_owned();
            let remote_task = number(row, "remote_task_id")?;
            super::client::Client::new(address, "validation-only", &repository, remote_task)
                .map_err(|_| ())?;
            if !local.insert((tenant.clone(), task.clone()))
                || !remote.insert((repository.clone(), remote_task))
            {
                return Err(());
            }
            bindings.push(Binding {
                tenant,
                task,
                repository,
                remote_task,
                terminal_lifecycle,
                terminal_issue,
                temporal,
                review,
            });
        }
        let mut owners=Vec::new();
        let mut owner_keys=std::collections::BTreeSet::new();
        for row in owner_rows {
            let Value::Object(row)=row else {return Err(())};
            fields(&row,&["tenant_id","workspace_id","repository","pr_number","worker","model"])?;
            let tenant=string(&row,"tenant_id")?.to_owned();
            let workspace=string(&row,"workspace_id")?.to_owned();
            let repository=string(&row,"repository")?.to_owned();
            let number=number(&row,"pr_number")?;
            let worker=string(&row,"worker")?.to_owned();
            let model=string(&row,"model")?.to_owned();
            super::client::Client::new(address,"validation-only",&repository,1).map_err(|_|())?;
            if number==0 || number>i64::MAX as u64 || worker.len()>255 || model.len()>255
                || !owner_keys.insert((repository.clone(),number))
                || bindings.iter().any(|b| b.repository==repository && b.review.as_ref().is_some_and(|r|r.number==number)) {return Err(())}
            owners.push(OwnerReview{tenant,workspace,repository,number,worker,model});
        }
        let mut repositories=Vec::new();
        let mut repository_keys=std::collections::BTreeSet::new();
        for row in repository_rows {
            let Value::Object(row)=row else {return Err(())};
            fields(&row,&["tenant_id","workspace_id","repository","worker","model"])?;
            let tenant=string(&row,"tenant_id")?.to_owned();
            let workspace=string(&row,"workspace_id")?.to_owned();
            let repository=string(&row,"repository")?.to_owned();
            let worker=string(&row,"worker")?.to_owned();
            let model=string(&row,"model")?.to_owned();
            super::client::Client::new(address,"validation-only",&repository,1).map_err(|_|())?;
            if worker.len()>255 || model.len()>255
                || !repository_keys.insert(repository.to_ascii_lowercase())
                || owners.iter().any(|o|o.repository.eq_ignore_ascii_case(&repository))
                || bindings.iter().any(|b|b.repository.eq_ignore_ascii_case(&repository) && b.review.is_some()) { return Err(()) }
            repositories.push(ReviewRepository{tenant,workspace,repository,worker,model});
        }
        let mut merges = Vec::new();
        let mut merge_keys = std::collections::BTreeSet::new();
        for row in merge_rows {
            let Value::Object(row) = row else { return Err(()) };
            fields(&row, &["tenant_id","workspace_id","repository","review_workspace_id","api_base","required_checks"])?;
            let tenant = string(&row,"tenant_id")?.to_owned();
            let workspace = string(&row,"workspace_id")?.to_owned();
            let repository = string(&row,"repository")?.to_owned();
            let review_workspace = match row.get("review_workspace_id") {
                Some(Value::Null) => None,
                Some(Value::String(_)) => Some(string(&row,"review_workspace_id")?.to_owned()),
                _ => return Err(()),
            };
            if matches!(workspace.as_str(), "global" | "__pending__")
                || review_workspace.as_deref().is_some_and(|w| matches!(w, "global" | "__pending__"))
                || !merge_keys.insert(repository.to_ascii_lowercase()) { return Err(()); }
            super::client::Client::new(address,"validation-only",&repository,1).map_err(|_|())?;
            let api_base = string(&row,"api_base")?.trim_end_matches('/').to_owned();
            let rest = api_base.strip_prefix("https://").or_else(||api_base.strip_prefix("http://")).ok_or(())?;
            if rest.is_empty() || rest.starts_with('/') || api_base.chars().any(|c|c.is_whitespace() || "?#@".contains(c)) { return Err(()); }
            let policies = Value::Object(Object::from([(repository.clone(),row.get("required_checks").ok_or(())?.clone())]));
            let required = super::merge_gate::required(&json::encode(&policies),&repository);
            if required.is_empty() { return Err(()); }
            // An explicit merge entry cannot bypass this file's native review policy.
            for (t,w,r) in owners.iter().map(|o|(&o.tenant,&o.workspace,&o.repository))
                .chain(repositories.iter().map(|r|(&r.tenant,&r.workspace,&r.repository))) {
                if r.eq_ignore_ascii_case(&repository) && (t!=&tenant || review_workspace.as_ref()!=Some(w)) { return Err(()); }
            }
            if bindings.iter().any(|b| b.repository.eq_ignore_ascii_case(&repository) && b.review.is_some()) { return Err(()); }
            merges.push(AutoMerge{tenant,workspace,repository,review_workspace,api_base,required});
        }
        Ok(Self {
            statuses,
            remediations,
            issues,
            address,
            forgejo_token,
            service_token,
            interval: Duration::from_secs(interval),
            bindings,
            owners,
            repositories,
            recovery_api_base,
            legacy_inbox_api_base,
            merges,
            task_jobs,
        })
    }
}
pub(crate) fn read(path: &Path, limit: u64) -> Result<String, ()> {
    if !path.is_absolute() {
        return Err(());
    }
    let file = File::open(path).map_err(|_| ())?;
    if !file.metadata().map_err(|_| ())?.is_file() {
        return Err(());
    }
    let mut value = String::new();
    file.take(limit + 1)
        .read_to_string(&mut value)
        .map_err(|_| ())?;
    if value.len() as u64 > limit {
        return Err(());
    }
    Ok(value)
}
fn fields(object: &Object, names: &[&str]) -> Result<(), ()> {
    if object.len() != names.len() || object.keys().any(|k| !names.contains(&k.as_str())) {
        Err(())
    } else {
        Ok(())
    }
}
fn string<'a>(object: &'a Object, key: &str) -> Result<&'a str, ()> {
    match object.get(key) {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 2048 && !s.chars().any(char::is_control) =>
        {
            Ok(s)
        }
        _ => Err(()),
    }
}
fn number(object: &Object, key: &str) -> Result<u64, ()> {
    match object.get(key) {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| ()),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const VALID: &str = r#"{"address":"127.0.0.1:3000","forgejo_token_file":"/run/forgejo-token","service_token_file":"/run/service-token","interval_seconds":20,"bindings":[{"tenant_id":"t","task_id":"task","repository":"owner/repo","remote_task_id":1}]}"#;
    #[test]
    fn owner_jobs_are_explicit_bounded_and_unique() {
        let source=r#"{"address":"127.0.0.1:3000","forgejo_token_file":"/run/f","service_token_file":"/run/s","interval_seconds":15,"bindings":[],"review_owners":[{"tenant_id":"t","workspace_id":"w","repository":"owner/repo","pr_number":9,"worker":"safe","model":"provider:model"}]}"#;
        let config=Config::parse(source).unwrap();
        assert_eq!(config.owners.len(),1);assert!(config.bindings.is_empty());
        assert!(Config::parse(&source.replace("\"pr_number\":9","\"pr_number\":0")).is_err());
        assert!(Config::parse(&source.replace("\"worker\":\"safe\"","\"typo\":\"safe\"")).is_err());
        let mut root=match json::parse(source).unwrap() {Value::Object(o)=>o,_=>panic!()};
        let Value::Array(mut rows)=root.remove("review_owners").unwrap() else {panic!()};
        rows.push(rows[0].clone());root.insert("review_owners".into(),Value::Array(rows));
        assert!(Config::parse(&json::encode(&Value::Object(root))).is_err());
    }
    #[test]
    fn strict_configuration_requires_unique_trusted_destinations() {
        let config = Config::parse(VALID).unwrap();
        assert_eq!(config.bindings.len(), 1);
        assert!(!config.bindings[0].terminal_lifecycle);
        assert_eq!(config.bindings[0].terminal_issue, None);
        assert!(config.bindings[0].temporal.is_none());
        assert!(config.bindings[0].review.is_none());
        let review=VALID.replace("\"remote_task_id\":1",r#""remote_task_id":1,"review":{"number":9,"model":"provider:model","priority":7,"timeout_seconds":3600}"#);
        assert!(Config::parse(&review).unwrap().bindings[0].review.is_some());
        assert!(Config::parse(&review.replace("\"number\":9", "\"number\":0")).is_err());

        let temporal = VALID.replace("\"remote_task_id\":1", r#""remote_task_id":1,"temporal":{"address":"127.0.0.1:8233","namespace":"default","run_id":"run-1","token_file":"/run/temporal-token"}"#);
        assert!(
            Config::parse(&temporal).unwrap().bindings[0]
                .temporal
                .is_some()
        );
        assert!(Config::parse(&temporal.replace("/run/temporal-token", "relative")).is_err());
        assert!(Config::parse(&temporal.replace("127.0.0.1:8233", "192.0.2.1:8233")).is_err());

        let issue = VALID.replace(
            "\"remote_task_id\":1",
            "\"remote_task_id\":1,\"terminal_issue\":9",
        );
        assert_eq!(
            Config::parse(&issue).unwrap().bindings[0].terminal_issue,
            Some(9)
        );
        assert!(
            Config::parse(&issue.replace("\"terminal_issue\":9", "\"terminal_issue\":0")).is_err()
        );
        let enabled = VALID.replace(
            "\"remote_task_id\":1",
            "\"remote_task_id\":1,\"terminal_lifecycle\":true",
        );
        assert!(Config::parse(&enabled).unwrap().bindings[0].terminal_lifecycle);
        assert!(Config::parse(&enabled.replace("true", "\"true\"")).is_err());
        assert_eq!(config.interval, Duration::from_secs(20));
        for invalid in [
            VALID.replace("127.0.0.1", "192.0.2.1"),
            VALID.replace("/run/service-token", "relative"),
            VALID.replace("\"interval_seconds\":20", "\"interval_seconds\":0"),
            VALID.replace("owner/repo", "owner/../repo"),
            VALID.replace("\"remote_task_id\":1", "\"remote_task_id\":0"),
            VALID.replace("\"address\"", "\"typo\""),
        ] {
            assert!(Config::parse(&invalid).is_err());
        }
        let duplicate=VALID.replace("}]}","},{\"tenant_id\":\"t\",\"task_id\":\"other\",\"repository\":\"owner/repo\",\"remote_task_id\":1}]}");
        assert!(Config::parse(&duplicate).is_err());
    }
}

#[cfg(test)]
mod enrollment_tests {
    use super::*;
    const VALID:&str=r#"{"address":"127.0.0.1:3000","forgejo_token_file":"/run/f","service_token_file":"/run/s","interval_seconds":1,"bindings":[],"review_repositories":[{"tenant_id":"t","workspace_id":"w","repository":"owner/repo","worker":"safe","model":"provider:model"}]}"#;
    #[test]
    fn repository_jobs_are_explicit_and_cannot_overlap() {
        assert_eq!(Config::parse(VALID).unwrap().repositories.len(),1);
        for invalid in [
            VALID.replace("owner/repo","../repo"),
            VALID.replace("\"worker\":\"safe\"","\"worker\":\"\""),
            VALID.replace("\"bindings\":[]","\"bindings\":[],\"review_owners\":[{\"tenant_id\":\"t\",\"workspace_id\":\"w\",\"repository\":\"owner/repo\",\"pr_number\":9,\"worker\":\"safe\",\"model\":\"provider:model\"}]"),
        ] {assert!(Config::parse(&invalid).is_err());}
        let Value::Object(mut root)=json::parse(VALID).unwrap() else {panic!()};
        let Some(Value::Array(mut rows))=root.remove("review_repositories") else {panic!()};
        rows.push(rows[0].clone());root.insert("review_repositories".into(),Value::Array(rows));
        assert!(Config::parse(&json::encode(&Value::Object(root))).is_err());
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    #[test]
    fn recovery_requires_an_explicit_operator_api_base() {
        let base=r#"{"address":"127.0.0.1:3000","forgejo_token_file":"/run/f","service_token_file":"/run/s","interval_seconds":1,"bindings":[],"review_owners":[{"tenant_id":"t","workspace_id":"w","repository":"owner/repo","pr_number":9,"worker":"safe","model":"provider:model"}]}"#;
        assert!(Config::parse(base).unwrap().recovery_api_base.is_none());
        let configured=base.replacen('{',"{\"recovery_api_base\":\"https://forgejo.example/\",",1);
        assert_eq!(Config::parse(&configured).unwrap().recovery_api_base.as_deref(),Some("https://forgejo.example"));
        for bad in ["", "ftp://forgejo.example", "https://", "https:///missing", "https://user@host", "https://host/#fragment", "https://host/?query", "https://bad host"] {
            assert!(Config::parse(&configured.replace("https://forgejo.example/",bad)).is_err(),"{bad}");
        }
    }
}


#[cfg(test)]
mod merge_tests {
    use super::*;
    const VALID: &str = r#"{"address":"127.0.0.1:3000","forgejo_token_file":"/run/f","service_token_file":"/run/s","interval_seconds":1,"bindings":[],"auto_merge":[{"tenant_id":"t","workspace_id":"writer","repository":"owner/repo","review_workspace_id":null,"api_base":"https://forgejo.example/api/v1","required_checks":["CI"]}]}"#;
    #[test]
    fn merges_require_explicit_scoped_policy() {
        let config=Config::parse(VALID).unwrap();
        assert_eq!(config.merges.len(),1);
        assert_eq!(config.merges[0].required,vec!["CI"]);
        for bad in [
            VALID.replace(r#""required_checks":["CI"]"#,r#""required_checks":[]"#),
            VALID.replace(r#""review_workspace_id":null,"#,""),
            VALID.replace(r#""workspace_id":"writer""#,r#""workspace_id":"global""#),
            VALID.replace("https://forgejo.example/api/v1","https://user@host"),
            VALID.replace("owner/repo","owner/../repo"),
        ] { assert!(Config::parse(&bad).is_err()); }
        let review=r#""review_repositories":[{"tenant_id":"t","workspace_id":"review","repository":"owner/repo","worker":"worker","model":"model"}],"#;
        let configured=VALID.replacen(r#""auto_merge":"#,&format!("{review}\"auto_merge\":"),1);
        assert!(Config::parse(&configured).is_err());
        assert!(Config::parse(&configured.replace(r#""review_workspace_id":null"#,r#""review_workspace_id":"review""#)).is_ok());
        let Value::Object(mut root)=json::parse(VALID).unwrap() else {panic!()};
        let Some(Value::Array(mut rows))=root.remove("auto_merge") else {panic!()};
        rows.push(rows[0].clone());root.insert("auto_merge".into(),Value::Array(rows));
        assert!(Config::parse(&json::encode(&Value::Object(root))).is_err());
    }
}

#[cfg(test)]
mod task_job_tests {
    use super::*;
    const CONFIG:&str=r#"{"address":"127.0.0.1:3000","forgejo_token_file":"/run/forgejo","service_token_file":"/run/service","interval_seconds":1,"bindings":[],"task_jobs":[{"tenant_id":"t","workspace_id":"w","repository":"org/repo","address":"127.0.0.1:3001","namespace":"jobs","template":"worker","token_file":"/run/kube","coding_limit":2,"readonly_limit":4,"retained_limit":16,"ttl_seconds":900}]}"#;
    #[test]
    fn scheduler_configuration_is_scoped_and_bounded(){
        let config=Config::parse(CONFIG).unwrap();
        assert_eq!(config.task_jobs.len(),1);
        assert_eq!(config.task_jobs[0].limits.coding,2);
        for (old,new) in [("127.0.0.1:3001","192.168.1.1:3001"),("/run/kube","relative"),("\"coding_limit\":2","\"coding_limit\":0"),("\"workspace_id\":\"w\"","\"workspace_id\":\"global\""),("\"template\":\"worker\"","\"template\":\"../worker\""),("\"ttl_seconds\":900","\"ttl_seconds\":2147483648")] {
            assert!(Config::parse(&CONFIG.replace(old,new)).is_err(),"{new}");
        }
        let Value::Object(mut root)=json::parse(CONFIG).unwrap() else{panic!()};
        let Some(Value::Array(mut jobs))=root.remove("task_jobs") else{panic!()};
        jobs.push(jobs[0].clone());root.insert("task_jobs".into(),Value::Array(jobs));
        assert!(Config::parse(&json::encode(&Value::Object(root))).is_err());
    }
}

#[cfg(test)]
mod issue_tests {
    use super::*;
    const SOURCE: &str = r#"{"address":"127.0.0.1:3000","forgejo_token_file":"/run/f","service_token_file":"/run/s","interval_seconds":1,"bindings":[],"issue_repositories":[{"tenant_id":"t","workspace_id":"w","repository":"owner/repo","worker":"agent","model":"provider:model","clone_url":"https://forgejo.example/owner/repo.git"}]}"#;
    #[test]
    fn issue_consumers_require_explicit_bounded_unique_routing() {
        let config=Config::parse(SOURCE).unwrap();
        assert_eq!(config.issues.len(),1);
        assert_eq!(config.issues[0].clone_url,"https://forgejo.example/owner/repo.git");
        assert!(config.bindings.is_empty());
        for invalid in [
            SOURCE.replace("https://forgejo.example/owner/repo.git","https://forgejo.example/other/repo.git"),
            SOURCE.replace("https://forgejo.example","http://forgejo.example"),
            SOURCE.replace("127.0.0.1","192.0.2.1"),
            SOURCE.replace("\"workspace_id\":\"w\"","\"workspace_id\":\"global\""),
            SOURCE.replace("\"worker\":\"agent\"","\"worker\":\"\""),
        ] { assert!(Config::parse(&invalid).is_err()); }
        let Value::Object(mut root)=json::parse(SOURCE).unwrap() else {panic!()};
        let Some(Value::Array(mut rows))=root.remove("issue_repositories") else {panic!()};
        rows.push(rows[0].clone());
        root.insert("issue_repositories".into(),Value::Array(rows));
        assert!(Config::parse(&json::encode(&Value::Object(root))).is_err());
    }
}

#[cfg(test)]
mod remediation_tests {
    use super::*;
    const SOURCE:&str=r#"{"address":"127.0.0.1:3000","forgejo_token_file":"/run/f","service_token_file":"/run/s","interval_seconds":5,"bindings":[],"remediation_repositories":[{"tenant_id":"tenant","workspace_id":"workspace","repository":"owner/repo","worker":"author","model":"provider:model","provenance_key_id":"key","provenance_secret_file":"/run/provenance"}]}"#;
    #[test]
    fn remediation_only_configuration_is_explicit_and_bounded() {
        let config=Config::parse(SOURCE).unwrap();assert_eq!(config.remediations.len(),1);
        let job=&config.remediations[0];assert_eq!(job.tenant,"tenant");assert_eq!(job.worker,"author");assert_eq!(job.key_id,"key");assert_eq!(job.secret_file,PathBuf::from("/run/provenance"));
        for (old,new) in [("/run/provenance","relative"),("workspace\"","global\""),("owner/repo","owner/../repo"),("provenance_key_id","unknown_field")] {
            assert!(Config::parse(&SOURCE.replace(old,new)).is_err());
        }
        let Value::Object(mut root)=json::parse(SOURCE).unwrap() else {panic!()};
        let Some(Value::Array(mut jobs))=root.remove("remediation_repositories") else {panic!()};
        jobs.push(jobs[0].clone());root.insert("remediation_repositories".into(),Value::Array(jobs));
        assert!(Config::parse(&json::encode(&Value::Object(root))).is_err());
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;
    const SOURCE:&str=r#"{"address":"127.0.0.1:3000","forgejo_token_file":"/run/f","service_token_file":"/run/s","interval_seconds":5,"bindings":[],"status_repositories":[{"tenant_id":"t","workspace_id":"w","repository":"owner/repo","worker":"agent","model":"provider:model","clone_url":"https://forge.example/owner/repo.git"}]}"#;
    #[test]
    fn status_repairs_require_explicit_valid_enrollment() {
        let c=Config::parse(SOURCE).unwrap();
        assert_eq!(c.statuses.len(),1);assert!(c.issues.is_empty());
        assert!(Config::parse(&SOURCE.replace("status_repositories","issue_repositories")).unwrap().statuses.is_empty());
        for invalid in [SOURCE.replace("https://forge.example/owner/repo.git","https://forge.example/other/repo.git"),SOURCE.replace("\"workspace_id\":\"w\"","\"workspace_id\":\"global\""),SOURCE.replace("\"worker\":\"agent\"","\"worker\":\"agent\",\"enabled\":true")] {
            assert!(Config::parse(&invalid).is_err());
        }
        let Value::Object(mut root)=json::parse(SOURCE).unwrap() else {panic!()};
        let Some(Value::Array(mut rows))=root.remove("status_repositories") else {panic!()};
        rows.push(rows[0].clone());root.insert("status_repositories".into(),Value::Array(rows));
        assert!(Config::parse(&json::encode(&Value::Object(root))).is_err());
    }
}

#[cfg(test)]
mod legacy_inbox_tests {
    use super::*;
    #[test]
    fn legacy_inbox_transfer_has_a_separate_explicit_source() {
        let base=r#"{"address":"127.0.0.1:3000","forgejo_token_file":"/run/f","service_token_file":"/run/s","interval_seconds":1,"bindings":[],"review_owners":[{"tenant_id":"t","workspace_id":"w","repository":"owner/repo","pr_number":9,"worker":"safe","model":"provider:model"}]}"#;
        assert!(Config::parse(base).unwrap().legacy_inbox_api_base.is_none());
        let configured=base.replacen('{',"{\"legacy_inbox_api_base\":\"https://forgejo.example/api/v1/\",",1);
        let parsed=Config::parse(&configured).unwrap();
        assert_eq!(parsed.legacy_inbox_api_base.as_deref(),Some("https://forgejo.example/api/v1"));
        assert!(parsed.recovery_api_base.is_none());
        for bad in ["", "ftp://forgejo.example", "https://", "https:///missing", "https://user@host", "https://host/#fragment", "https://host/?query", "https://bad host"] {
            assert!(Config::parse(&configured.replace("https://forgejo.example/api/v1/",bad)).is_err(),"{bad}");
        }
    }
}
