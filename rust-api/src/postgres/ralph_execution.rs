//! Pure Ralph execution transition. The storage driver must commit task inserts,
//! their result-slot IDs and this transition together before publishing work.
use crate::{
    json::{self, Object, Value},
    timestamp::Timestamp,
};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, PartialEq)]
pub enum Error {
    Invalid,
    MissingTask,
    UnboundAttempt,
    TooLarge,
}
#[derive(Debug, PartialEq)]
pub struct StoryTask {
    pub result_index: usize,
    pub template: Object,
}
#[derive(Debug, PartialEq)]
pub struct Transition {
    pub run: Object,
    pub tasks: Vec<StoryTask>,
}
fn text<'a>(o: &'a Object, k: &str) -> Result<&'a str, Error> {
    match o.get(k) {
        Some(Value::String(v)) => Ok(v),
        _ => Err(Error::Invalid),
    }
}
fn integer(o: &Object, k: &str) -> Result<i64, Error> {
    match o.get(k) {
        Some(Value::Number(v)) => v.as_str().parse().map_err(|_| Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
fn list(o: &Object, k: &str) -> Result<Vec<Value>, Error> {
    match o.get(k) {
        Some(Value::Array(v)) => Ok(v.clone()),
        _ => Err(Error::Invalid),
    }
}
fn object(v: &Value) -> Result<&Object, Error> {
    match v {
        Value::Object(o) => Ok(o),
        _ => Err(Error::Invalid),
    }
}
fn optional(o: &Object, k: &str) -> Result<Option<String>, Error> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(v)) => Ok(Some(v.clone())),
        _ => Err(Error::Invalid),
    }
}
fn log(logs: &mut Vec<Value>, now: &str, kind: &str, message: String, story: Option<&str>) {
    let mut value = Object::from([
        ("timestamp".into(), Value::String(now.into())),
        ("type".into(), Value::String(kind.into())),
        ("message".into(), Value::String(message)),
    ]);
    if let Some(story) = story {
        value.insert("story_id".into(), Value::String(story.into()));
    }
    logs.push(Value::Object(value));
}
/// Input is the public normalized run projection. Task rows must already be
/// resolved and authorized by the caller; absence is an error, never a retry.
/// Returned task slots intentionally have no ID until atomic storage admission.
pub fn advance(
    run: &Object,
    task_rows: &BTreeMap<String, Object>,
    now: &Timestamp,
) -> Result<Transition, Error> {
    let status = text(run, "status")?;
    if matches!(status, "completed" | "failed" | "cancelled") {
        return Ok(Transition {
            run: run.clone(),
            tasks: vec![],
        });
    }
    if !matches!(status, "pending" | "running") {
        return Err(Error::Invalid);
    }
    let mode = text(run, "run_mode")?;
    if !matches!(mode, "sequential" | "parallel") {
        return Err(Error::Invalid);
    }
    let max = integer(run, "max_iterations")?;
    let parallel = integer(run, "max_parallel")?;
    if !(1..=50).contains(&max) || !(1..=10).contains(&parallel) {
        return Err(Error::Invalid);
    }
    let prd = object(run.get("prd").ok_or(Error::Invalid)?)?;
    let stories = list(prd, "userStories")?;
    if stories.len() > 1000 {
        return Err(Error::TooLarge);
    }
    let mut story_ids = BTreeSet::new();
    for story in &stories {
        let id = text(object(story)?, "id")?;
        if id.is_empty() || id.len() > 1024 || !story_ids.insert(id.to_owned()) {
            return Err(Error::Invalid);
        }
    }
    let mut results = list(run, "story_results")?;
    let mut logs = list(run, "logs")?;
    let mut out = run.clone();
    let date = now.isoformat();
    let mut iteration = integer(run, "current_iteration")?;
    if iteration < 0 {
        return Err(Error::Invalid);
    }
    if status == "pending" {
        out.insert("status".into(), Value::String("running".into()));
        out.insert("started_at".into(), Value::String(date.clone()));
        log(
            &mut logs,
            &date,
            "info",
            format!("Starting Ralph loop for {}", text(prd, "project")?),
            None,
        );
        log(
            &mut logs,
            &date,
            "info",
            format!("Branch: {}", text(prd, "branchName")?),
            None,
        );
        log(
            &mut logs,
            &date,
            "info",
            format!("Stories: {}", stories.len()),
            None,
        );
        log(&mut logs, &date, "info", format!("Mode: {mode}"), None);
    }
    let mut active = BTreeSet::new();
    let mut passed = BTreeSet::new();
    let mut attempted = BTreeSet::new();
    for result in &mut results {
        let Value::Object(result) = result else {
            return Err(Error::Invalid);
        };
        let story = text(result, "story_id")?.to_owned();
        if !story_ids.contains(&story) {
            return Err(Error::Invalid);
        }
        let number = integer(result, "iteration")?;
        if number < 1 {
            return Err(Error::Invalid);
        }
        iteration = iteration.max(number);
        attempted.insert(story.clone());
        if text(result, "status")? == "running" {
            let task = optional(result, "task_id")?
                .filter(|s| !s.is_empty())
                .ok_or(Error::UnboundAttempt)?;
            let task = task_rows.get(&task).ok_or(Error::MissingTask)?;
            let (success, message) = match text(task, "status")? {
                "completed" => {
                    let message = optional(task, "result")?.unwrap_or_default();
                    (
                        message.contains("STORY_COMPLETE") || !message.contains("STORY_BLOCKED"),
                        message,
                    )
                }
                "failed" => (
                    false,
                    optional(task, "error")?
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "Task failed".into()),
                ),
                "cancelled" => (false, "Task cancelled".into()),
                "pending" | "queued" | "working" | "running" => {
                    if !active.insert(story) {
                        return Err(Error::Invalid);
                    }
                    continue;
                }
                _ => return Err(Error::Invalid),
            };
            result.insert(
                "status".into(),
                Value::String(if success { "passed" } else { "failed" }.into()),
            );
            result.insert("result".into(), Value::String(message.clone()));
            result.insert("completed_at".into(), Value::String(date.clone()));
            if !success {
                result.insert("error".into(), Value::String(message));
            }
            log(
                &mut logs,
                &date,
                if success { "story_pass" } else { "story_fail" },
                format!("{story} {}", if success { "PASSED!" } else { "FAILED" }),
                Some(&story),
            );
        }
        match text(result, "status")? {
            "passed" => {
                passed.insert(story);
            }
            "failed" | "skipped" => {}
            _ => return Err(Error::Invalid),
        }
    }
    if mode == "sequential" && active.len() > 1 {
        return Err(Error::Invalid);
    }
    let capacity = if mode == "sequential" {
        usize::from(active.is_empty() && iteration < max)
    } else {
        (parallel as usize).saturating_sub(active.len())
    };
    let mut dispatch = Vec::new();
    for story in &stories {
        if dispatch.len() >= capacity {
            break;
        }
        let story = object(story)?;
        let id = text(story, "id")?;
        if passed.contains(id)
            || active.contains(id)
            || (mode == "parallel" && attempted.contains(id))
        {
            continue;
        }
        let number = if mode == "sequential" {
            iteration + 1
        } else {
            1
        };
        let template = template(run, prd, story, number, max)?;
        let index = results.len();
        results.push(Value::Object(Object::from([
            ("story_id".into(), Value::String(id.into())),
            ("status".into(), Value::String("running".into())),
            ("iteration".into(), number.into()),
            ("started_at".into(), Value::String(date.clone())),
            ("task_id".into(), Value::Null),
            ("result".into(), Value::Null),
            ("error".into(), Value::Null),
            ("completed_at".into(), Value::Null),
        ])));
        log(
            &mut logs,
            &date,
            "story_start",
            format!("Starting {id}: {}", text(story, "title")?),
            Some(id),
        );
        dispatch.push(StoryTask {
            result_index: index,
            template,
        });
        iteration = iteration.max(number);
    }
    let finished = active.is_empty()
        && dispatch.is_empty()
        && (mode == "parallel" || passed.len() == stories.len() || iteration >= max);
    if finished {
        out.insert("status".into(), Value::String("completed".into()));
        out.insert("completed_at".into(), Value::String(date.clone()));
        log(
            &mut logs,
            &date,
            "complete",
            format!(
                "Ralph finished: {}/{} stories passed",
                passed.len(),
                stories.len()
            ),
            None,
        );
    }
    out.insert("current_iteration".into(), iteration.into());
    out.insert("story_results".into(), Value::Array(results));
    out.insert("logs".into(), Value::Array(logs));
    if json::encode(&Value::Object(out.clone())).len() > 900000 {
        return Err(Error::TooLarge);
    }
    Ok(Transition {
        run: out,
        tasks: dispatch,
    })
}
fn template(
    run: &Object,
    prd: &Object,
    story: &Object,
    iteration: i64,
    max: i64,
) -> Result<Object, Error> {
    let id = text(story, "id")?;
    let title = text(story, "title")?;
    let criteria = list(story, "acceptanceCriteria")?
        .iter()
        .map(|v| match v {
            Value::String(s) => Ok(format!("- {s}")),
            _ => Err(Error::Invalid),
        })
        .collect::<Result<Vec<_>, _>>()?
        .join("\n");
    let prompt = format!(
        "## Ralph Autonomous Development - {id}\n\n**Project:** {}\n**Branch:** {}\n**Iteration:** {iteration}/{max}\n\n### User Story: {title}\n\n{}\n\n### Acceptance Criteria\n{criteria}\n\n### Instructions\n1. Implement this user story to satisfy ALL acceptance criteria\n2. Run any necessary tests or type checks\n3. If all criteria pass, respond with \"STORY_COMPLETE\"\n4. If blocked, respond with \"STORY_BLOCKED: <reason>\"\n5. Commit your changes with a meaningful message\n\nDo NOT ask for clarification - make reasonable assumptions and proceed.\n",
        text(prd, "project")?,
        text(prd, "branchName")?,
        text(story, "description")?
    );
    let title = format!("Ralph: {id} - {title}");
    let priority = 10_i64
        .checked_sub(integer(story, "priority")?)
        .filter(|n| i32::try_from(*n).is_ok())
        .ok_or(Error::Invalid)?;
    if title.len() > 1024 || prompt.len() > 512 * 1024 || prompt.contains('\0') {
        return Err(Error::TooLarge);
    }
    let mut metadata = Object::from([
        ("ralph".into(), Value::Bool(true)),
        (
            "ralph_run_id".into(),
            Value::String(text(run, "id")?.into()),
        ),
        ("story_id".into(), Value::String(id.into())),
        ("iteration".into(), iteration.into()),
    ]);
    if let Some(model) = optional(run, "model")? {
        metadata.insert("model".into(), Value::String(model));
    }
    Ok(Object::from([
        ("title".into(), Value::String(title)),
        ("prompt".into(), Value::String(prompt)),
        ("agent_type".into(), Value::String("build".into())),
        ("priority".into(), priority.into()),
        (
            "codebase_id".into(),
            Value::String(optional(run, "codebase_id")?.unwrap_or_else(|| "global".into())),
        ),
        ("metadata".into(), Value::Object(metadata)),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn now() -> Timestamp {
        Timestamp::now_naive_utc().unwrap()
    }
    fn run(mode: &str, max: i64, parallel: i64, count: usize) -> Object {
        let Value::Object(mut raw)=json::parse(r#"{"id":"run","status":"pending","workspace_id":"workspace","model":"test:model","prd":{"project":"Project","branchName":"main","userStories":[]},"current_iteration":0,"logs":[],"story_results":[]}"#).unwrap()else{panic!()};
        let stories = (0..count)
            .map(|n| {
                Value::Object(Object::from([
                    ("id".into(), Value::String(format!("s{n}"))),
                    ("title".into(), Value::String(format!("Story {n}"))),
                    ("description".into(), Value::String("Implement".into())),
                    (
                        "acceptanceCriteria".into(),
                        Value::Array(vec![Value::String("Tests pass".into())]),
                    ),
                    ("priority".into(), 1_i64.into()),
                ]))
            })
            .collect();
        let Some(Value::Object(mut prd)) = raw.remove("prd") else {
            panic!()
        };
        prd.insert("userStories".into(), Value::Array(stories));
        raw.insert("prd".into(), Value::Object(prd));
        raw.insert("run_mode".into(), Value::String(mode.into()));
        raw.insert("max_iterations".into(), max.into());
        raw.insert("max_parallel".into(), parallel.into());
        super::super::ralph_runs::project(&raw, &now()).unwrap()
    }
    fn bind(mut transition: Transition) -> Object {
        let Some(Value::Array(mut results)) = transition.run.remove("story_results") else {
            panic!()
        };
        for task in transition.tasks {
            let Value::Object(result) = &mut results[task.result_index] else {
                panic!()
            };
            result.insert(
                "task_id".into(),
                Value::String(format!("task{}", task.result_index)),
            );
        }
        transition
            .run
            .insert("story_results".into(), Value::Array(results));
        transition.run
    }
    fn task(status: &str, result: &str) -> Object {
        Object::from([
            ("status".into(), Value::String(status.into())),
            ("result".into(), Value::String(result.into())),
        ])
    }
    fn result_story(transition: &Transition) -> &str {
        let Value::Object(metadata) = &transition.tasks[0].template["metadata"] else {
            panic!()
        };
        text(metadata, "story_id").unwrap()
    }
    #[test]
    fn sequential_retry_uses_total_attempt_budget_and_resumes_existing_task() {
        let start = advance(&run("sequential", 3, 1, 2), &BTreeMap::new(), &now()).unwrap();
        assert_eq!(start.tasks.len(), 1);
        assert_eq!(result_story(&start), "s0");
        let template = &start.tasks[0].template;
        assert_eq!(template["priority"], 9_i64.into());
        assert_eq!(template["codebase_id"], Value::String("workspace".into()));
        assert!(
            text(template, "prompt")
                .unwrap()
                .contains("**Iteration:** 1/3")
        );
        let Value::Object(metadata) = &template["metadata"] else {
            panic!()
        };
        assert_eq!(metadata["model"], Value::String("test:model".into()));
        let active = bind(start);
        let queued = BTreeMap::from([("task0".into(), task("pending", ""))]);
        let waiting = advance(&active, &queued, &now()).unwrap();
        assert_eq!(waiting.run, active);
        assert!(waiting.tasks.is_empty());
        let failed = BTreeMap::from([(
            "task0".into(),
            task("completed", "STORY_BLOCKED: unavailable"),
        )]);
        let retry = advance(&active, &failed, &now()).unwrap();
        assert_eq!(result_story(&retry), "s0");
        assert_eq!(retry.run["current_iteration"], 2_i64.into());
        let retry = bind(retry);
        let pass = BTreeMap::from([("task1".into(), task("completed", "STORY_COMPLETE"))]);
        let next = advance(&retry, &pass, &now()).unwrap();
        assert_eq!(result_story(&next), "s1");
        assert_eq!(next.run["current_iteration"], 3_i64.into());
        let next = bind(next);
        let pass = BTreeMap::from([("task2".into(), task("completed", "done"))]);
        let end = advance(&next, &pass, &now()).unwrap();
        assert!(end.tasks.is_empty());
        assert_eq!(text(&end.run, "status").unwrap(), "completed");
        assert_eq!(advance(&end.run, &BTreeMap::new(), &now()).unwrap(), end);
    }
    #[test]
    fn exhausted_sequential_budget_finishes_without_extra_attempt() {
        let active = bind(advance(&run("sequential", 1, 1, 2), &BTreeMap::new(), &now()).unwrap());
        let failed = BTreeMap::from([("task0".into(), task("failed", ""))]);
        let end = advance(&active, &failed, &now()).unwrap();
        assert!(end.tasks.is_empty());
        assert_eq!(text(&end.run, "status").unwrap(), "completed");
        let Value::Array(results) = &end.run["story_results"] else {
            panic!()
        };
        assert_eq!(
            text(object(&results[0]).unwrap(), "status").unwrap(),
            "failed"
        );
    }
    #[test]
    fn parallel_refills_slots_without_retrying_failed_stories() {
        let initial = advance(&run("parallel", 10, 2, 3), &BTreeMap::new(), &now()).unwrap();
        assert_eq!(initial.tasks.len(), 2);
        let active = bind(initial);
        let tasks = BTreeMap::from([
            ("task0".into(), task("completed", "STORY_BLOCKED")),
            ("task1".into(), task("running", "")),
        ]);
        let next = advance(&active, &tasks, &now()).unwrap();
        assert_eq!(next.tasks.len(), 1);
        assert_eq!(result_story(&next), "s2");
        let active = bind(next);
        let tasks = BTreeMap::from([
            ("task1".into(), task("completed", "")),
            ("task2".into(), task("cancelled", "")),
        ]);
        let end = advance(&active, &tasks, &now()).unwrap();
        assert!(end.tasks.is_empty());
        assert_eq!(text(&end.run, "status").unwrap(), "completed");
        let Value::Array(results) = &end.run["story_results"] else {
            panic!()
        };
        assert_eq!(results.len(), 3);
    }
    #[test]
    fn unknown_or_unbound_active_attempt_never_creates_replacement() {
        let planned = advance(&run("sequential", 3, 1, 1), &BTreeMap::new(), &now()).unwrap();
        assert_eq!(
            advance(&planned.run, &BTreeMap::new(), &now()),
            Err(Error::UnboundAttempt)
        );
        let active = bind(planned);
        assert_eq!(
            advance(&active, &BTreeMap::new(), &now()),
            Err(Error::MissingTask)
        );
        let tasks = BTreeMap::from([("task0".into(), task("unknown", ""))]);
        assert_eq!(advance(&active, &tasks, &now()), Err(Error::Invalid));
    }
    #[test]
    fn empty_runs_finish_and_duplicate_story_ids_fail() {
        let empty = advance(&run("sequential", 1, 1, 0), &BTreeMap::new(), &now()).unwrap();
        assert!(empty.tasks.is_empty());
        assert_eq!(text(&empty.run, "status").unwrap(), "completed");
        let mut duplicate = run("sequential", 1, 1, 1);
        let Some(Value::Object(mut prd)) = duplicate.remove("prd") else {
            panic!()
        };
        let Some(Value::Array(mut stories)) = prd.remove("userStories") else {
            panic!()
        };
        stories.push(stories[0].clone());
        prd.insert("userStories".into(), Value::Array(stories));
        duplicate.insert("prd".into(), Value::Object(prd));
        assert_eq!(
            advance(&duplicate, &BTreeMap::new(), &now()),
            Err(Error::Invalid)
        );
    }
}
