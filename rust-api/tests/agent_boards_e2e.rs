//! BRD-17B: real public board workflow contracts and loopback SSE; no mocks or database writes.
#![cfg(unix)]
use codetether_api::{boards::{WorkflowCategory as Category, automation::TriggerEvent, guardrails::*, keys::*},
    forgejo::{board_correlation::*, board_outbound::*, board_projection::*, merge_gate::{self, Evidence}},
    http::{self, board_streams::BoardStreams, events::EventStream}, json::{self, Object, Value},
    postgres::{board_reaper::{reaper::expired_lease_target, task_sync::is_terminal_task_status}, forgejo_board_sync::target_category_for_pr, mcp_boards}};
use std::{io::{Read, Write}, net::{TcpListener, TcpStream}, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::{Duration, SystemTime}};
fn object(text: &str) -> Object { let Value::Object(o) = json::parse(text).unwrap() else { panic!("expected object") }; o }
fn receive(stream: EventStream) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap(); let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false)); let shutdown = stop.clone();
    let pending = Mutex::new(Some(stream.with_deadline(SystemTime::now() + Duration::from_secs(2)).unwrap()));
    let server = std::thread::spawn(move || http::serve(listener, http::ServerConfig::default(), shutdown,
        move |_| http::Outgoing::Events(pending.lock().unwrap().take().unwrap())).unwrap());
    let mut socket = TcpStream::connect(address).unwrap(); socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    socket.write_all(b"GET /events HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut response = String::new(); let result = socket.read_to_string(&mut response);
    stop.store(true, Ordering::Release); server.join().unwrap(); result.unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n")); assert!(response.contains("Content-Type: text/event-stream\r\n"));
    response.split_once("\r\n\r\n").unwrap().1.into()
}
#[test]
fn planner_to_pr_review_merge_pipeline() {
    assert!(validate_board_key("ENG")); assert_eq!(format_ticket_key("ENG", 42).as_deref(), Some("ENG-42"));
    assert_eq!(parse_ticket_key("ENG-42"), Some(("ENG", 42))); assert!(parse_ticket_key("ENG-042").is_none());
    let limits = BoardLimits { max_spawn_depth: 2, max_children_per_ticket: 3 };
    assert_eq!(validate_spawn(Some(1), 0, limits), Ok(2)); assert!(validate_spawn(Some(2), 0, limits).is_err());
    let branch = branch_for_ticket("ENG-42").unwrap(); assert_eq!(branch, "codetether/ticket-eng-42");
    let body = format_ticket_pr_body("Implementation", "ENG-42", "550e8400-e29b-41d4-a716-446655440000", Some(42)).unwrap();
    assert!(body.contains("Ticket: ENG-42")); assert!(body.contains("Closes #42"));
    assert_eq!(decide_pr_action("ENG-42", Some(108)), Some(PrAction::ReuseExisting(108)));
    assert_eq!(decide_pr_action("ENG-42", None), Some(PrAction::CreateBranch(branch.clone())));
    let mut payload = object(r#"{"action":"opened","repository":{"full_name":"org/repo"},"pull_request":{"number":108,"state":"open","merged":false,"head":{"ref":"","sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}}"#);
    let Value::Object(mut pr) = payload.remove("pull_request").unwrap() else { panic!() };
    pr.insert("head".into(), Value::Object(object(&format!(r#"{{"ref":"{branch}","sha":"{}"}}"#, "a".repeat(40))))); pr.insert("body".into(), Value::String(body));
    payload.insert("pull_request".into(), Value::Object(pr));
    let opened = parse_pr_event(&payload).unwrap(); assert_eq!(target_category_for_pr(opened.remote_state, opened.is_draft), Some(Category::InReview));
    assert!(opened.refs.contains(&TicketRef::TicketKey("ENG-42".into())));
    let comment = format_mirrored_comment("review-108", "Please revise").unwrap(); assert_eq!(extract_echo_marker(&comment).as_deref(), Some("review-108"));
    payload.insert("review".into(), Value::Object(Object::from([("state".into(), Value::String("REQUEST_CHANGES".into())), ("body".into(), Value::String(comment))])));
    let review = parse_review_event(&payload).unwrap(); assert_eq!(review.verdict, "changes_requested"); assert!(review.is_echo);
    assert_eq!(review.trigger, Some(TriggerEvent::ForgejoReviewChangesRequested));
    payload.insert("action".into(), Value::String("closed".into()));
    let Value::Object(mut pr) = payload.remove("pull_request").unwrap() else { panic!() }; pr.insert("merged".into(), Value::Bool(true)); payload.insert("pull_request".into(), Value::Object(pr));
    let merged = parse_pr_event(&payload).unwrap(); assert_eq!(target_category_for_pr(merged.remote_state, merged.is_draft), Some(Category::Done));
    let pr = object(r#"{"number":108,"state":"open","merged":false,"mergeable":true,"head":{"ref":"codetether/issue-42","sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","repo":{"full_name":"org/repo"}},"base":{"ref":"main"}}"#);
    let repo = object(r#"{"full_name":"org/repo","default_branch":"main","allow_merge_commits":true}"#);
    let native = object(r#"{"id":7,"issue_index":42,"operation":"fix","status":"completed","branch":"codetether/issue-42"}"#);
    let checks = [object(r#"{"context":"CI","status":"success"}"#)]; let required = ["CI".into()];
    let evidence = Evidence { repository: "org/repo", number: 108, issue: 42, native_task: 7, pr: &pr, repository_settings: &repo, native_request: &native, checks: &checks, reviews: &[], native_owner: true };
    assert_eq!(evaluate_board_merge_gate(false, &evidence, &required), Err("board-auto-merge-disabled"));
    let expected = merge_gate::evaluate(&evidence, &required); assert!(expected.is_ok()); assert_eq!(evaluate_board_merge_gate(true, &evidence, &required), expected);
    assert_eq!(evaluate_board_merge_gate(true, &evidence, &[]), merge_gate::evaluate(&evidence, &[]));
}
#[test]
fn board_sse_cursor_replay_and_tenant_isolation() {
    let bus = BoardStreams::new(2, 1, 2).unwrap();
    for tenant in ["t-a", "t-b"] { for seq in 1..=3 { assert_eq!(bus.publish(tenant, "board-1", seq, "change", &Value::String(tenant.into())), Ok(0)); } }
    let a = bus.subscribe("t-a", "board-1", Some(1)).unwrap(); let b = bus.subscribe("t-b", "board-1", Some(1)).unwrap();
    assert_eq!(bus.publish("t-a", "board-1", 4, "change", &Value::String("t-a".into())), Ok(1));
    assert_eq!(bus.publish("t-b", "board-1", 4, "change", &Value::String("t-b".into())), Ok(1));
    for (tenant, stream) in [("t-a", a), ("t-b", b)] {
        let expected: String = (2..=4).map(|seq| format!("event: change\nid: {seq}\ndata: \"{tenant}\"\n\n")).collect();
        assert_eq!(receive(stream), expected);
    }
}
#[test]
fn mcp_tool_catalog_and_reaper_policy() {
    let definitions = mcp_boards::definitions(); assert_eq!(mcp_boards::TOOL_NAMES.len(), 13); assert_eq!(definitions.len(), 13);
    for name in mcp_boards::TOOL_NAMES {
        let matches: Vec<_> = definitions.iter().filter_map(|v| match v { Value::Object(o) if o.get("name") == Some(&Value::String((*name).into())) => Some(o), _ => None }).collect();
        assert_eq!(matches.len(), 1); let Some(Value::Object(schema)) = matches[0].get("inputSchema") else { panic!("missing schema for {name}") };
        assert_eq!(schema.get("additionalProperties"), Some(&Value::Bool(false)));
    }
    assert_eq!(expired_lease_target(2, 3), (Category::Ready, None)); assert_eq!(expired_lease_target(3, 3), (Category::Blocked, Some("max_attempts_exceeded")));
    for state in ["completed", "failed", "cancelled", "rejected"] { assert!(is_terminal_task_status(state)); }
    for state in ["pending", "running", "unknown"] { assert!(!is_terminal_task_status(state)); }
}