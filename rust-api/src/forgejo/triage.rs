//! Bounded triage evidence and verdict parsing. A verdict is not closure authority.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{collections::BTreeSet, net::SocketAddr, time::Duration};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
    Limit,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Proceed,
    Duplicate { number: u64 },
    NotNeeded { reason: String },
}
/// Use the last recognized verdict line. Missing/malformed duplicate targets
/// continue review; limits/errors must never be interpreted as permission to close.
pub fn parse(result: &str) -> Result<Decision, Error> {
    if result.len() > 1024 * 1024 {
        return Err(Error::Limit);
    }
    let mut decision = Decision::Proceed;
    for line in result.lines() {
        let line = line.trim();
        let Some(prefix) = line.get(..18) else {
            continue;
        };
        if !prefix.eq_ignore_ascii_case("CODETETHER_TRIAGE:") {
            continue;
        }
        let value = line[18..].trim_start();
        for word in ["proceed", "duplicate", "not_needed"] {
            if !value
                .get(..word.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(word))
            {
                continue;
            }
            let rest = &value[word.len()..];
            if rest
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
            {
                continue;
            }
            let rest = rest.trim();
            decision = match word {
                "proceed" => Decision::Proceed,
                "not_needed" => Decision::NotNeeded {
                    reason: rest.chars().take(300).collect(),
                },
                _ => {
                    let number = rest
                        .match_indices('#')
                        .find_map(|(offset, _)| {
                            let digits = rest[offset + 1..]
                                .bytes()
                                .take_while(u8::is_ascii_digit)
                                .count();
                            (digits > 0).then(|| &rest[offset + 1..offset + 1 + digits])
                        })
                        .and_then(|digits| digits.parse::<u64>().ok());
                    match number.filter(|n| *n > 0 && *n <= i64::MAX as u64) {
                        Some(number) => Decision::Duplicate { number },
                        None => Decision::Proceed,
                    }
                }
            };
            break;
        }
    }
    Ok(decision)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    PullRequest,
    Issue,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Candidate {
    pub number: u64,
    pub title: String,
    pub branch: String,
    pub kind: Kind,
}
pub struct Client {
    http: LocalClient,
    root: String,
}
impl Client {
    pub fn new(address: SocketAddr, repository: &str, token: &str) -> Result<Self, Error> {
        super::owner_identity::identities(repository, 1, &"0".repeat(40))
            .map_err(|_| Error::Invalid)?;
        let (owner, repo) = repository.split_once('/').ok_or(Error::Invalid)?;
        Ok(Self {
            http: LocalClient::new(address, Duration::from_secs(30))
                .map_err(|_| Error::Invalid)?
                .with_token(token)
                .map_err(|_| Error::Invalid)?,
            root: format!(
                "/api/v1/repos/{}/{}",
                super::client::segment(owner),
                super::client::segment(repo)
            ),
        })
    }
    /// Match the existing bounded search: up to four pages of 50 per resource.
    /// These are suggestions, not an exhaustive inventory or ownership proof.
    pub fn similar(
        &self,
        issue: u64,
        title: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Vec<Candidate>, Error> {
        if issue == 0 || issue > i64::MAX as u64 || title.len() > 4096 || title.contains('\0') {
            return Err(Error::Invalid);
        }
        let target = super::related_pr::family_tokens(title)
            .into_iter()
            .collect::<BTreeSet<_>>();
        let mut scored = Vec::new();
        for (kind, query) in [
            (Kind::PullRequest, "pulls?state=open"),
            (Kind::Issue, "issues?state=open&type=issues"),
        ] {
            for page in 1..=4 {
                authorize()?;
                let response = self
                    .http
                    .get_json(&format!("{}/{query}&limit=50&page={page}", self.root))
                    .map_err(|_| Error::Unavailable)?;
                if response.status != 200 {
                    return Err(Error::Unavailable);
                }
                let Value::Array(rows) =
                    json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Invalid)?)
                        .map_err(|_| Error::Invalid)?
                else {
                    return Err(Error::Invalid);
                };
                if rows.len() > 50 {
                    return Err(Error::Limit);
                }
                let short = rows.len() < 50;
                for row in rows {
                    let Value::Object(row) = row else {
                        return Err(Error::Invalid);
                    };
                    let candidate = candidate(&row, kind)?;
                    if candidate.number == issue {
                        continue;
                    }
                    let words = super::related_pr::family_tokens(&candidate.title)
                        .into_iter()
                        .collect::<BTreeSet<_>>();
                    let intersection = target.intersection(&words).count();
                    if intersection == 0 {
                        continue;
                    }
                    let union = target.union(&words).count();
                    scored.push((intersection, union, candidate));
                }
                if short {
                    break;
                }
            }
        }
        // Compare exact rational Jaccard scores, with stable numeric tie breaking.
        scored.sort_by(|a, b| {
            (b.0 * a.1)
                .cmp(&(a.0 * b.1))
                .then_with(|| a.2.number.cmp(&b.2.number))
        });
        let mut seen = BTreeSet::new();
        Ok(scored
            .into_iter()
            .filter(|(_, _, c)| seen.insert(c.number))
            .take(15)
            .map(|(_, _, c)| c)
            .collect())
    }
}
fn field<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    match row.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn candidate(row: &Object, kind: Kind) -> Result<Candidate, Error> {
    let number = row
        .get("number")
        .and_then(super::client::number)
        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
        .ok_or(Error::Invalid)?;
    let title = field(row, "title")?;
    if title.len() > 4096 || title.contains('\0') {
        return Err(Error::Invalid);
    }
    let branch = match row.get("head") {
        None | Some(Value::Null) => "",
        Some(Value::Object(head)) => match head.get("ref") {
            None | Some(Value::Null) => "",
            Some(Value::String(s)) => s,
            _ => return Err(Error::Invalid),
        },
        _ => return Err(Error::Invalid),
    };
    if branch.len() > 1024 || branch.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    Ok(Candidate {
        number,
        title: title.into(),
        branch: branch.into(),
        kind,
    })
}
pub fn instructions(issue: u64, candidates: &[Candidate]) -> Result<String, Error> {
    if issue == 0 || issue > i64::MAX as u64 || candidates.len() > 15 {
        return Err(Error::Invalid);
    }
    let mut lines = Vec::new();
    for c in candidates {
        if c.number == 0
            || c.number > i64::MAX as u64
            || c.title.len() > 4096
            || c.title.contains('\0')
            || c.branch.len() > 1024
            || c.branch.chars().any(char::is_control)
        {
            return Err(Error::Invalid);
        }
        let kind = match c.kind {
            Kind::PullRequest => "PR",
            Kind::Issue => "Issue",
        };
        let branch = if c.branch.is_empty() {
            String::new()
        } else {
            format!(" (branch `{}`)", c.branch)
        };
        lines.push(format!(
            "- {kind} #{}{branch}: {}",
            c.number,
            c.title.chars().take(160).collect::<String>()
        ));
    }
    let listing = if lines.is_empty() {
        "- (no similar open pull requests or issues)".into()
    } else {
        lines.join("\n")
    };
    Ok(format!(
        "Triage before changing code. Issue #{issue} may duplicate open work or describe a log line that is not a defect.\n\nMost similar open pull requests and issues in this repository:\n{listing}\n\nDecide first, using the issue evidence, these items, and the code:\n- duplicate: an open PR or issue above already covers this same defect. Do not change code.\n- not_needed: the evidence is benign or expected behaviour (for example an informational or zero-failure report logged at error level) and no change is warranted. Do not change code.\n- proceed: real, uncovered work. Implement it as instructed below.\n\nEnd your final reply with exactly one line, for example:\nCODETETHER_TRIAGE: proceed\nCODETETHER_TRIAGE: duplicate #<number>\nCODETETHER_TRIAGE: not_needed <one-line reason>\n\n"
    ))
}
