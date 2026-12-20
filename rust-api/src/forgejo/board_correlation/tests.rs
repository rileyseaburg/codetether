use super::*;
const UUID: &str = "550e8400-e29b-41d4-a716-446655440000";

#[test]
fn branches_validate_canonical_keys() {
    assert_eq!(branch_for_ticket("ENG-42").as_deref(), Some("codetether/ticket-eng-42"));
    for key in ["", "eng-42", "E-1", "ENG-0", "ENG-01", "ENG-+1", "ENG-1/x", "ENG-18446744073709551616"] {
        assert_eq!(branch_for_ticket(key), None, "{key:?}");
    }
}

#[test]
fn extraction_is_canonical_sorted_and_unique() {
    let body = format!("ticket: eng-42\nCODETETHER-TICKET-ID: {}\nCloses #108\nfixes #108\nReSoLvEs #7", UUID.to_uppercase());
    assert_eq!(extract_ticket_refs("codetether/ticket-eNg-42", " Ticket: ENG-42 ", &body), vec![
        TicketRef::TicketKey("ENG-42".into()), TicketRef::TicketUuid(UUID.into()),
        TicketRef::IssueNumber(7), TicketRef::IssueNumber(108),
    ]);
    assert_eq!(extract_ticket_refs("", "Ticket: AB-2\nTicket: AB-1", ""), vec![
        TicketRef::TicketKey("AB-1".into()), TicketRef::TicketKey("AB-2".into()),
    ]);
}

#[test]
fn malformed_signals_are_ignored_without_panics() {
    for branch in ["codetether/ticket-eng-42\n", "codetether/ticket-eng-42/extra", "codetether/ticket-é-1", "other/eng-42"] {
        assert!(extract_ticket_refs(branch, "", "").is_empty());
    }
    for line in ["Ticket: ENG-01", "Ticket: ENG-0", "Ticket: E-1", "Ticket: ENG-1\0",
        "CodeTether-Ticket-ID: 550e8400_e29b-41d4-a716-446655440000", "CodeTether-Ticket-ID: é",
        "Closes #0", "Fixes #-1", "Resolves #+1", "Closes #18446744073709551616", "Closes #1 extra"] {
        assert!(extract_ticket_refs("", line, "").is_empty(), "{line:?}");
    }
    assert_eq!(extract_ticket_refs("bad\0", "Fixes #18446744073709551615", ""), vec![TicketRef::IssueNumber(u64::MAX)]);
}

#[test]
fn trailers_roundtrip_and_reject_invalid_inputs() {
    let trailers = format_pr_trailers("ENG-42", &UUID.to_uppercase(), Some(108)).unwrap();
    assert_eq!(trailers, format!("Ticket: ENG-42\nCodeTether-Ticket-ID: {UUID}\nCloses #108"));
    assert_eq!(extract_ticket_refs("", "", &trailers), vec![TicketRef::TicketKey("ENG-42".into()), TicketRef::TicketUuid(UUID.into()), TicketRef::IssueNumber(108)]);
    assert_eq!(format_pr_trailers("ENG-42", UUID, None).unwrap(), format!("Ticket: ENG-42\nCodeTether-Ticket-ID: {UUID}"));
    for (key, uuid, issue) in [("eng-42", UUID, None), ("ENG-42", "bad", None), ("ENG-42", UUID, Some(0))] {
        assert!(format_pr_trailers(key, uuid, issue).is_none());
    }
}

#[test]
fn echo_roundtrip_boundaries_and_rejection() {
    for id in ["event-123".to_string(), "x".repeat(128), "é".repeat(128)] {
        let marker = format_echo_marker(&id).unwrap();
        assert_eq!(extract_echo_marker(&format!("before {marker} after")), Some(id));
    }
    for id in ["".to_string(), " ".into(), "x".repeat(129), "a\nb".into(), "a\0b".into(), "a\u{7f}b".into(), "a-->b".into()] {
        assert!(format_echo_marker(&id).is_none(), "{id:?}");
    }
    for body in ["", "<!-- codetether-event: -->", "<!-- codetether-event:x", "<!-- codetether-event:a\nb -->", "<!-- codetether-event:a\0b -->"] {
        assert_eq!(extract_echo_marker(body), None);
    }
    assert_eq!(extract_echo_marker("<!-- codetether-event:  abc  -->"), Some("abc".into()));
    let padded = format_echo_marker(" e1 ").unwrap();
    assert_eq!(extract_echo_marker(&padded), Some("e1".into()));
    let boundary = format!(" {} ", "x".repeat(126));
    assert_eq!(extract_echo_marker(&format_echo_marker(&boundary).unwrap()), Some("x".repeat(126)));
    assert!(format_echo_marker(&format!(" {} ", "x".repeat(127))).is_none());
    assert_eq!(extract_echo_marker(&format!("<!-- codetether-event:{} -->", "x".repeat(129))), None);
    assert_eq!(extract_echo_marker("<!-- codetether-event: --> <!-- codetether-event:good -->"), Some("good".into()));
}