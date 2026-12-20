use super::{category::WorkflowCategory as C, keys::*, rank::*, transitions::*, types::*};
macro_rules! roundtrips {
    ($ty:ty, $values:expr) => {{
        for value in $values { assert_eq!(<$ty>::parse(value).unwrap().as_str(), value); }
        for value in ["", "unknown", "READY", " ready", "ready "] { assert_eq!(<$ty>::parse(value), None); }
    }};
}
#[test]
fn vocabulary_and_priorities() {
    roundtrips!(C, ["backlog", "ready", "in_progress", "in_review", "changes_requested", "blocked", "done", "cancelled"]);
    roundtrips!(TicketType, ["epic", "story", "task", "bug", "chore", "review"]);
    roundtrips!(ClaimRole, ["triage", "prepare", "implement", "review", "fix", "remediate", "verify"]);
    roundtrips!(ForgejoSyncMode, ["none", "link_only", "mirror_outbound", "bidirectional"]);
    roundtrips!(RelationType, ["blocks", "relates_to", "duplicates"]);
    for level in 0..=4 { assert_eq!(Priority::new(level).unwrap().value(), level); }
    for level in 5..=u8::MAX { assert_eq!(Priority::new(level), None); }
}
#[test]
fn claims_and_terminal_flags() {
    use ClaimRole::*;
    for category in [C::Backlog, C::Ready, C::InProgress, C::InReview, C::ChangesRequested, C::Blocked, C::Done, C::Cancelled] {
        for role in [Triage, Prepare, Implement, Review, Fix, Remediate, Verify] {
            let expected = match role { Review | Verify => category == C::InReview,
                Triage => matches!(category, C::Backlog | C::Ready),
                _ => matches!(category, C::Ready | C::ChangesRequested) };
            assert_eq!(category.is_claimable_for(role), expected);
        }
        assert_eq!(category.is_terminal(), matches!(category, C::Done | C::Cancelled));
        assert_eq!(category.clears_blockers(), category.is_terminal());
    }
}
#[test]
fn identifiers_and_titles() {
    for key in ["AB", "A1", "ABCDEFGHIJKLMNOP"] { assert!(validate_board_key(key)); }
    for key in ["", "A", "aB", "1A", "A_", "Aé", "ABCDEFGHIJKLMNOPQ"] { assert!(!validate_board_key(key)); }
    assert_eq!(format_ticket_key("AB", u64::MAX).as_deref(), Some("AB-18446744073709551615"));
    assert_eq!(parse_ticket_key("AB-18446744073709551615"), Some(("AB", u64::MAX)));
    for key in ["AB-0", "AB-01", "AB-+1", "AB--1", "AB-1-2", "AB", "AB-", "aB-1", "AB-18446744073709551616"] { assert_eq!(parse_ticket_key(key), None); }
    assert_eq!(format_ticket_key("AB", 0), None); assert_eq!(format_ticket_key("A", 1), None);
    for slug in ["a", "0", "a_b-9", &"a".repeat(64)] { assert!(validate_slug(slug)); }
    for slug in ["", "_a", "-a", "A", "é", "a b", &"a".repeat(65)] { assert!(!validate_slug(slug)); }
    for title in [" x ", &"é".repeat(300)] { assert!(validate_title(title)); }
    for title in ["", "  ", "x\n", "x\0", "x\u{7f}", &"é".repeat(301)] { assert!(!validate_title(title)); }
}
#[test]
fn transitions_enforce_terminal_dependencies_and_capacity() {
    let base = TransitionInput { from: C::Ready, to: C::InProgress, open_blockers: 0, dest_count: 0, dest_wip_limit: None, allow_override: false };
    assert_eq!(validate_transition(base), Ok(()));
    assert_eq!(validate_transition(TransitionInput { open_blockers: 1, ..base }), Err(TransitionError::BlockedByDependencies));
    for limit in [0, 1] { assert_eq!(validate_transition(TransitionInput { dest_count: limit, dest_wip_limit: Some(limit), ..base }), Err(TransitionError::WipLimitExceeded)); }
    assert_eq!(validate_transition(TransitionInput { dest_wip_limit: Some(1), ..base }), Ok(()));
    assert_eq!(validate_transition(TransitionInput { open_blockers: 1, dest_wip_limit: Some(0), allow_override: true, ..base }), Ok(()));
    for from in [C::Backlog, C::Ready, C::InProgress, C::InReview, C::ChangesRequested, C::Blocked, C::Done, C::Cancelled] {
        assert_eq!(validate_transition(TransitionInput { from, to: from, open_blockers: 1, dest_wip_limit: Some(0), ..base }), Ok(()));
        for to in [C::Backlog, C::Ready, C::InProgress, C::InReview, C::ChangesRequested, C::Blocked, C::Done, C::Cancelled] {
            let expected = if from.is_terminal() && to != from && !matches!(to, C::Backlog | C::Ready) { Err(TransitionError::InvalidTransition) } else { Ok(()) };
            for allow_override in [false, true] { assert_eq!(validate_transition(TransitionInput { from, to, allow_override, ..base }), expected); }
        }
    }
}
#[test]
fn ranks_and_rebalancing() {
    assert_eq!(rank_between(None, None), Some(RANK_STEP));
    assert_eq!(rank_between(Some(1000.0), None), Some(2000.0));
    assert_eq!(rank_between(None, Some(1000.0)), Some(0.0));
    assert_eq!(rank_between(Some(1000.0), Some(2000.0)), Some(1500.0));
    for (b, a) in [(1.0, 1.0), (2.0, 1.0), (0.0, MIN_GAP), (0.0, MIN_GAP / 2.0), (f64::NEG_INFINITY, 0.0), (0.0, f64::INFINITY), (f64::NAN, 1.0)] { assert_eq!(rank_between(Some(b), Some(a)), None); }
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] { assert_eq!(rank_between(Some(value), None), None); assert_eq!(rank_between(None, Some(value)), None); }
    assert_eq!(rebalance_ranks(0), Vec::<f64>::new());
    assert_eq!(rebalance_ranks(3), vec![1000.0, 2000.0, 3000.0]);
    assert_eq!(rank_between(Some(0.0), Some(MIN_GAP * 2.0)), Some(MIN_GAP));
    assert_eq!(rank_between(Some(-2000.0), Some(-1000.0)), Some(-1500.0));
    assert_eq!(rank_between(Some(-f64::MAX), Some(f64::MAX)), Some(f64::INFINITY));
    assert_eq!(rank_between(Some(0.0), Some(f64::NAN)), None);
    assert_eq!(rank_between(None, Some(-1000.0)), Some(-2000.0));
}