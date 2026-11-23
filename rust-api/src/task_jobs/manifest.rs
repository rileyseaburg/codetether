//! Render an operator-owned template for one admitted task. This function does
//! not authorize a launch or contact Kubernetes.
use super::{Error, object, text};
use crate::json::{Object, Value};
use std::collections::BTreeSet;
pub struct Options<'a> {
    pub allowed_nodes: &'a [String],
    pub excluded_nodes: &'a [String],
    /// Already verified repository/head bootstrap environment.
    pub bootstrap: &'a [Value],
}
fn take(o: &mut Object, key: &str) -> Result<Object, Error> {
    match o.remove(key) {
        Some(Value::Object(v)) => Ok(v),
        _ => Err(Error::Invalid),
    }
}
fn array(o: &mut Object, key: &str) -> Result<Vec<Value>, Error> {
    match o.remove(key) {
        Some(Value::Array(v)) => Ok(v),
        None => Ok(vec![]),
        _ => Err(Error::Invalid),
    }
}
fn map(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Object(entries.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
fn string(s: impl Into<String>) -> Value {
    Value::String(s.into())
}
fn environment(env: &mut Vec<Value>, extra: impl IntoIterator<Item = Value>) -> Result<(), Error> {
    let mut names = BTreeSet::new();
    for value in env.iter() {
        let Value::Object(row) = value else {
            return Err(Error::Invalid);
        };
        if !names.insert(text(row, "name").ok_or(Error::Invalid)?.to_owned()) {
            return Err(Error::Invalid);
        }
    }
    for value in extra {
        let Value::Object(row) = &value else {
            return Err(Error::Invalid);
        };
        if !names.insert(text(row, "name").ok_or(Error::Invalid)?.to_owned()) {
            return Err(Error::Binding);
        }
        env.push(value);
    }
    Ok(())
}
fn env(key: &str, value: impl Into<String>) -> Value {
    map([("name", string(key)), ("value", string(value))])
}
pub fn build(task: &Object, template: &Object, options: &Options<'_>) -> Result<Object, Error> {
    let metadata = object(task, "metadata")?;
    let id = text(task, "id")
        .filter(|s| !s.is_empty() && s.len() <= 1024)
        .ok_or(Error::Invalid)?;
    let workspace = text(metadata, "job_workspace_id").ok_or(Error::Invalid)?;
    if workspace.is_empty()
        || workspace.len() > 128
        || !workspace
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return Err(Error::Invalid);
    }
    let name = text(metadata, "job_name").ok_or(Error::Invalid)?;
    if !name.starts_with("ct-task-")
        || name.len() != 40
        || !name[8..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(Error::Binding);
    }
    if metadata.get("job_execution") != Some(&Value::Bool(true))
        || text(metadata, "target_agent_name") != Some(name)
    {
        return Err(Error::Binding);
    }
    let readonly = match metadata.get("job_readonly") {
        Some(Value::Bool(v)) => *v,
        _ => return Err(Error::Invalid),
    };
    if readonly
        != (text(metadata, "workflow_stage") == Some("review_chunk")
            && text(metadata, "agent_type") == Some("plan"))
    {
        return Err(Error::Binding);
    }
    let timeout = match metadata.get("job_timeout") {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Invalid)?,
        _ => return Err(Error::Invalid),
    };
    if !(1..=7200).contains(&timeout) {
        return Err(Error::Invalid);
    }
    let Some(Value::Array(caps)) = metadata.get("required_capabilities") else {
        return Err(Error::Invalid);
    };
    let caps = caps
        .iter()
        .map(|v| match v {
            Value::String(s)
                if !s.is_empty() && !s.contains(',') && !s.chars().any(char::is_control) =>
            {
                Ok(s.as_str())
            }
            _ => Err(Error::Invalid),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !caps.contains(&"task-job") {
        return Err(Error::Binding);
    }
    if text(template, "apiVersion") != Some("batch/v1") || text(template, "kind") != Some("Job") {
        return Err(Error::Invalid);
    }
    let mut job = template.clone();
    let mut spec = take(&mut job, "spec")?;
    let mut pod = take(&mut spec, "template")?;
    let mut pod_spec = take(&mut pod, "spec")?;
    let mut containers = array(&mut pod_spec, "containers")?;
    if containers.is_empty() {
        return Err(Error::Invalid);
    }
    let Value::Object(mut worker) = containers.remove(0) else {
        return Err(Error::Invalid);
    };
    let labels = map([
        ("codetether.io/task-job", string("true")),
        (
            "codetether.io/job-class",
            string(if readonly { "readonly" } else { "coding" }),
        ),
    ]);
    job.insert(
        "metadata".into(),
        map([
            ("name", string(name)),
            ("labels", labels.clone()),
            (
                "annotations",
                map([
                    ("codetether.io/task-id", string(id)),
                    ("codetether.io/workspace-id", string(workspace)),
                ]),
            ),
        ]),
    );
    pod.insert("metadata".into(), map([("labels", labels)]));
    pod_spec.insert("restartPolicy".into(), string("Never"));
    spec.insert("backoffLimit".into(), 0_u64.into());
    spec.insert("activeDeadlineSeconds".into(), (timeout + 300).into());
    let mut volumes = array(&mut pod_spec, "volumes")?;
    let mut volume_names = BTreeSet::new();
    for value in &mut volumes {
        let Value::Object(volume) = value else {
            return Err(Error::Invalid);
        };
        let n = text(volume, "name").ok_or(Error::Invalid)?.to_owned();
        if n == "workspace" || !volume_names.insert(n.clone()) {
            return Err(Error::Binding);
        }
        if readonly && n == "home" {
            volume.insert("emptyDir".into(), map([("sizeLimit", string("2Gi"))]));
        }
    }
    volumes.push(map([
        ("name", string("workspace")),
        (
            "emptyDir",
            map([("sizeLimit", string(if readonly { "2Gi" } else { "10Gi" }))]),
        ),
    ]));
    pod_spec.insert("volumes".into(), Value::Array(volumes));
    if readonly {
        worker.insert(
            "resources".into(),
            map([
                (
                    "requests",
                    map([
                        ("cpu", string("250m")),
                        ("memory", string("512Mi")),
                        ("ephemeral-storage", string("1Gi")),
                    ]),
                ),
                (
                    "limits",
                    map([
                        ("cpu", string("2")),
                        ("memory", string("2Gi")),
                        ("ephemeral-storage", string("4Gi")),
                    ]),
                ),
            ]),
        );
    }
    let mut worker_env = array(&mut worker, "env")?;
    let minimum = if readonly {
        128 * 1024_u64.pow(2)
    } else if text(metadata, "agent_type") == Some("clone_repo") {
        10 * 1024_u64.pow(3)
    } else {
        4 * 1024_u64.pow(3)
    };
    environment(
        &mut worker_env,
        [
            env("JOB_TASK_ID", id),
            env("JOB_WORKER_NAME", name),
            env("JOB_READ_ONLY", if readonly { "true" } else { "false" }),
            env(
                "JOB_WORKSPACE_PATH",
                format!("/var/lib/codetether/repos/{workspace}"),
            ),
            env("JOB_DEADLINE_SECONDS", (timeout + 240).to_string()),
            env("JOB_MIN_FREE_BYTES", minimum.to_string()),
            env("CODETETHER_WORKER_CAPABILITIES", caps.join(",")),
        ],
    )?;
    worker.insert("env".into(), Value::Array(worker_env.clone()));
    let mut init = array(&mut pod_spec, "initContainers")?;
    let mut init_names = BTreeSet::new();
    for value in &init {
        let Value::Object(row) = value else {
            return Err(Error::Invalid);
        };
        let n = text(row, "name").ok_or(Error::Invalid)?;
        if n == "workspace-prepare" || !init_names.insert(n) {
            return Err(Error::Binding);
        }
    }
    if !readonly && text(metadata, "agent_type") != Some("clone_repo") {
        if options.bootstrap.is_empty() {
            return Err(Error::Binding);
        }
        let mut bootstrap_names = BTreeSet::new();
        for value in options.bootstrap {
            let Value::Object(row) = value else {
                return Err(Error::Invalid);
            };
            let name = text(row, "name").ok_or(Error::Invalid)?;
            if ![
                "JOB_WORKSPACE_ID",
                "JOB_GIT_URL",
                "JOB_GIT_BRANCH",
                "JOB_TARGET_BRANCH",
                "JOB_EXPECTED_HEAD",
                "JOB_BASE_BRANCH",
            ]
            .contains(&name)
                || !bootstrap_names.insert(name)
                || text(row, "value").is_none()
                || (name == "JOB_WORKSPACE_ID" && text(row, "value") != Some(workspace))
            {
                return Err(Error::Binding);
            }
        }
        if bootstrap_names.len() != 6 {
            return Err(Error::Binding);
        }
        let mut bootstrap = worker.clone();
        bootstrap.insert("name".into(), string("workspace-prepare"));
        bootstrap.insert(
            "command".into(),
            Value::Array(vec![string("/usr/local/bin/codetether-job-bootstrap")]),
        );
        bootstrap.remove("args");
        environment(&mut worker_env, options.bootstrap.iter().cloned())?;
        bootstrap.insert("env".into(), Value::Array(worker_env));
        // SPIRE's restartable init container must remain before preparation.
        init.push(Value::Object(bootstrap));
    }
    if !init.is_empty() {
        pod_spec.insert("initContainers".into(), Value::Array(init));
    }
    containers.insert(0, Value::Object(worker));
    pod_spec.insert("containers".into(), Value::Array(containers));
    let nodes = if options.allowed_nodes.is_empty() {
        options.excluded_nodes
    } else {
        options.allowed_nodes
    };
    if nodes.len() > 256
        || nodes.iter().any(|n| {
            n.is_empty()
                || n.len() > 253
                || !n
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b))
        })
    {
        return Err(Error::Invalid);
    }
    let mut affinity = match pod_spec.remove("affinity") {
        None => Object::new(),
        Some(Value::Object(a)) => a,
        _ => return Err(Error::Invalid),
    };
    if !nodes.is_empty() {
        affinity.insert(
            "nodeAffinity".into(),
            map([(
                "requiredDuringSchedulingIgnoredDuringExecution",
                map([(
                    "nodeSelectorTerms",
                    Value::Array(vec![map([(
                        "matchExpressions",
                        Value::Array(vec![map([
                            ("key", string("kubernetes.io/hostname")),
                            (
                                "operator",
                                string(if options.allowed_nodes.is_empty() {
                                    "NotIn"
                                } else {
                                    "In"
                                }),
                            ),
                            (
                                "values",
                                Value::Array(nodes.iter().cloned().map(Value::String).collect()),
                            ),
                        ])]),
                    )])]),
                )]),
            )]),
        );
    }
    affinity.insert(
        "podAntiAffinity".into(),
        map([(
            "preferredDuringSchedulingIgnoredDuringExecution",
            Value::Array(vec![map([
                ("weight", 100_u64.into()),
                (
                    "podAffinityTerm",
                    map([
                        (
                            "labelSelector",
                            map([(
                                "matchLabels",
                                map([("codetether.io/task-job", string("true"))]),
                            )]),
                        ),
                        ("topologyKey", string("kubernetes.io/hostname")),
                    ]),
                ),
            ])]),
        )]),
    );
    pod_spec.insert("affinity".into(), Value::Object(affinity));
    pod.insert("spec".into(), Value::Object(pod_spec));
    spec.insert("template".into(), Value::Object(pod));
    job.insert("spec".into(), Value::Object(spec));
    Ok(job)
}
