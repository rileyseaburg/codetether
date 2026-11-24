//! Fetch independent Forgejo evidence before trusting remediation author claims.
use super::{
    remediation::Request,
    remediation_provenance::{self, Key},
};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    Invalid,
    Unavailable,
    Conflict,
    Provenance,
}

/// Evidence from a successful verification, bound to the exact request and
/// gateway. This is a point-in-time observation, not permanent authorization.
#[derive(Debug)]
pub struct Proof {
    receipt: Value,
}
impl Proof {
    pub fn receipt(&self) -> &Value {
        &self.receipt
    }
}

/// The caller owns the repository, gateway, tenant and key configuration.
/// Authorization is rechecked around each read. No payload URL is followed.
pub fn verify(
    client: &LocalClient,
    repository: &str,
    tenant: &str,
    request: &Request,
    key: &Key<'_>,
    mut authorize: impl FnMut() -> Result<(), Error>,
) -> Result<Proof, Error> {
    if repository != request.repository() || tenant != key.tenant {
        return Err(Error::Forbidden);
    }
    if !request.has_bound_conversation() {
        return Err(Error::Conflict);
    }
    let claims = request.claimed_metadata();
    let login = text(&claims, "forgejo_author_login")?;
    if !text(&claims, "git_signer")?.eq_ignore_ascii_case(&format!("forgejo:{login}")) {
        return Err(Error::Conflict);
    }
    let root = format!("/api/v1/repos/{repository}");
    let path = format!("{root}/pulls/{}", request.pull_request());
    let read =
        |path: &str, authorize: &mut dyn FnMut() -> Result<(), Error>| -> Result<Object, Error> {
            authorize()?;
            let response = client.get_json(path).map_err(|_| Error::Unavailable)?;
            authorize()?;
            if response.status != 200 {
                return Err(Error::Unavailable);
            }
            let Value::Object(row) =
                json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Invalid)?)
                    .map_err(|_| Error::Invalid)?
            else {
                return Err(Error::Invalid);
            };
            Ok(row)
        };
    let check_pr = |row: &Object| -> Result<(), Error> {
        if row.get("number") != Some(&request.pull_request().into())
            || text(row, "state")? != "open"
            || row.get("merged") != Some(&Value::Bool(false))
            || !text(child(row, "head")?, "sha")?.eq_ignore_ascii_case(request.head())
            || !text(child(row, "user")?, "login")?.eq_ignore_ascii_case(login)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    };
    check_pr(&read(&path, &mut authorize)?)?;
    let commit = read(
        &format!(
            "{root}/git/commits/{}?stat=false&files=false&verification=true",
            request.head()
        ),
        &mut authorize,
    )?;
    if !text(&commit, "sha")?.eq_ignore_ascii_case(request.head()) {
        return Err(Error::Conflict);
    }
    let detail = child(&commit, "commit")?;
    let signature = child(detail, "verification")?;
    if signature.get("verified") != Some(&Value::Bool(true))
        || !text(child(signature, "signer")?, "username")?.eq_ignore_ascii_case(login)
    {
        return Err(Error::Conflict);
    }
    remediation_provenance::verify(text(detail, "message")?, request, tenant, key)
        .map_err(|_| Error::Provenance)?;
    // Detect a head change or PR closure while fetching the immutable commit.
    check_pr(&read(&path, &mut authorize)?)?;
    Ok(Proof {
        receipt: Value::Object(Object::from([
            ("request".into(), request.to_value()),
            ("tenant".into(), Value::String(tenant.into())),
            ("key_id".into(), Value::String(key.id.into())),
            (
                "gateway".into(),
                Value::String(client.address().to_string()),
            ),
            (
                "forgejo_signer".into(),
                Value::String(login.to_ascii_lowercase()),
            ),
        ])),
    })
}
fn text<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    match row.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn child<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
