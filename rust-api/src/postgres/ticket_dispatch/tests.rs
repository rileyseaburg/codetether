//! Route behavior tests; example: `assert!(super::http::recognizes("/v1/tickets/ENG-1/dispatch"));`
use super::{http, prompt_http};
#[test]
fn accepts_uuid_and_ticket_key(){for key in ["01234567-89ab-cdef-0123-456789abcdef","ENG-17"]{let path=format!("/v1/tickets/{key}/dispatch");assert_eq!(http::parse_route(&path).as_deref(),Some(key));assert!(http::recognizes(&path));}}
#[test]
fn rejects_non_dispatch_paths(){for path in ["/v1/tickets/ENG-1","/v1/tickets/ENG-1/claim","/v1/tickets/ENG-1/dispatch/extra","/v1/tickets//dispatch","/v1/tickets/ENG-1/dispatch?x=1","/v1/tickets/../dispatch","/v1/tickets/a\nb/dispatch"]{assert_eq!(http::parse_route(path),None);assert!(!http::recognizes(path));}}
#[test]
fn prompt_route_boundaries(){assert_eq!(prompt_http::parse_route("/v1/boards/SAMPLE/prompt").as_deref(),Some("SAMPLE"));assert!(prompt_http::recognizes("/v1/boards/SAMPLE/prompt"));for p in ["/v1/boards/../prompt","/v1/boards//prompt","/v1/boards/SAMPLE/prompt?x=1","/v1/tickets/SAMPLE-1/prompt"]{assert_eq!(prompt_http::parse_route(p),None);assert!(!prompt_http::recognizes(p));}}