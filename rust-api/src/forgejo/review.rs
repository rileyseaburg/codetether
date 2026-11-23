//! Legacy review verdict precedence, implemented without a regex dependency.
//! This parses worker evidence; it does not grant merge permission by itself.
pub fn verdict(result: &str) -> Option<&'static str> {
    let upper = result.to_uppercase();
    let mut explicit = None;
    for (offset, _) in upper.char_indices() {
        let rest = &upper[offset..];
        let label = if let Some(after) = rest.strip_prefix("FINAL") {
            if after.starts_with(space) {
                strip_label(
                    after.trim_start_matches(space),
                    &["VERDICT", "RESPONSE", "STATUS"],
                )
            } else {
                None
            }
        } else {
            strip_label(rest, &["VERDICT", "STATUS"])
        };
        if let Some(after) = label {
            let after = after.trim_start_matches(space);
            let after = after
                .strip_prefix(':')
                .unwrap_or(after)
                .trim_start_matches(space);
            if let Some(v) = leading(after.trim_start_matches('*').trim_start_matches(space)) {
                explicit = Some(v);
            }
        }
    }
    if explicit.is_some() {
        return explicit;
    }
    let mut lines = None;
    for (offset, _) in upper.char_indices() {
        if (offset == 0 || upper.as_bytes()[offset - 1] == b'\n')
            && let Some(v) = leading(
                upper[offset..]
                    .trim_start_matches(space)
                    .trim_start_matches('*')
                    .trim_start_matches(space),
            )
        {
            lines = Some(v);
        }
    }
    if lines.is_some() {
        return lines;
    }
    if upper.contains("CHANGES_REQUESTED") {
        return Some("CHANGES_REQUESTED");
    }
    for (offset, _) in upper.match_indices("BLOCKED") {
        let boundary = offset == 0 || !upper[..offset].chars().next_back().is_some_and(word);
        if boundary
            && upper[offset + 7..]
                .trim_start_matches(space)
                .starts_with(':')
        {
            return Some("BLOCKED");
        }
    }
    upper.contains("APPROVED").then_some("APPROVED")
}
fn space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}
fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
fn strip_label<'a>(text: &'a str, labels: &[&str]) -> Option<&'a str> {
    labels.iter().find_map(|label| text.strip_prefix(label))
}
fn leading(text: &str) -> Option<&'static str> {
    ["APPROVED", "CHANGES_REQUESTED", "BLOCKED"]
        .into_iter()
        .find(|v| {
            text.strip_prefix(v)
                .is_some_and(|after| !after.chars().next().is_some_and(word))
        })
}
#[cfg(test)]
mod tests {
    use crate::json::{self, Value};
    #[test]
    fn matches_python_reference_fixtures() {
        let Value::Array(rows) =
            json::parse(include_str!("../../tests/fixtures/review_verdicts.json")).unwrap()
        else {
            panic!()
        };
        for row in rows {
            let Value::Object(row) = row else { panic!() };
            let Value::String(input) = &row["input"] else {
                panic!()
            };
            let actual = super::verdict(input).map_or(Value::Null, |v| Value::String(v.into()));
            assert_eq!(actual, row["verdict"], "{input:?}");
        }
    }
}
