//! Forgejo link route recognition without claiming other ticket subresources.
//! Examples assume the separately owned PostgreSQL module-registration step.
//! Example: `use codetether_api::postgres::ticket_forgejo::routes::parse_links_route;`
/// Match one nonempty, slash-free ticket identifier with no control characters.
/// ```rust
/// use codetether_api::postgres::ticket_forgejo::routes::parse_links_route;
/// assert_eq!(parse_links_route("/v1/tickets/ENG-1/forgejo-links"), Some("ENG-1".into()));
/// assert!(parse_links_route("/v1/tickets/a/b/forgejo-links").is_none());
/// ```
pub fn parse_links_route(path: &str) -> Option<String> {
    let id = path.strip_prefix("/v1/tickets/")?.strip_suffix("/forgejo-links")?;
    (!id.is_empty() && !id.contains('/') && !id.chars().any(char::is_control)).then(|| id.to_owned())
}