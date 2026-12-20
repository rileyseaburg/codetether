//! Direct, non-mocked validation tests; example: `validate_repo_slug("owner/repo")`.
use super::{routes::parse_links_route, validate_link_body, validate_repo_slug};
use crate::json::{self, Object, Value};

#[test]
fn repository_slug_boundaries() {
    for slug in ["owner/repo", "O_1/R.e-p_o", &format!("{}/{}", "a".repeat(128), "b".repeat(128))] {
        assert!(validate_repo_slug(slug), "{slug:?}");
    }
    for slug in ["", "owner", "/repo", "owner/", "a/b/c", "../repo", "a/b..c", "a b/c", "a/é", "a/b\n", "a/\0b", "a/\u{7f}", &format!("{}/b", "a".repeat(129)), &format!("a/{}", "b".repeat(129))] {
        assert!(!validate_repo_slug(slug), "{slug:?}");
    }
}

#[test]
fn exact_links_routes() {
    for id in ["ENG-1", "01234567-89ab-cdef-0123-456789abcdef", "ticket_key"] {
        assert_eq!(parse_links_route(&format!("/v1/tickets/{id}/forgejo-links")), Some(id.into()));
    }
    for path in ["/v1/tickets//forgejo-links", "/v1/tickets/a/b/forgejo-links", "/v1/tickets/a\n/forgejo-links", "/v1/tickets/a\0/forgejo-links", "/v1/tickets/a\u{7f}/forgejo-links", "/v1/tickets/a/forgejo-links/", "/v1/tickets/a/forgejo-links?x=1", "/v1/boards/a/forgejo-links", "/v1/tickets/a", "v1/tickets/a/forgejo-links"] {
        assert!(parse_links_route(path).is_none(), "{path:?}");
    }
}

fn object(raw: &str) -> Object {
    let Value::Object(body) = json::parse(raw).unwrap() else { panic!("object expected") };
    body
}

#[test]
fn all_link_types_and_metadata_are_accepted() {
    for kind in ["issue", "pull_request", "branch", "commit"] {
        let mut body = object(r#"{"repository":"owner/repo","external_number":1,"branch_name":"topic","head_sha":"abc","base_branch":"main","external_url":"https://forge.example/o/r","remote_state":"open","is_draft":false,"mergeable":null,"ci_state":"unknown","ci_checks":[],"review_verdict":"pending","merge_commit_sha":null}"#);
        body.insert("link_type".into(), Value::String(kind.into()));
        assert!(validate_link_body(&body).is_ok());
    }
    for (key, values) in [("remote_state", vec!["open", "draft", "closed", "merged", "deleted"]), ("ci_state", vec!["unknown", "pending", "success", "failure", "error"]), ("review_verdict", vec!["pending", "approved", "changes_requested", "blocked"])] {
        for value in values {
            let mut body = object(r#"{"repository":"o/r","link_type":"issue"}"#);
            body.insert(key.into(), Value::String(value.into()));
            assert!(validate_link_body(&body).is_ok());
        }
    }
}

#[test]
fn malformed_fields_are_rejected_before_sql() {
    assert!(validate_link_body(&Object::new()).is_err());
    for (key, raw) in [("repository", "null"), ("repository", "\"a/..\""), ("link_type", "\"tag\""), ("link_type", "null"), ("tenant_id", "\"other\""), ("ticket_id", "\"other\""), ("external_number", "0"), ("external_number", "-1"), ("external_number", "1.5"), ("external_number", "\"1\""), ("external_number", "9223372036854775808"), ("branch_name", "true"), ("head_sha", "\"a\\u0000b\""), ("base_branch", "42"), ("external_url", "[]"), ("merge_commit_sha", "{}"), ("remote_state", "\"bad\""), ("remote_state", "null"), ("is_draft", "null"), ("is_draft", "\"false\""), ("mergeable", "1"), ("ci_state", "\"bad\""), ("ci_checks", "{}"), ("ci_checks", "null"), ("review_verdict", "\"bad\"")] {
        let mut body = object(r#"{"repository":"o/r","link_type":"issue"}"#);
        body.insert(key.into(), json::parse(raw).unwrap());
        assert!(validate_link_body(&body).is_err(), "{key}={raw}");
    }
}

#[test]
fn nullable_fields_and_bigint_boundary() {
    let mut body = object(r#"{"repository":"o/r","link_type":"branch","external_number":9223372036854775807}"#);
    assert!(validate_link_body(&body).is_ok());
    for key in ["external_number", "branch_name", "head_sha", "base_branch", "external_url", "mergeable", "merge_commit_sha"] { body.insert(key.into(), Value::Null); }
    assert!(validate_link_body(&body).is_ok());
}