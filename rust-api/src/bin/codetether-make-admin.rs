//! Administrative client for the native API; credentials are never command-line arguments.
use codetether_api::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{collections::BTreeSet, io::Read, process::ExitCode, time::Duration};
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("make-admin: {e}");
            ExitCode::FAILURE
        }
    }
}
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
fn object(bytes: &[u8]) -> Result<Object, &'static str> {
    match json::parse(std::str::from_utf8(bytes).map_err(|_| "invalid API response")?)
        .map_err(|_| "invalid API response")?
    {
        Value::Object(o) => Ok(o),
        _ => Err("invalid API response"),
    }
}
fn run() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--help"] {
        println!(
            "Usage: codetether-make-admin EMAIL REALM OPERATION_KEY\nRequires CODETETHER_API_ADDR (loopback IP:PORT) and CODETETHER_ADMIN_TOKEN_FILE. Uses an existing authorized administrator session; does not bootstrap access. Reuse the operation key for retries."
        );
        return Ok(());
    }
    if args.len() != 3 {
        return Err("expected EMAIL REALM OPERATION_KEY; use --help");
    }
    let email = &args[0];
    let realm = &args[1];
    let key = &args[2];
    if email.len() > 254
        || !email.contains('@')
        || email.chars().any(|c| c.is_whitespace() || c.is_control())
        || !codetether_api::keycloak_admin::valid_realm(realm)
        || key.is_empty()
        || key.len() > 128
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err("invalid arguments");
    }
    let address = std::env::var("CODETETHER_API_ADDR")
        .map_err(|_| "CODETETHER_API_ADDR is required")?
        .parse()
        .map_err(|_| "invalid API address")?;
    let file = std::env::var("CODETETHER_ADMIN_TOKEN_FILE")
        .map_err(|_| "CODETETHER_ADMIN_TOKEN_FILE is required")?;
    let mut token = String::new();
    std::fs::File::open(file)
        .map_err(|_| "cannot open token file")?
        .take(65537)
        .read_to_string(&mut token)
        .map_err(|_| "cannot read token file")?;
    if token.len() > 65536 {
        return Err("token file too large");
    }
    let client = LocalClient::new(address, Duration::from_secs(30))
        .map_err(|_| "API must use a nonzero loopback address")?
        .with_bearer(token.trim_end_matches(['\r', '\n']))
        .map_err(|_| "invalid token file")?;
    let mut found = None;
    let mut seen = BTreeSet::new();
    let mut complete = false;
    for page in 0..50 {
        let path = format!(
            "/v1/admin/rbac/users?realm_name={}&search={}&limit=200&offset={}",
            encode(realm),
            encode(email),
            page * 200
        );
        let response = client.get_json(&path).map_err(|_| "user lookup failed")?;
        if response.status != 200 {
            return Err("user lookup rejected");
        }
        let body = object(&response.body)?;
        if body.get("realm_name") != Some(&Value::String(realm.clone())) {
            return Err("lookup returned a different realm");
        }
        let Some(Value::Array(users)) = body.get("users") else {
            return Err("invalid user list");
        };
        if users.len() > 200 {
            return Err("invalid user page");
        }
        for user in users {
            let Value::Object(user) = user else {
                return Err("invalid user");
            };
            let Some(Value::String(id)) = user.get("id") else {
                return Err("missing user ID");
            };
            if id.is_empty() || id.len() > 256 || !seen.insert(id.clone()) {
                return Err("ambiguous user pagination");
            }
            if matches!(user.get("email"),Some(Value::String(value)) if value.eq_ignore_ascii_case(email))
                && found.replace(id.clone()).is_some()
            {
                return Err("multiple exact email matches; no changes made");
            }
        }
        if users.len() < 200 {
            complete = true;
            break;
        }
    }
    if !complete {
        return Err("lookup exceeded 10000 users; no changes made");
    }
    let user = found.ok_or("no exact email match; no changes made")?;
    let body = Value::Object(Object::from([
        ("realm_name".into(), Value::String(realm.clone())),
        (
            "roles".into(),
            Value::Array(vec![Value::String("admin".into())]),
        ),
        ("add_only".into(), Value::Bool(true)),
    ]));
    let response = client
        .put_idempotent_json(
            &format!("/v1/admin/rbac/users/{}/roles", encode(&user)),
            json::encode(&body).as_bytes(),
            key,
        )
        .map_err(|_| "role update outcome unknown; retain the operation key")?;
    if response.status != 200 {
        return Err("role update was not confirmed; retain the operation key");
    }
    let body = object(&response.body)?;
    if body.get("realm_name") != Some(&Value::String(realm.clone()))
        || body.get("user_id") != Some(&Value::String(user))
        || !matches!(body.get("roles"),Some(Value::Array(roles)) if roles.contains(&Value::String("admin".into())))
    {
        return Err("role update receipt invalid; retain the operation key");
    }
    println!("Admin role confirmed for {email} in realm {realm}.");
    Ok(())
}
