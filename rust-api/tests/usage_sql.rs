use codetether_api::{
    billing::{
        TokenCounts,
        usage::{
            self, Error, FIND_SQL, LOCK_SQL, Request,
            sql::{self, CHARGE_SQL, Connection},
        },
    },
    json::{self, Object, Value},
};
use std::{cell::RefCell, rc::Rc};
struct Conn {
    calls: Rc<RefCell<Vec<String>>>,
    fail: Option<&'static str>,
    replay: bool,
}
fn object(raw: &str) -> Object {
    let Value::Object(o) = json::parse(raw).unwrap() else {
        panic!()
    };
    o
}
impl Conn {
    fn step(&self, name: &str) -> Result<(), Error> {
        self.calls.borrow_mut().push(name.into());
        if self.fail == Some(name) {
            Err(Error::Unavailable)
        } else {
            Ok(())
        }
    }
}
impl Connection for Conn {
    fn execute(&mut self, sql: &str) -> Result<(), Error> {
        self.step(sql)
    }
    fn discard(&mut self) {
        self.calls.borrow_mut().push("discard".into());
    }
    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Object>, Error> {
        if sql == LOCK_SQL || sql == FIND_SQL {
            assert_eq!(
                params,
                &[
                    Value::String("t".into()),
                    Value::String("s".into()),
                    Value::String("m".into())
                ]
            );
        }
        if sql == LOCK_SQL {
            self.step("lock")?;
            return Ok(vec![object(r#"{"id":"t"}"#)]);
        }
        if sql == FIND_SQL {
            self.step("lookup")?;
            return Ok(if self.replay {
                vec![object(
                    r#"{"tenant_id":"t","session_id":"s","message_id":"m","provider":"p","model":"model","input_tokens":10,"output_tokens":0,"reasoning_tokens":0,"cache_read_tokens":0,"cache_write_tokens":0,"usage_id":1,"cost_micro_cents":100,"remaining_balance_micro_cents":200,"over_limit":false}"#,
                )]
            } else {
                vec![]
            });
        }
        assert_eq!(sql, CHARGE_SQL);
        assert_eq!(params.len(), 12);
        assert_eq!(params[0], Value::String("t".into()));
        assert_eq!(params[1], Value::Null);
        assert_eq!(params[4], Value::from(10_u64));
        assert_eq!(params[9], Value::String("s".into()));
        assert_eq!(params[10], Value::Null);
        assert_eq!(params[11], Value::String("m".into()));
        self.step("charge")?;
        Ok(vec![object(
            r#"{"usage_id":1,"cost_micro_cents":100,"remaining_balance_micro_cents":200,"over_limit":false}"#,
        )])
    }
}
fn request() -> Request {
    Request {
        tenant: "t".into(),
        session: "s".into(),
        message: "m".into(),
        provider: "p".into(),
        model: "model".into(),
        counts: TokenCounts {
            input_tokens: 10,
            ..Default::default()
        },
    }
}
const BEGIN: &str = "BEGIN ISOLATION LEVEL READ COMMITTED";
#[test]
fn sql_adapter_charges_once_and_reuses_identical_usage() {
    for replay in [false, true] {
        let calls = Rc::new(RefCell::new(vec![]));
        let result = sql::record(
            Conn {
                calls: calls.clone(),
                fail: None,
                replay,
            },
            &request(),
        )
        .unwrap();
        assert_eq!(result.reused, replay);
        assert_eq!(result.receipt.usage_id, 1);
        let expected = if replay {
            vec![BEGIN, "lock", "lookup", "COMMIT", "discard"]
        } else {
            vec![BEGIN, "lock", "lookup", "charge", "COMMIT", "discard"]
        };
        assert_eq!(*calls.borrow(), expected);
    }
}
#[test]
fn errors_roll_back_except_unknown_commit_which_discards_without_more_sql() {
    for (fail, expected) in [
        (BEGIN, vec![BEGIN, "discard"]),
        ("lock", vec![BEGIN, "lock", "ROLLBACK", "discard"]),
        (
            "lookup",
            vec![BEGIN, "lock", "lookup", "ROLLBACK", "discard"],
        ),
        (
            "charge",
            vec![BEGIN, "lock", "lookup", "charge", "ROLLBACK", "discard"],
        ),
        (
            "COMMIT",
            vec![BEGIN, "lock", "lookup", "charge", "COMMIT", "discard"],
        ),
    ] {
        let calls = Rc::new(RefCell::new(vec![]));
        let result = sql::record(
            Conn {
                calls: calls.clone(),
                fail: Some(fail),
                replay: false,
            },
            &request(),
        );
        assert_eq!(
            result,
            Err(if fail == "COMMIT" {
                Error::OutcomeUnknown
            } else {
                Error::Unavailable
            })
        );
        assert_eq!(*calls.borrow(), expected);
    }
}
#[test]
fn invalid_usage_rolls_back_before_queries() {
    let calls = Rc::new(RefCell::new(vec![]));
    let mut input = request();
    input.counts.input_tokens = 0;
    assert_eq!(
        sql::record(
            Conn {
                calls: calls.clone(),
                fail: None,
                replay: false
            },
            &input
        ),
        Err(usage::Error::InvalidRequest)
    );
    assert_eq!(*calls.borrow(), vec![BEGIN, "ROLLBACK", "discard"]);
}
