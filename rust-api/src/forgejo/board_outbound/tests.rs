use super::*;
use crate::forgejo::board_correlation::{extract_echo_marker, extract_ticket_refs, TicketRef};
use crate::json::{Object, Value};

const UUID: &str = "550e8400-e29b-41d4-a716-446655440000";

#[test]
fn retries_reuse_prs_before_validating_keys() {
    for key in ["ENG-42", "invalid", ""] {
        assert_eq!(decide_pr_action(key, Some(7)), Some(PrAction::ReuseExisting(7)));
    }
    for existing in [None, Some(0)] {
        assert_eq!(decide_pr_action("ENG-42", existing),
            Some(PrAction::CreateBranch("codetether/ticket-eng-42".into())));
        for key in ["", "eng-42", "ENG-0", "ENG-01", "ENG-1/x"] {
            assert_eq!(decide_pr_action(key, existing), None);
        }
    }
}

#[test]
fn mirrored_comments_roundtrip_and_enforce_byte_limits() {
    let body = "  Hello\nworld!  ";
    let comment = format_mirrored_comment("event-1", body).unwrap();
    assert_eq!(comment, format!("{body}\n\n<!-- codetether-event:event-1 -->"));
    assert_eq!(extract_echo_marker(&comment).as_deref(), Some("event-1"));
    for body in ["", " \n\t", "\u{7f}\u{1}", " \u{1} ", "ok\0bad"] {
        assert!(format_mirrored_comment("event-1", body).is_none());
    }
    for id in ["", " \t", "bad\n", "bad-->"] {
        assert!(format_mirrored_comment(id, "valid").is_none());
    }
    assert!(format_mirrored_comment("e", &"a".repeat(60_000)).is_some());
    assert!(format_mirrored_comment("e", &"a".repeat(60_001)).is_none());
    assert!(format_mirrored_comment("e", &"é".repeat(30_000)).is_some());
    assert!(format_mirrored_comment("e", &"é".repeat(30_001)).is_none());
}

#[test]
fn pr_bodies_trim_summary_and_roundtrip_trailers() {
    let body = format_ticket_pr_body("  Summary\n", "ENG-42", UUID, Some(108)).unwrap();
    assert_eq!(body, format!("Summary\n\nTicket: ENG-42\nCodeTether-Ticket-ID: {UUID}\nCloses #108"));
    assert_eq!(extract_ticket_refs("", "", &body), vec![
        TicketRef::TicketKey("ENG-42".into()), TicketRef::TicketUuid(UUID.into()),
        TicketRef::IssueNumber(108),
    ]);
    assert_eq!(format_ticket_pr_body(" \n", "ENG-42", UUID, None),
        format_pr_trailers("ENG-42", UUID, None));
    for (key, uuid, issue) in [("bad", UUID, None), ("ENG-42", "bad", None),
        ("ENG-42", UUID, Some(0))] {
        assert!(format_ticket_pr_body("Summary", key, uuid, issue).is_none());
    }
}

#[test]
fn merge_gate_is_opt_in_and_delegates_to_real_evaluator() {
    let pr = Object::from([
        ("number".into(), 7_u64.into()), ("state".into(), Value::String("open".into())),
        ("merged".into(), Value::Bool(false)), ("draft".into(), Value::Bool(true)),
    ]);
    let empty = Object::new();
    let evidence = Evidence { repository: "owner/repo", number: 7, issue: 42,
        native_task: 1, pr: &pr, repository_settings: &empty, native_request: &empty,
        checks: &[], reviews: &[], native_owner: false };
    let required = vec!["ci".into()];
    assert_eq!(evaluate_board_merge_gate(false, &evidence, &required),
        Err("board-auto-merge-disabled"));
    assert_eq!(merge_gate::evaluate(&evidence, &required), Err("draft"));
    for checks in [required.as_slice(), &[]] {
        assert_eq!(evaluate_board_merge_gate(true, &evidence, checks),
            merge_gate::evaluate(&evidence, checks));
        assert_eq!(evaluate_board_merge_gate(false, &evidence, checks),
            Err("board-auto-merge-disabled"));
    }
}