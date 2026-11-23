//! Rudder incident planning. The caller must authorize the repository binding;
//! this module neither grants access nor performs GitHub writes.
use super::{check_redaction as clean, checkout};
use crate::{
    json::{Object, Value},
    timestamp::{ProtoTimestamp, Timestamp},
};
use std::collections::BTreeSet;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Limit,
}
#[derive(Debug)]
pub struct Incident {
    repository: String,
    installation: u64,
    fingerprint: String,
    severity: String,
    namespace: String,
    release: Option<String>,
    workload: Option<String>,
    pod: Option<String>,
    container: Option<String>,
    reason: Option<String>,
    message: String,
    excerpt: Option<String>,
    labels: Vec<String>,
    auto_create: bool,
    update_existing: bool,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Draft,
    Comment { number: u64 },
    Create,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub action: Action,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub existing_issue_url: Option<String>,
}
fn optional(o: &Object, key: &str, limit: usize) -> Result<Option<String>, Error> {
    match o.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= limit && !s.contains('\0') => Ok(Some(s.clone())),
        _ => Err(Error::Invalid),
    }
}
fn required(o: &Object, key: &str, limit: usize) -> Result<String, Error> {
    optional(o, key, limit)?
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::Invalid)
}
fn boolean(o: &Object, key: &str, default: bool) -> Result<bool, Error> {
    match o.get(key) {
        None => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        _ => Err(Error::Invalid),
    }
}
fn positive(o: &Object, key: &str) -> Result<u64, Error> {
    match o.get(key) {
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
fn display(s: &str, limit: usize) -> Result<String, Error> {
    clean::markdown(s, limit)
        .map(|s| clean::truncate(&s.replace('`', "&#96;"), limit))
        .map_err(|_| Error::Limit)
}
impl Incident {
    pub fn parse(o: &Object) -> Result<Self, Error> {
        let repository = required(o, "repo", 511)?;
        checkout::repository(&repository).map_err(|_| Error::Invalid)?;
        let fingerprint = required(o, "fingerprint", 256)?;
        if !fingerprint
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
        {
            return Err(Error::Invalid);
        }
        let labels = match o.get("labels") {
            None => vec![],
            Some(Value::Array(a)) if a.len() <= 100 => a
                .iter()
                .map(|v| match v {
                    Value::String(s)
                        if !s.is_empty() && s.len() <= 50 && !s.chars().any(char::is_control) =>
                    {
                        Ok(s.clone())
                    }
                    _ => Err(Error::Invalid),
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => return Err(Error::Invalid),
        };
        let empty = Object::new();
        let policy = match o.get("policy") {
            None => &empty,
            Some(Value::Object(p)) => p,
            _ => return Err(Error::Invalid),
        };
        Ok(Self {
            repository,
            installation: positive(o, "installation_id")?,
            fingerprint,
            severity: match o.get("severity") {
                None => "error".into(),
                _ => required(o, "severity", 64)?,
            },
            namespace: required(o, "namespace", 253)?,
            release: optional(o, "release", 253)?,
            workload: optional(o, "workload", 253)?,
            pod: optional(o, "pod", 253)?,
            container: optional(o, "container", 253)?,
            reason: optional(o, "reason", 1024)?,
            message: required(o, "message", 65536)?,
            excerpt: optional(o, "log_excerpt", 65536)?,
            labels,
            auto_create: boolean(policy, "auto_create", false)?,
            update_existing: boolean(policy, "update_existing", true)?,
        })
    }
    pub fn repository(&self) -> &str {
        &self.repository
    }
    pub fn installation(&self) -> u64 {
        self.installation
    }
    pub fn search_query(&self) -> String {
        format!(
            "repo:{} is:issue is:open \"rudder-log-fingerprint: {}\"",
            self.repository, self.fingerprint
        )
    }
    fn marker(&self) -> String {
        format!("<!-- rudder-log-fingerprint: {} -->", self.fingerprint)
    }
    /// Search is approximate: only accept an exact marker in an open issue in
    /// the bound repository. A partial search result cannot prove absence.
    pub fn plan(&self, search: &Object, now: &Timestamp) -> Result<Plan, Error> {
        if boolean(search, "incomplete_results", false)? {
            return Err(Error::Invalid);
        }
        let items = match search.get("items") {
            Some(Value::Array(a)) if a.len() <= 100 => a,
            _ => return Err(Error::Invalid),
        };
        let total = match search.get("total_count") {
            Some(Value::Number(n)) => n.as_str().parse::<usize>().map_err(|_| Error::Invalid)?,
            _ => return Err(Error::Invalid),
        };
        if total != items.len() {
            return Err(Error::Invalid);
        }
        let mut existing = None;
        for item in items {
            let Value::Object(o) = item else {
                return Err(Error::Invalid);
            };
            if o.contains_key("pull_request") {
                continue;
            }
            if required(o, "state", 20)? != "open" {
                continue;
            }
            if required(o, "repository_url", 1024)?
                != format!("https://api.github.com/repos/{}", self.repository)
            {
                continue;
            }
            let body = optional(o, "body", 1_048_576)?.unwrap_or_default();
            if !body.lines().any(|line| line.trim() == self.marker()) {
                continue;
            }
            let number = positive(o, "number")?;
            let url = format!("https://github.com/{}/issues/{number}", self.repository);
            if required(o, "html_url", 1024)? != url {
                return Err(Error::Invalid);
            }
            if existing.is_some() {
                return Err(Error::Invalid);
            }
            existing = Some((number, url));
        }
        let title = clean::truncate(
            &clean::redact(&format!(
                "[{}] {}: {}",
                self.severity.to_uppercase(),
                self.release
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .or(self.workload.as_deref().filter(|s| !s.is_empty()))
                    .unwrap_or(&self.namespace),
                self.reason
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.severity)
            ))
            .map_err(|_| Error::Limit)?
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>(),
            240,
        );
        let mut body = format!(
            "## Rudder Kubernetes runtime incident\n\n{}\n\n## Scope\n\n",
            display(&self.message, 16000)?
        );
        for (key, value) in [
            ("Namespace", Some(self.namespace.as_str())),
            ("Release", self.release.as_deref()),
            ("Workload", self.workload.as_deref()),
            ("Pod", self.pod.as_deref()),
            ("Container", self.container.as_deref()),
            ("Severity", Some(self.severity.as_str())),
            ("Reason", self.reason.as_deref()),
        ] {
            body.push_str(&format!(
                "- {key}: `{}`\n",
                display(value.filter(|s| !s.is_empty()).unwrap_or("unknown"), 2048)?
                    .replace(['\r', '\n'], " ")
            ));
        }
        body.push_str(&format!("- Labels: `{}`\n- Reported at: `{}`\n\n## Evidence\n\n<pre>{}</pre>\n\n## Dedupe fingerprint\n\n`rudder-log-fingerprint: {}`\n\n{}\n",
            display(&if self.labels.is_empty(){"none".into()}else{self.labels.join(", ")},6000)?,
            ProtoTimestamp::from_stored(now).map_err(|_|Error::Invalid)?.as_str(),
            display(self.excerpt.as_deref().filter(|s|!s.is_empty()).unwrap_or(&self.message).trim(),12000)?,self.fingerprint,self.marker()));
        if body.len() > 65000 {
            return Err(Error::Limit);
        }
        let action = match &existing {
            Some((number, _)) if self.update_existing => Action::Comment { number: *number },
            _ if self.auto_create => Action::Create,
            _ => Action::Draft,
        };
        let labels: Vec<String> = self
            .labels
            .iter()
            .cloned()
            .chain(["rudder".into(), "k8s-log-error".into()])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if labels.len() > 100 {
            return Err(Error::Limit);
        }
        Ok(Plan {
            action,
            title,
            body,
            labels,
            existing_issue_url: existing.map(|(_, url)| url),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn object(s: &str) -> Object {
        let Value::Object(o) = crate::json::parse(s).unwrap() else {
            panic!()
        };
        o
    }
    fn input() -> Object {
        object(
            r#"{"repo":"owner/repo","installation_id":7,"fingerprint":"sha256:abc","namespace":"prod","message":"Crash token=hidden-secret","log_excerpt":"</pre>``` token=hidden-secret","labels":["z","rudder","z"]}"#,
        )
    }
    fn search() -> Object {
        object(r#"{"total_count":0,"incomplete_results":false,"items":[]}"#)
    }
    fn existing() -> Object {
        object(
            r#"{"total_count":1,"items":[{"state":"open","repository_url":"https://api.github.com/repos/owner/repo","html_url":"https://github.com/owner/repo/issues/42","number":42,"body":"<!-- rudder-log-fingerprint: sha256:abc -->"}]}"#,
        )
    }
    fn now() -> Timestamp {
        Timestamp::from_epoch_seconds(1000.0).unwrap()
    }
    #[test]
    fn escaped_content_and_title_fit_publication_limits() {
        let mut o = input();
        o.insert(
            "release".into(),
            Value::String("prod\tworker\nservice".into()),
        );
        o.insert("message".into(), Value::String("`".repeat(65536)));
        o.insert("log_excerpt".into(), Value::String("`".repeat(65536)));
        let plan = Incident::parse(&o)
            .unwrap()
            .plan(&search(), &now())
            .unwrap();
        assert!(!plan.title.chars().any(char::is_control));
        assert!(plan.body.len() <= 60_000);
        assert!(
            super::super::issue_create::Issue {
                title: &plan.title,
                body: &plan.body,
                labels: &plan.labels
            }
            .payload()
            .is_ok()
        );
    }
    #[test]
    fn counts_standard_labels_in_final_label_limit() {
        let mut o = input();
        o.insert(
            "labels".into(),
            Value::Array(
                (0..98)
                    .map(|n| Value::String(format!("label-{n}")))
                    .collect(),
            ),
        );
        assert_eq!(
            Incident::parse(&o)
                .unwrap()
                .plan(&search(), &now())
                .unwrap()
                .labels
                .len(),
            100
        );
        o.insert(
            "labels".into(),
            Value::Array(
                (0..99)
                    .map(|n| Value::String(format!("label-{n}")))
                    .collect(),
            ),
        );
        assert_eq!(
            Incident::parse(&o).unwrap().plan(&search(), &now()),
            Err(Error::Limit)
        );
        o.insert(
            "labels".into(),
            Value::Array(vec![Value::String("rudder".into()); 100]),
        );
        assert_eq!(
            Incident::parse(&o)
                .unwrap()
                .plan(&search(), &now())
                .unwrap()
                .labels
                .len(),
            2
        );
    }
    #[test]
    fn defaults_to_draft_and_redacts_rendered_evidence() {
        let incident = Incident::parse(&input()).unwrap();
        assert_eq!(incident.installation(), 7);
        assert_eq!(incident.repository(), "owner/repo");
        assert_eq!(
            incident.search_query(),
            "repo:owner/repo is:issue is:open \"rudder-log-fingerprint: sha256:abc\""
        );
        let p = incident.plan(&search(), &now()).unwrap();
        assert_eq!(p.action, Action::Draft);
        assert_eq!(p.title, "[ERROR] prod: error");
        assert_eq!(p.labels, vec!["k8s-log-error", "rudder", "z"]);
        assert!(!p.body.contains("hidden-secret"));
        assert!(p.body.contains("&lt;/pre&gt;"));
        assert!(p.body.contains("1970-01-01T00:16:40Z"));
        assert!(
            p.body
                .contains("<!-- rudder-log-fingerprint: sha256:abc -->")
        );
    }
    #[test]
    fn policy_preserves_create_update_and_draft_decisions() {
        for (create, update, found, expected) in [
            (false, true, true, Action::Comment { number: 42 }),
            (true, true, true, Action::Comment { number: 42 }),
            (true, true, false, Action::Create),
            (false, false, true, Action::Draft),
            (true, false, true, Action::Create),
        ] {
            let mut i = input();
            i.insert(
                "policy".into(),
                Value::Object(object(&format!(
                    r#"{{"auto_create":{create},"update_existing":{update}}}"#
                ))),
            );
            let p = Incident::parse(&i)
                .unwrap()
                .plan(&if found { existing() } else { search() }, &now())
                .unwrap();
            assert_eq!(p.action, expected);
            assert_eq!(p.existing_issue_url.is_some(), found);
        }
    }
    #[test]
    fn rejects_search_injection_bad_types_and_unbounded_input() {
        for (key, value) in [
            ("repo", Value::String("owner/repo?x".into())),
            ("fingerprint", Value::String("x\" repo:other/repo".into())),
            ("installation_id", Value::from(0u64)),
            ("message", Value::String("x".repeat(65537))),
            ("policy", Value::Null),
            ("labels", Value::Array(vec![Value::Bool(true)])),
        ] {
            let mut o = input();
            o.insert(key.into(), value);
            assert!(Incident::parse(&o).is_err(), "{key}");
        }
    }
    #[test]
    fn approximate_search_cannot_redirect_or_create_on_partial_results() {
        let i = Incident::parse(&input()).unwrap();
        for (key, value) in [
            ("incomplete_results", Value::Bool(true)),
            ("total_count", Value::from(2u64)),
        ] {
            let mut s = existing();
            s.insert(key.into(), value);
            assert!(i.plan(&s, &now()).is_err());
        }
        for (key, value) in [
            ("repository_url", "https://api.github.com/repos/other/repo"),
            ("body", "<!-- rudder-log-fingerprint: sha256:abcd -->"),
            ("state", "closed"),
        ] {
            let mut s = existing();
            let Some(Value::Array(mut a)) = s.remove("items") else {
                panic!()
            };
            let Value::Object(ref mut item) = a[0] else {
                panic!()
            };
            item.insert(key.into(), Value::String(value.into()));
            s.insert("items".into(), Value::Array(a));
            assert_eq!(i.plan(&s, &now()).unwrap().action, Action::Draft);
        }
        let mut s = existing();
        let Some(Value::Array(mut a)) = s.remove("items") else {
            panic!()
        };
        a.push(a[0].clone());
        s.insert("items".into(), Value::Array(a));
        s.insert("total_count".into(), Value::from(2u64));
        assert!(i.plan(&s, &now()).is_err());
    }
}
