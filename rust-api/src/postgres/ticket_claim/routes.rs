//! Claim-only routes. Example: `use codetether_api::postgres::ticket_claim::routes::ClaimRoute;`
/// One lease operation. Example: `let r = codetether_api::postgres::ticket_claim::routes::ClaimRoute::Claim("ENG-1".into());`
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaimRoute {
    /// Next eligible ticket. Example: `ClaimRoute::ClaimNext("ENG".into())`.
    ClaimNext(String),
    /// Specific ticket. Example: `ClaimRoute::Claim("ENG-1".into())`.
    Claim(String),
    /// Renew lease. Example: `ClaimRoute::Heartbeat("ENG-1".into())`.
    Heartbeat(String),
    /// Relinquish lease. Example: `ClaimRoute::Release("ENG-1".into())`.
    Release(String),
    /// Transfer work. Example: `ClaimRoute::Handoff("ENG-1".into())`.
    Handoff(String),
}
/// Parse exact paths without queries, trailing slashes or unsafe segments.
/// ```rust
/// use codetether_api::postgres::ticket_claim::routes::{parse_route, ClaimRoute};
/// assert_eq!(parse_route("/v1/tickets/ENG-1/claim"), Some(ClaimRoute::Claim("ENG-1".into())));
/// ```
pub fn parse_route(path: &str) -> Option<ClaimRoute> {
    let p: Vec<_> = path.split('/').collect();
    let segment = |s: &str| (!s.is_empty() && s.len()<=1024 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b,b'-'|b'_'))).then(|| s.to_owned());
    match p.as_slice() {
        ["","v1","boards",id,"tickets","claim-next"] => Some(ClaimRoute::ClaimNext(segment(id)?)),
        ["","v1","tickets",id,"claim"] => Some(ClaimRoute::Claim(segment(id)?)),
        ["","v1","tickets",id,"heartbeat"] => Some(ClaimRoute::Heartbeat(segment(id)?)),
        ["","v1","tickets",id,"release"] => Some(ClaimRoute::Release(segment(id)?)),
        ["","v1","tickets",id,"handoff"] => Some(ClaimRoute::Handoff(segment(id)?)),
        _ => None,
    }
}