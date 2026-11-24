use codetether_api::forgejo::workflow::{Error, Event, Phase, Stage, State, Status, Verdict};
fn terminal(state: &mut State, task: &str, status: Status) {
    state
        .apply(Event::Terminal {
            task: task.into(),
            status,
            verdict: Verdict::Unknown,
            review_owner: false,
        })
        .unwrap();
}
fn complete(state: &mut State, task: &str) {
    state.apply(Event::Dispatched(task.into())).unwrap();
    terminal(state, task, Status::Completed);
}
fn review_ready(is_pr: bool) -> State {
    let mut state = State::new(is_pr, false);
    complete(&mut state, "prepare");
    assert_eq!(state.parent_task(), "prepare");
    complete(&mut state, "code");
    if !is_pr {
        assert_eq!(state.phase(), &Phase::Triage);
        state.apply(Event::Triaged("proceed".into())).unwrap();
    }
    assert_eq!(state.parent_task(), "code");
    assert_eq!(state.phase(), &Phase::Dispatch(Stage::Review));
    state
}
#[test]
fn successful_issue_reviews_and_finishes_after_confirmation() {
    let mut state = review_ready(false);
    complete(&mut state, "review");
    assert_eq!(
        state.phase(),
        &Phase::PublishReview {
            recovery_owner: false
        }
    );
    state.apply(Event::Published(Verdict::Approved)).unwrap();
    assert_eq!(
        state.phase(),
        &Phase::Finalize {
            status: Status::Completed,
            error: String::new()
        }
    );
    assert_eq!(state.review_verdict(), Some(Verdict::Approved));
    assert_eq!(
        state.completed_stages(),
        &[Stage::Prepare, Stage::Code, Stage::Review]
    );
    state.apply(Event::Finalized).unwrap();
    assert_eq!(state.phase(), &Phase::Done);
    assert_eq!(state.apply(Event::Retry), Err(Error::UnexpectedEvent));
}
#[test]
fn review_cycle_preserves_parents_and_limits_to_two_fixes() {
    let mut state = review_ready(true);
    for round in 0..3 {
        let review = format!("review-{round}");
        complete(&mut state, &review);
        state
            .apply(Event::Published(Verdict::ChangesRequested))
            .unwrap();
        assert_eq!(state.review_task(), review);
        if round < 2 {
            assert_eq!(state.phase(), &Phase::Dispatch(Stage::Fix));
            assert_eq!(state.fix_round(), round + 1);
            let fix = format!("fix-{round}");
            complete(&mut state, &fix);
            assert_eq!(state.parent_task(), fix);
        }
    }
    assert_eq!(
        state.phase(),
        &Phase::Finalize {
            status: Status::Failed,
            error: "fix_attempts_exhausted".into()
        }
    );
    state.apply(Event::Finalized).unwrap();
    assert_eq!(state.phase(), &Phase::AwaitRetry);
    state.apply(Event::Retry).unwrap();
    assert_eq!(state.attempt(), 2);
    assert_eq!(state.phase(), &Phase::Dispatch(Stage::Prepare));
    assert!(state.completed_stages().is_empty());
    assert!(state.active_task().is_empty());
}
#[test]
fn blocked_reviews_require_recovery_owner_and_unknown_never_approves() {
    let mut ordinary = review_ready(true);
    complete(&mut ordinary, "review");
    ordinary.apply(Event::Published(Verdict::Blocked)).unwrap();
    assert_eq!(
        ordinary.phase(),
        &Phase::Finalize {
            status: Status::Failed,
            error: "review_blocked".into()
        }
    );
    let mut recovery = review_ready(true);
    recovery.apply(Event::Dispatched("review".into())).unwrap();
    recovery
        .apply(Event::Terminal {
            task: "review".into(),
            status: Status::Failed,
            verdict: Verdict::Blocked,
            review_owner: true,
        })
        .unwrap();
    recovery.apply(Event::Published(Verdict::Blocked)).unwrap();
    assert_eq!(recovery.phase(), &Phase::Dispatch(Stage::Fix));
    assert_eq!(recovery.completed_stages(), &[Stage::Prepare, Stage::Code]);
    let mut unknown = review_ready(true);
    complete(&mut unknown, "review");
    unknown.apply(Event::Published(Verdict::Unknown)).unwrap();
    assert_eq!(
        unknown.phase(),
        &Phase::Finalize {
            status: Status::Failed,
            error: "review_unresolved".into()
        }
    );
}
#[test]
fn cancellation_waits_for_admitted_dispatch_then_cancels_before_retry() {
    let mut state = State::new(false, false);
    state.apply(Event::Retry).unwrap();
    assert_eq!(state.phase(), &Phase::Dispatch(Stage::Prepare));
    state.apply(Event::Dispatched("task".into())).unwrap();
    assert_eq!(
        state.phase(),
        &Phase::Cancel {
            stage: Stage::Prepare,
            status: Status::Cancelled
        }
    );
    state.apply(Event::Cancelled).unwrap();
    assert_eq!(
        state.phase(),
        &Phase::Finalize {
            status: Status::Cancelled,
            error: "prepare_failed".into()
        }
    );
    assert_eq!(state.attempt(), 1);
    state.apply(Event::Finalized).unwrap();
    assert_eq!(state.attempt(), 2);
    assert_eq!(state.phase(), &Phase::Dispatch(Stage::Prepare));
    state.apply(Event::Dispatched("next".into())).unwrap();
    let snapshot = state.clone();
    assert_eq!(
        state.apply(Event::Terminal {
            task: "task".into(),
            status: Status::Completed,
            verdict: Verdict::Approved,
            review_owner: false
        }),
        Err(Error::UnexpectedEvent)
    );
    assert_eq!(state, snapshot);
    state.apply(Event::Cancel).unwrap();
    state.apply(Event::Cancelled).unwrap();
    state.apply(Event::Finalized).unwrap();
    state.apply(Event::RetryWindowElapsed).unwrap();
    assert_eq!(state.phase(), &Phase::Done);
}
#[test]
fn timeout_remediation_triage_and_activity_failure_are_explicit() {
    let mut state = State::new(true, true);
    state
        .apply(Event::Dispatched("remediation".into()))
        .unwrap();
    state.apply(Event::StageTimedOut).unwrap();
    assert_eq!(
        state.phase(),
        &Phase::Cancel {
            stage: Stage::Remediate,
            status: Status::Failed
        }
    );
    state.apply(Event::Cancelled).unwrap();
    assert_eq!(
        state.phase(),
        &Phase::Finalize {
            status: Status::Failed,
            error: "review_remediation_failed".into()
        }
    );
    let mut triage = State::new(false, false);
    complete(&mut triage, "prepare");
    complete(&mut triage, "code");
    triage.apply(Event::Triaged("duplicate".into())).unwrap();
    assert_eq!(
        triage.phase(),
        &Phase::Finalize {
            status: Status::Completed,
            error: "triage_duplicate".into()
        }
    );
    let mut failed = State::new(false, false);
    let snapshot = failed.clone();
    assert_eq!(
        failed.apply(Event::Dispatched(String::new())),
        Err(Error::InvalidInput)
    );
    assert_eq!(failed, snapshot);
    failed
        .apply(Event::ActivityFailed("checkout_failed".into()))
        .unwrap();
    assert_eq!(
        failed.phase(),
        &Phase::Finalize {
            status: Status::Failed,
            error: "checkout_failed".into()
        }
    );
}

