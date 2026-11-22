use codetether_api::task_state::TaskState;

const STATES: [&str; 8] = [
    "submitted",
    "working",
    "completed",
    "failed",
    "cancelled",
    "input-required",
    "rejected",
    "auth-required",
];

#[test]
fn preserves_all_64_transition_decisions() {
    // Fixture transcribed from a2a_types.py VALID_STATE_TRANSITIONS.
    let expected = [
        [false, true, true, true, true, true, true, true],
        [false, false, true, true, true, true, false, true],
        [false; 8],
        [false; 8],
        [false; 8],
        [false, true, true, true, true, false, false, false],
        [false; 8],
        [false, true, true, true, true, false, false, false],
    ];
    for (i, from) in STATES.iter().enumerate() {
        for (j, to) in STATES.iter().enumerate() {
            let from = TaskState::from_internal(from).unwrap();
            let to = TaskState::from_internal(to).unwrap();
            assert_eq!(
                from.can_transition_to(to),
                expected[i][j],
                "{from:?} -> {to:?}"
            );
        }
    }
}

#[test]
fn preserves_state_names_alias_and_terminal_classification() {
    for name in STATES {
        let state = TaskState::from_internal(name).unwrap();
        assert_eq!(state.as_str(), name);
        assert_eq!(TaskState::from_internal(&name.to_uppercase()), Some(state));
        assert_eq!(
            state.is_terminal(),
            matches!(name, "completed" | "failed" | "cancelled" | "rejected")
        );
    }
    assert_eq!(
        TaskState::from_internal("pending"),
        Some(TaskState::Submitted)
    );
    for invalid in ["", "unknown", "canceled", "submitted "] {
        assert_eq!(TaskState::from_internal(invalid), None);
    }
}
