//! Budget lookup against the existing database rules. Call only with the tenant
//! resolved from authorized request context. This is not a balance reservation.
use crate::json::{Object, Value};
pub const SQL: &str = "SELECT * FROM check_token_budget($1, $2)";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidRequest,
    Unavailable,
    InvalidResponse,
}
pub trait Database {
    fn budget(&mut self, sql: &str, parameters: &[Value]) -> Result<Option<Object>, Error>;
}
#[derive(Debug, PartialEq, Eq)]
pub struct Decision {
    pub allowed: bool,
    pub reason: String,
    pub balance_micro_cents: i64,
    pub monthly_spend_micro_cents: i64,
    pub monthly_limit_cents: Option<i32>,
    pub billing_model: String,
}
pub fn check(
    database: &mut impl Database,
    tenant: &str,
    estimated_tokens: u32,
) -> Result<Decision, Error> {
    if tenant.is_empty() || estimated_tokens > i32::MAX as u32 {
        return Err(Error::InvalidRequest);
    }
    let row = database.budget(
        SQL,
        &[
            Value::String(tenant.into()),
            Value::from(u64::from(estimated_tokens)),
        ],
    )?;
    match row {
        Some(row) => Decision::from_row(&row),
        None => Ok(Decision {
            allowed: false,
            reason: "Tenant not found".into(),
            balance_micro_cents: 0,
            monthly_spend_micro_cents: 0,
            monthly_limit_cents: None,
            billing_model: "unknown".into(),
        }),
    }
}
impl Decision {
    pub fn from_row(row: &Object) -> Result<Self, Error> {
        let allowed = match row.get("allowed") {
            Some(Value::Bool(b)) => *b,
            _ => return Err(Error::InvalidResponse),
        };
        let text = |key| match row.get(key) {
            Some(Value::String(s)) => Ok(s.clone()),
            _ => Err(Error::InvalidResponse),
        };
        let integer = |key| match row.get(key) {
            Some(Value::Number(n)) => n
                .as_str()
                .parse::<i64>()
                .map_err(|_| Error::InvalidResponse),
            _ => Err(Error::InvalidResponse),
        };
        let monthly_limit_cents = match row.get("monthly_limit_cents") {
            Some(Value::Null) => None,
            Some(_) => Some(
                i32::try_from(integer("monthly_limit_cents")?)
                    .map_err(|_| Error::InvalidResponse)?,
            ),
            None => return Err(Error::InvalidResponse),
        };
        Ok(Self {
            allowed,
            reason: text("reason")?,
            balance_micro_cents: integer("balance_micro_cents")?,
            monthly_spend_micro_cents: integer("monthly_spend_micro_cents")?,
            monthly_limit_cents,
            billing_model: text("billing_model")?,
        })
    }
    pub fn to_value(&self) -> Value {
        Value::Object(Object::from([
            ("allowed".into(), Value::Bool(self.allowed)),
            ("reason".into(), Value::String(self.reason.clone())),
            (
                "balance_micro_cents".into(),
                Value::from(self.balance_micro_cents),
            ),
            (
                "monthly_spend_micro_cents".into(),
                Value::from(self.monthly_spend_micro_cents),
            ),
            (
                "monthly_limit_cents".into(),
                self.monthly_limit_cents
                    .map(|v| Value::from(i64::from(v)))
                    .unwrap_or(Value::Null),
            ),
            (
                "billing_model".into(),
                Value::String(self.billing_model.clone()),
            ),
        ]))
    }
}
