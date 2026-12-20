//! Project signed Forgejo deliveries onto board tickets.
use crate::{forgejo::{board_correlation::{extract_ticket_refs, TicketRef}, board_projection::parse_slash_command, webhook}, http::Request, json::{self, Value}, postgres::{execution_claim::{self, Error}, usage::Config, Transaction, ticket_forgejo::repo::find_ticket_ids_for_pr}};
use super::{apply_command, apply_pr, apply_review};
/// Apply one signed webhook projection in a tenant-scoped transaction.
/// ```no_run
/// # use codetether_api::{http::Request, postgres::{usage::Config, forgejo_board_sync::webhook_bridge::project_signed_webhook}};
/// # fn example(db: &Config, request: &Request) {
/// let _ = project_signed_webhook(db, "tenant", "owner/repo", request);
/// # }
/// ```
pub fn project_signed_webhook(database: &Config, tenant_id: &str, expected_repo: &str, request: &Request) -> Result<usize, Error> {
    if !crate::postgres::boards::enabled() { return Ok(0); }
    let event = webhook::header(request, &["x-forgejo-event", "x-gitea-event"]).map_err(|_| Error::Invalid)?;
    let Value::Object(root) = json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?).map_err(|_| Error::Invalid)? else { return Err(Error::Invalid) };
    let repo = match root.get("repository") { Some(Value::Object(v)) => v.get("full_name").and_then(|x| match x { Value::String(s) => Some(s.as_str()), _ => None }), _ => None };
    if repo != Some(expected_repo) { return Ok(0); }
    let dedupe = crate::hash::sha256(&request.body).iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut c = database.connect().map_err(|_| Error::Unavailable)?;
    execution_claim::command(&mut c, "BEGIN ISOLATION LEVEL READ COMMITTED", Transaction::InTransaction)?;
    let result = (|| {
        c.query("SET LOCAL statement_timeout='15s'", &[]).map_err(|_| Error::Unavailable)?;
        execution_claim::one(&mut c, "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))", &[Some(tenant_id)])?;
        let mut updated = Vec::new();
        match event {
            "pull_request" | "pull_request_sync" => if let Some(p) = crate::forgejo::board_projection::parse_pr_event(&root) { updated.extend(apply_pr::apply_pr_projection(&mut c, tenant_id, &p, &dedupe)?); },
            "pull_request_review" => if let Some(p) = crate::forgejo::board_projection::parse_review_event(&root) { updated.extend(apply_review::apply_review_projection(&mut c, tenant_id, &p, &dedupe)?); },
            "status" => if let Some(p) = crate::forgejo::board_projection::parse_status_event(&root) { updated.extend(apply_review::apply_status_projection(&mut c, tenant_id, &p, &dedupe)?); },
            "issue_comment" => {
                let body = match root.get("comment") { Some(Value::Object(c)) => c.get("body").and_then(|v| match v { Value::String(s) => Some(s.as_str()), _ => None }), _ => None };
                if let Some((body, cmd)) = body.and_then(|b| parse_slash_command(b).map(|cmd| (b, cmd))) {
                    let mut targets = Vec::new();
                    for reference in extract_ticket_refs("", "", body) {
                        match reference {
                            TicketRef::TicketKey(k) | TicketRef::TicketUuid(k) => targets.push(k),
                            TicketRef::IssueNumber(n) => targets.extend(find_ticket_ids_for_pr(&mut c, tenant_id, expected_repo, n)?),
                        }
                    }
                    if targets.is_empty() {
                        let number = match root.get("issue") { Some(Value::Object(i)) => i.get("number").and_then(|v| match v { Value::Number(n) => n.as_str().parse::<u64>().ok(), _ => None }), _ => None };
                        if let Some(n) = number { targets.extend(find_ticket_ids_for_pr(&mut c, tenant_id, expected_repo, n)?); }
                    }
                    targets.sort(); targets.dedup();
                    for key in targets { if let Some(ticket) = apply_command::apply_slash_command(&mut c, tenant_id, &key, &cmd, &dedupe)? { updated.push(ticket); } }
                }
            }
            _ => {}
        }
        Ok(updated)
    })();
    let updated = match result { Ok(v) => v, Err(e) => { let _ = execution_claim::command(&mut c, "ROLLBACK", Transaction::Idle); return Err(e); } };
    execution_claim::command(&mut c, "COMMIT", Transaction::Idle)?;
    let mut boards = std::collections::BTreeSet::new();
    for ticket in &updated { if let Some(Value::String(id)) = ticket.get("board_id") { boards.insert(id.clone()); } }
    for board in boards { crate::postgres::board_events_http::publish::broadcast_recent(database, tenant_id, &board); }
    Ok(updated.len())
}