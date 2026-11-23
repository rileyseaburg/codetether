//! Autonomous marketing cycle. The executor owns live authorization, durable
//! attempt admission, weekly quota reservation, audit persistence and transport.
//! Unknown action outcomes halt the cycle and must never be retried blindly.
use super::{Action, Condition, Executor, Failure, Step};
use crate::json::{Object, Value};

#[derive(Debug, PartialEq)]
pub struct VideoDecision {
    pub style: &'static str,
    pub reason: String,
}
fn number(object: &Object, key: &str) -> Result<f64, Failure> {
    match object.get(key) {
        None => Ok(0.0),
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or_else(|| Failure::Rejected("invalid_marketing_metric".into())),
        _ => Err(Failure::Rejected("invalid_marketing_metric".into())),
    }
}
/// The weekly count is supplied from durable storage, including reserved attempts.
/// This module never resets quota using process-local state.
pub fn video_decision(
    sync: Option<&Object>,
    videos: u32,
    maximum: u32,
) -> Result<Option<VideoDecision>, Failure> {
    if videos >= maximum {
        return Ok(None);
    }
    let reason = match sync.filter(|o| !o.is_empty()) {
        Some(sync) => {
            let roas = number(sync, "overallRoas")?;
            let conversions = number(sync, "totalConversions")?;
            if roas < 1.5 && conversions >= 10.0 {
                format!("ROAS {roas:.2}x below 1.5x threshold with {conversions} conversions")
            } else if conversions == 0.0 && videos == 0 {
                "No conversions yet, bootstrapping with video ad".into()
            } else {
                return Ok(None);
            }
        }
        None if videos == 0 => "No sync data available, bootstrapping video pipeline".into(),
        None => return Ok(None),
    };
    Ok(Some(VideoDecision {
        style: ["problem_focused", "result_focused", "comparison"][(videos % 3) as usize],
        reason,
    }))
}
pub fn low_roas_event(sync: &Object) -> Result<Option<Object>, Failure> {
    let roas = number(sync, "overallRoas")?;
    if roas <= 0.0 || roas >= 1.5 {
        return Ok(None);
    }
    let mut event = Object::new();
    for (source, target) in [
        ("overallRoas", "roas"),
        ("totalSpendDollars", "spend_dollars"),
        ("totalConversions", "conversions"),
        ("campaignsSynced", "campaigns_synced"),
    ] {
        number(sync, source)?;
        event.insert(
            target.into(),
            sync.get(source).cloned().unwrap_or(Value::from(0u64)),
        );
    }
    Ok(Some(event))
}
#[derive(Debug)]
pub struct Cycle {
    pub report: Option<Object>,
    pub sync: Option<Object>,
    pub low_roas: Option<Object>,
    pub video: Option<Value>,
    pub decision: Option<VideoDecision>,
    pub failures: Vec<Failure>,
    pub halted: bool,
}
fn invoke(executor: &mut impl Executor, action: Action) -> Result<Object, Failure> {
    let step = Step {
        name: action.name(),
        description: "Autonomous marketing cycle",
        action,
        condition: Condition::Unconditional,
    };
    match executor.execute(&step)? {
        Value::Object(object) => Ok(object),
        _ => Err(if action == Action::FetchReport {
            Failure::Rejected("invalid_marketing_report".into())
        } else {
            Failure::Unknown("invalid_marketing_action_result".into())
        }),
    }
}
/// Run one cycle, with no sleeps or internal retries. A rejected read or denied
/// action may permit the next step; an uncertain mutation always stops execution.
/// Persist the returned report/event/decision through the caller's tenant context.
pub fn cycle(executor: &mut impl Executor, videos: u32, maximum: u32) -> Cycle {
    let mut result = Cycle {
        report: None,
        sync: None,
        low_roas: None,
        video: None,
        decision: None,
        failures: vec![],
        halted: false,
    };
    for action in [Action::FetchReport, Action::AdSync { dry_run: false }] {
        match invoke(executor, action) {
            Ok(value) => {
                if action == Action::FetchReport {
                    result.report = Some(value)
                } else {
                    result.sync = Some(value)
                }
            }
            Err(error) => {
                result.halted = matches!(error, Failure::Unknown(_));
                result.failures.push(error);
                if result.halted {
                    return result;
                }
            }
        }
    }
    if let Some(sync) = &result.sync {
        match low_roas_event(sync) {
            Ok(event) => result.low_roas = event,
            Err(error) => {
                result.failures.push(error);
                return result;
            }
        }
    }
    let decision = match video_decision(result.sync.as_ref(), videos, maximum) {
        Ok(decision) => decision,
        Err(error) => {
            result.failures.push(error);
            return result;
        }
    };
    if let Some(decision) = decision {
        let action = Action::GenerateVideo {
            script_style: decision.style,
        };
        result.decision = Some(decision);
        match invoke(executor, action) {
            Ok(video) => result.video = Some(Value::Object(video)),
            Err(error) => {
                result.halted = matches!(error, Failure::Unknown(_));
                result.failures.push(error);
            }
        }
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    fn object(text: &str) -> Object {
        let Value::Object(value) = crate::json::parse(text).unwrap() else {
            panic!()
        };
        value
    }
    #[test]
    fn thresholds_bootstrap_rotation_and_quota() {
        let healthy = object(r#"{"overallRoas":1.5,"totalConversions":10}"#);
        assert_eq!(video_decision(Some(&healthy), 0, 3).unwrap(), None);
        let poor = object(r#"{"overallRoas":1.49,"totalConversions":10}"#);
        assert_eq!(
            video_decision(Some(&poor), 1, 3).unwrap().unwrap().style,
            "result_focused"
        );
        assert_eq!(
            video_decision(Some(&poor), 2, 3).unwrap().unwrap().style,
            "comparison"
        );
        assert_eq!(video_decision(Some(&poor), 3, 3).unwrap(), None);
        assert_eq!(video_decision(None, 0, 0).unwrap(), None);
        assert!(video_decision(None, 0, 3).unwrap().is_some());
        assert_eq!(video_decision(None, 1, 3).unwrap(), None);
        assert!(
            video_decision(Some(&object(r#"{"totalConversions":0}"#)), 0, 3)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            video_decision(
                Some(&object(r#"{"overallRoas":1,"totalConversions":9}"#)),
                0,
                3
            )
            .unwrap(),
            None
        );
        assert!(
            video_decision(
                Some(&object(r#"{"overallRoas":"1","totalConversions":10}"#)),
                0,
                3
            )
            .is_err()
        );
        assert!(
            video_decision(
                Some(&object(r#"{"overallRoas":1e999,"totalConversions":10}"#)),
                0,
                3
            )
            .is_err()
        );
        assert!(low_roas_event(&poor).unwrap().is_some());
        assert!(
            low_roas_event(&object(r#"{"overallRoas":0}"#))
                .unwrap()
                .is_none()
        );
    }
    struct Fake {
        results: std::collections::VecDeque<Result<Value, Failure>>,
        actions: Vec<Action>,
    }
    impl Executor for Fake {
        fn execute(&mut self, step: &Step) -> Result<Value, Failure> {
            self.actions.push(step.action);
            self.results.pop_front().expect("unexpected action")
        }
    }
    #[test]
    fn unknown_sync_halts_without_launching_video() {
        let mut executor = Fake {
            results: vec![
                Ok(Value::Object(Object::new())),
                Err(Failure::Unknown("timeout".into())),
            ]
            .into(),
            actions: vec![],
        };
        let result = cycle(&mut executor, 0, 3);
        assert!(result.halted);
        assert!(result.video.is_none());
        assert_eq!(executor.actions.len(), 2);
    }
    #[test]
    fn rejected_report_still_runs_sync_and_preserves_event() {
        let sync = object(
            r#"{"overallRoas":1,"totalConversions":10,"totalSpendDollars":12.5,"campaignsSynced":2}"#,
        );
        let mut executor = Fake {
            results: vec![
                Err(Failure::Rejected("unavailable".into())),
                Ok(Value::Object(sync)),
                Ok(Value::Object(object(r#"{"pipeline":"complete"}"#))),
            ]
            .into(),
            actions: vec![],
        };
        let result = cycle(&mut executor, 0, 3);
        assert!(!result.halted);
        assert!(result.video.is_some());
        assert_eq!(
            result.low_roas.unwrap(),
            object(r#"{"roas":1,"conversions":10,"spend_dollars":12.5,"campaigns_synced":2}"#)
        );
        assert_eq!(
            executor.actions,
            vec![
                Action::FetchReport,
                Action::AdSync { dry_run: false },
                Action::GenerateVideo {
                    script_style: "problem_focused"
                }
            ]
        );
    }
}
