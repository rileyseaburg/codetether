//! SQL transaction adapter. The connection implementation supplies transport,
//! parameter binding and row decoding; it must never reconnect or retry commands.
use super::{
    Error, Existing, FIND_SQL, LOCK_SQL, Receipt, Recorded, Request, Transaction, decode_existing,
};
use crate::json::{Object, Value};
pub const CHARGE_SQL: &str =
    "SELECT * FROM record_token_usage($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)";
pub trait Connection {
    fn execute(&mut self, sql: &str) -> Result<(), Error>;
    fn query(&mut self, sql: &str, parameters: &[Value]) -> Result<Vec<Object>, Error>;
    /// Close/discard the physical session, including any outstanding transaction.
    /// Never return an uncertain session to a pool. Must not panic.
    fn discard(&mut self);
}
struct SqlTransaction<C: Connection> {
    connection: C,
    finished: bool,
}
impl<C: Connection> Drop for SqlTransaction<C> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.connection.execute("ROLLBACK");
        }
        self.connection.discard();
    }
}
/// Consumes one dedicated connection. Authorization is rechecked in SQL; the
/// caller must already have authorized the tenant's ability to record usage.
pub fn record(mut connection: impl Connection, request: &Request) -> Result<Recorded, Error> {
    if let Err(error) = connection.execute("BEGIN ISOLATION LEVEL READ COMMITTED") {
        connection.discard();
        return Err(error);
    }
    super::record(
        SqlTransaction {
            connection,
            finished: false,
        },
        request,
    )
}
fn key(request: &Request) -> [Value; 3] {
    [
        Value::String(request.tenant.clone()),
        Value::String(request.session.clone()),
        Value::String(request.message.clone()),
    ]
}
impl<C: Connection> Transaction for SqlTransaction<C> {
    fn lock_and_authorize(&mut self, request: &Request) -> Result<(), Error> {
        let rows = self.connection.query(LOCK_SQL, &key(request))?;
        match rows.as_slice() {
            [row] if row.get("id") == Some(&Value::String(request.tenant.clone())) => Ok(()),
            [] => Err(Error::Forbidden),
            _ => Err(Error::InvalidReceipt),
        }
    }
    fn existing(&mut self, request: &Request) -> Result<Option<Existing>, Error> {
        decode_existing(&self.connection.query(FIND_SQL, &key(request))?)
    }
    fn charge(&mut self, request: &Request) -> Result<Receipt, Error> {
        let c = &request.counts;
        let params = [
            Value::String(request.tenant.clone()),
            Value::Null,
            Value::String(request.provider.clone()),
            Value::String(request.model.clone()),
            Value::from(u64::from(c.input_tokens)),
            Value::from(u64::from(c.output_tokens)),
            Value::from(u64::from(c.reasoning_tokens)),
            Value::from(u64::from(c.cache_read_tokens)),
            Value::from(u64::from(c.cache_write_tokens)),
            Value::String(request.session.clone()),
            Value::Null,
            Value::String(request.message.clone()),
        ];
        let rows = self.connection.query(CHARGE_SQL, &params)?;
        let [row] = rows.as_slice() else {
            return Err(Error::InvalidReceipt);
        };
        let integer = |key| match row.get(key) {
            Some(Value::Number(n)) => n.as_str().parse::<i64>().map_err(|_| Error::InvalidReceipt),
            _ => Err(Error::InvalidReceipt),
        };
        Ok(Receipt {
            usage_id: integer("usage_id")?,
            cost_micro_cents: integer("cost_micro_cents")?,
            remaining_balance_micro_cents: integer("remaining_balance_micro_cents")?,
            over_limit: match row.get("over_limit") {
                Some(Value::Bool(b)) => *b,
                _ => return Err(Error::InvalidReceipt),
            },
        })
    }
    fn commit(mut self) -> Result<(), Error> {
        // An error while COMMIT is in flight is conservatively uncertain. Do
        // not issue rollback or another command on this session afterward.
        let result = self
            .connection
            .execute("COMMIT")
            .map_err(|_| Error::OutcomeUnknown);
        self.finished = true;
        result
    }
}
