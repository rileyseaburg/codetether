//! Marketing playbook definitions and sequential execution. Executors must enforce
//! live authorization, durable audit/admission and budget controls before actions.
use crate::json::{Object, Value};
mod definitions;
pub use definitions::steps;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    FetchReport,
    AdSync { dry_run: bool },
    GenerateVideo { script_style: &'static str },
    SnapshotFunnel,
}
impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::FetchReport => "fetch_report",
            Self::AdSync { .. } => "ad_sync",
            Self::GenerateVideo { .. } => "generate_video",
            Self::SnapshotFunnel => "snapshot_funnel",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    Unconditional,
    PreviousSuccess,
    Always,
}
#[derive(Clone, Copy, Debug)]
pub struct Step {
    pub name: &'static str,
    pub description: &'static str,
    pub action: Action,
    pub condition: Condition,
}
pub const PLAYBOOKS: [&str; 3] = ["roas_recovery", "conversion_spike", "creative_refresh"];
pub fn catalog() -> Value {
    let mut result = Object::new();
    for name in PLAYBOOKS {
        let list = steps(name)
            .expect("static playbook")
            .iter()
            .map(|step| {
                Value::Object(Object::from([
                    ("name".into(), Value::String(step.name.into())),
                    ("description".into(), Value::String(step.description.into())),
                    ("action".into(), Value::String(step.action.name().into())),
                    (
                        "condition".into(),
                        match step.condition {
                            Condition::Unconditional => Value::Null,
                            Condition::PreviousSuccess => Value::String("previous_success".into()),
                            Condition::Always => Value::String("always".into()),
                        },
                    ),
                ]))
            })
            .collect();
        result.insert(name.into(), Value::Array(list));
    }
    Value::Object(result)
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Rejected(String),
    Unknown(String),
}
pub trait Executor {
    fn execute(&mut self, step: &Step) -> Result<Value, Failure>;
}
#[derive(Debug)]
pub struct Execution {
    pub completed: u32,
    pub failed: u32,
    pub halted: bool,
    pub results: Vec<Value>,
}
/// No retries. The executor must durably record the attempt before external I/O.
/// Unknown outcomes halt even unconditional steps; the operator must reconcile.
pub fn execute(name: &str, executor: &mut impl Executor) -> Option<Execution> {
    let steps = steps(name)?;
    let mut result = Execution {
        completed: 0,
        failed: 0,
        halted: false,
        results: vec![],
    };
    let mut previous_success = true;
    for step in steps {
        let mut row = Object::from([("step".into(), Value::String(step.name.into()))]);
        if step.condition == Condition::PreviousSuccess && !previous_success {
            row.insert("status".into(), Value::String("skipped".into()));
            row.insert(
                "reason".into(),
                Value::String("Previous step failed".into()),
            );
        } else {
            row.insert("action".into(), Value::String(step.action.name().into()));
            match executor.execute(step) {
                Ok(data) => {
                    result.completed += 1;
                    previous_success = true;
                    row.insert("status".into(), Value::String("success".into()));
                    row.insert("data".into(), data);
                }
                Err(error) => {
                    result.failed += 1;
                    previous_success = false;
                    let (status, message) = match error {
                        Failure::Rejected(message) => ("error", message),
                        Failure::Unknown(message) => {
                            result.halted = true;
                            ("unknown", message)
                        }
                    };
                    row.insert("status".into(), Value::String(status.into()));
                    row.insert("error".into(), Value::String(message));
                }
            }
        }
        result.results.push(Value::Object(row));
        if result.halted {
            break;
        }
    }
    Some(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Probe {
        actions: Vec<&'static str>,
        unknown: bool,
    }
    impl Executor for Probe {
        fn execute(&mut self, step: &Step) -> Result<Value, Failure> {
            self.actions.push(step.name);
            if step.action == Action::FetchReport {
                if self.unknown {
                    Err(Failure::Unknown("timeout".into()))
                } else {
                    Err(Failure::Rejected("unavailable".into()))
                }
            } else {
                Ok(Value::Null)
            }
        }
    }
    #[test]
    fn preserves_legacy_catalog() {
        assert_eq!(
            catalog(),
            crate::json::parse(include_str!(
                "../../tests/fixtures/marketing-playbooks.json"
            ))
            .unwrap()
        );
    }
    #[test]
    fn conditions_skip_dependents_but_allow_recovery() {
        let mut e = Probe {
            actions: vec![],
            unknown: false,
        };
        let r = execute("roas_recovery", &mut e).unwrap();
        assert_eq!(e.actions, ["fetch_report", "snapshot_funnel"]);
        assert_eq!((r.completed, r.failed, r.halted), (1, 1, false));
        assert_eq!(r.results.len(), 4);
    }
    #[test]
    fn uncertainty_stops_all_following_actions() {
        let mut e = Probe {
            actions: vec![],
            unknown: true,
        };
        let r = execute("creative_refresh", &mut e).unwrap();
        assert_eq!(e.actions, ["fetch_report"]);
        assert!(r.halted);
        assert_eq!(r.results.len(), 1);
        assert!(execute("unknown-playbook", &mut e).is_none());
    }
}

pub mod http;

pub mod automation;

pub mod spotless;