#[test]
fn durable_events_round_trip_and_reject_ambiguous_shapes() {
    use codetether_api::json::{self, Value};
    let events = vec![
        Event::Dispatched("t".into()),
        Event::Terminal {
            task: "t".into(),
            status: Status::Completed,
            verdict: Verdict::Approved,
            review_owner: true,
        },
        Event::Triaged("proceed".into()),
        Event::Published(Verdict::Blocked),
        Event::ActivityFailed("error".into()),
        Event::Cancel,
        Event::Retry,
        Event::StageTimedOut,
        Event::Cancelled,
        Event::Finalized,
        Event::RetryWindowElapsed,
    ];
    for event in events {
        assert_eq!(
            Event::from_value(&json::parse(&json::encode(&event.to_value())).unwrap()).unwrap(),
            event
        );
    }
    for raw in [
        r#"["retry",true]"#,
        r#"["published","maybe"]"#,
        r#"["dispatched",""]"#,
        r#"["terminal","t","working","unknown",false]"#,
        r#"["terminal","t","failed","blocked","true"]"#,
        r#"{}"#,
    ] {
        assert_eq!(
            Event::from_value(&json::parse(raw).unwrap()),
            Err(Error::InvalidInput)
        );
    }
    assert!(
        Event::from_value(&Value::Array(vec![
            Value::String("dispatched".into()),
            Value::String("t".repeat(256))
        ]))
        .is_err()
    );
}
