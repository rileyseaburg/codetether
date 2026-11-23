//! Public signup input and attempt identifiers. Contains credentials: deliberately
//! no Debug or serialization implementation. Persist an attempt before I/O.
use crate::{
    ids::Uuid,
    json::{self, Value},
};
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Plan {
    Free,
    Pro,
    Enterprise,
}
impl Plan {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Pro => "pro",
            Self::Enterprise => "enterprise",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "free" => Some(Self::Free),
            "pro" => Some(Self::Pro),
            "enterprise" => Some(Self::Enterprise),
            _ => None,
        }
    }
}
#[derive(Debug, Eq, PartialEq)]
pub enum Error {
    Invalid,
    Entropy,
}
#[derive(Clone, PartialEq, Eq)]
pub struct LocalAccount {
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub referral_source: Option<String>,
}
impl LocalAccount {
    pub fn value(&self) -> Value {
        Value::Object(crate::json::Object::from([
            (
                "first_name".into(),
                self.first_name
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            ),
            (
                "last_name".into(),
                self.last_name
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            ),
            (
                "referral_source".into(),
                self.referral_source
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            ),
        ]))
    }
    fn parse(value: &Value) -> Result<Self, Error> {
        let Value::Object(o) = value else {
            return Err(Error::Invalid);
        };
        if o.iter()
            .any(|(k, _)| !matches!(k.as_str(), "first_name" | "last_name" | "referral_source"))
        {
            return Err(Error::Invalid);
        }
        let field = |k| match o.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if s.len() <= 256 && !s.chars().any(char::is_control) => {
                Ok(Some(s.clone()))
            }
            _ => Err(Error::Invalid),
        };
        Ok(Self {
            first_name: field("first_name")?,
            last_name: field("last_name")?,
            referral_source: field("referral_source")?,
        })
    }
}
pub struct Input {
    pub org_name: String,
    pub local_account: Option<LocalAccount>,
    pub admin_email: String,
    password: String,
    pub plan: Plan,
}
impl Input {
    pub fn parse(body: &[u8]) -> Result<Self, Error> {
        if body.len() > 16384 {
            return Err(Error::Invalid);
        }
        let Value::Object(o) = json::parse(std::str::from_utf8(body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        let string = |key| match o.get(key) {
            Some(Value::String(s)) => Ok(s.clone()),
            _ => Err(Error::Invalid),
        };
        let org_name = string("org_name")?;
        if !(3..=50).contains(&org_name.len())
            || !org_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b' ')
            || org_name.trim().is_empty()
        {
            return Err(Error::Invalid);
        }
        let admin_email = string("admin_email")?;
        let Some((local, domain)) = admin_email.split_once('@') else {
            return Err(Error::Invalid);
        };
        if admin_email.len() > 254
            || local.is_empty()
            || domain.is_empty()
            || domain.contains('@')
            || admin_email
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(Error::Invalid);
        }
        let password = string("admin_password")?;
        if password.chars().count() < 8
            || password.len() > 4096
            || password.chars().any(char::is_control)
        {
            return Err(Error::Invalid);
        }
        let plan = match o.get("plan") {
            None | Some(Value::Null) => Plan::Free,
            Some(Value::String(s)) => Plan::parse(s).ok_or(Error::Invalid)?,
            _ => return Err(Error::Invalid),
        };
        let local_account = match o.get("local_account") {
            None | Some(Value::Null) => None,
            Some(v) => Some(LocalAccount::parse(v)?),
        };
        if local_account.is_some() && password.len() > 72 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            local_account,
            org_name,
            admin_email,
            password,
            plan,
        })
    }
    pub fn password(&self) -> &str {
        &self.password
    }
    pub fn new_attempt(self) -> Result<Attempt, Error> {
        let mut id = || {
            Uuid::generate()
                .map(|u| u.simple())
                .map_err(|_| Error::Entropy)
        };
        self.with_ids(&mut id)
    }
    fn with_ids(self, id: &mut impl FnMut() -> Result<String, Error>) -> Result<Attempt, Error> {
        let operation_id = id()?;
        let user_id = id()?;
        let tenant_id = id()?;
        let base = self
            .org_name
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-")
            .to_ascii_lowercase();
        let slug = format!("{base}-{}", &tenant_id[..6]);
        let api_secret = format!("{}{}", id()?, id()?);
        Ok(Attempt {
            input: self,
            operation_id,
            user_id,
            tenant_id,
            slug,
            api_secret,
        })
    }
}
pub struct Attempt {
    pub input: Input,
    pub operation_id: String,
    pub user_id: String,
    pub tenant_id: String,
    pub slug: String,
    api_secret: String,
}
impl Attempt {
    pub fn api_secret(&self) -> &str {
        &self.api_secret
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn body(plan: &str) -> Vec<u8> {
        format!(r#"{{"org_name":"Example  Company","admin_email":"owner@example.test","admin_password":"test-password"{plan}}}"#).into_bytes()
    }
    #[test]
    fn accepts_ui_payload_and_plan_defaults() {
        for (field, plan) in [
            ("", Plan::Free),
            (r#", "plan":null"#, Plan::Free),
            (r#", "plan":"pro""#, Plan::Pro),
            (r#", "plan":"enterprise""#, Plan::Enterprise),
        ] {
            let input = Input::parse(&body(field)).unwrap();
            assert_eq!(input.plan, plan);
            assert_eq!(input.password(), "test-password");
            let attempt = input.new_attempt().unwrap();
            assert!(attempt.slug.starts_with("example-company-"));
            assert_eq!(attempt.api_secret().len(), 64);
            assert_ne!(attempt.user_id, attempt.tenant_id);
        }
    }
    #[test]
    fn rejects_invalid_shapes_and_credentials() {
        for body in [
            "null",
            "[]",
            r#"{}"#,
            r#"{"org_name":"Example","admin_email":"@example.test","admin_password":"test-password"}"#,
            r#"{"org_name":"   ","admin_email":"a@b","admin_password":"test-password"}"#,
            r#"{"org_name":"Example","admin_email":"a@b","admin_password":"short"}"#,
        ] {
            assert!(matches!(Input::parse(body.as_bytes()), Err(Error::Invalid)));
        }
        assert!(matches!(
            Input::parse(&body(r#", "plan":"admin""#)),
            Err(Error::Invalid)
        ));
        assert!(matches!(
            Input::parse(&vec![b' '; 16385]),
            Err(Error::Invalid)
        ));
    }
    #[test]
    fn entropy_failure_produces_no_attempt() {
        let mut n = 0;
        let result = Input::parse(&body("")).unwrap().with_ids(&mut || {
            n += 1;
            if n == 4 {
                Err(Error::Entropy)
            } else {
                Ok("a".repeat(32))
            }
        });
        assert!(matches!(result, Err(Error::Entropy)));
    }
}

pub mod storage;
