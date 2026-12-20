//! Real parser tests; run after the separate module-wiring step permits tests.
//! Example: `assert!(super::routes::parse_route("/v1/tickets/ENG-1").is_some());`
use super::{query_repo::parse_filters, routes::{parse_route, TicketRoute}};

#[test]
fn routes_cover_every_supported_resource() {
    for (path, expected) in [
        ("/v1/boards/ENG/tickets", TicketRoute::BoardTickets("ENG".into())),
        ("/v1/tickets/ENG-1", TicketRoute::Detail("ENG-1".into())),
        ("/v1/tickets/ENG-1/transition", TicketRoute::Transition("ENG-1".into())),
        ("/v1/tickets/ENG-1/dependencies", TicketRoute::Dependencies("ENG-1".into())),
        ("/v1/tickets/ENG-1/dependencies/ENG-2", TicketRoute::DependencyItem("ENG-1".into(), "ENG-2".into())),
        ("/v1/tickets/ENG-1/comments", TicketRoute::Comments("ENG-1".into())),
    ] { assert_eq!(parse_route(path), Some(expected), "{path}"); }
}
#[test]
fn reserved_and_malformed_routes_do_not_match() {
    for suffix in ["claim", "heartbeat", "release", "handoff", "forgejo-links", "unknown"] {
        assert_eq!(parse_route(&format!("/v1/tickets/ENG-1/{suffix}")), None);
    }
    for path in ["/v1/boards/ENG/tickets/claim-next", "/v1/tickets/", "/v1/tickets/../comments", "/v1/tickets/ENG-1/", "/v1/tickets/a%2Fb", "/v1/tickets/%00", "/v1/tickets/%252f", "/v1/tickets/ENG-1?x=1", "/v1/tickets/ENG-1/dependencies/", "/v1/boards//tickets"] {
        assert_eq!(parse_route(path), None, "{path}");
    }
    assert_eq!(parse_route("/v1/tickets/ENG%2D1"), Some(TicketRoute::Detail("ENG-1".into())));
}
#[test]
fn filter_defaults_and_all_options() {
    let defaults = parse_filters(None).unwrap();
    assert_eq!(defaults[5].as_deref(), Some("100"));
    assert!(defaults[..5].iter().all(Option::is_none));
    let filters = parse_filters(Some("category=ready&label=bug+fix&target_agent_name=agent%2B1&priority=0&claimable_only=true&limit=200")).unwrap();
    assert_eq!(filters, ["ready", "bug fix", "agent+1", "0", "true", "200"].map(|v| Some(v.into())));
    for limit in ["1", "200"] { assert!(parse_filters(Some(&format!("limit={limit}"))).is_ok()); }
    for priority in ["0", "4"] { assert!(parse_filters(Some(&format!("priority={priority}"))).is_ok()); }
    assert!(parse_filters(Some("claimable_only=false&label=%E2%9C%93")).is_ok());
}
#[test]
fn invalid_filters_fail_closed() {
    for query in ["limit=0", "limit=201", "limit=-1", "limit=1.0", "limit=999999999999999999999", "priority=5", "priority=-1", "priority=x", "category=unknown", "claimable_only=1", "claimable_only=True", "limit=1&limit=2", "limit=1&%6Cimit=2", "unknown=1", "label=%", "label=%FF", "label=%00", "label=", "limit", "target_agent_name="] {
        assert!(parse_filters(Some(query)).is_err(), "{query}");
    }
}
#[test]
fn mutable_payloads_validate_before_sql() {
    use super::{integer, strings, text};
    use crate::json::{self, Value};
    let Value::Object(o) = json::parse(r#"{"version":2,"names":["x"],"text":"ok"}"#).unwrap() else { panic!() };
    assert_eq!(integer(&o, "version").unwrap(), 2);
    assert_eq!(strings(&o, "names").unwrap(), vec!["x"]);
    assert_eq!(text(&o, "text").unwrap(), "ok");
    let Value::Object(o) = json::parse(r#"{"version":2.0,"names":[1],"text":null}"#).unwrap() else { panic!() };
    assert!(integer(&o, "version").is_err());
    assert!(strings(&o, "names").is_err());
    assert!(text(&o, "text").is_err());
}