//! Legacy queue recency preference; priority always takes precedence.

/// Bind a boolean parameter rather than interpolating configuration into SQL.
pub(crate) fn parameter() -> &'static str {
    parse(std::env::var("CODETETHER_TASK_CLAIM_ORDER").ok().as_deref())
}

fn parse(value: Option<&str>) -> &'static str {
    if value.is_some_and(|value| value.trim().eq_ignore_ascii_case("oldest")) {
        "true"
    } else {
        "false"
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn queue_order_matches_legacy_settings() {
        for value in [None, Some(""), Some("newest"), Some("unexpected")] {
            assert_eq!(parse(value), "false");
        }
        for value in ["oldest", "OLDEST", " oldest "] {
            assert_eq!(parse(Some(value)), "true");
        }
    }
}
