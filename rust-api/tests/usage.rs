use codetether_api::billing::{TokenCounts, usage::*};
use std::{cell::RefCell, rc::Rc};
struct Tx {
    calls: Rc<RefCell<Vec<&'static str>>>,
    existing: Option<Existing>,
    fail: Option<&'static str>,
}
fn receipt() -> Receipt {
    Receipt {
        usage_id: 1,
        cost_micro_cents: 100,
        remaining_balance_micro_cents: -20,
        over_limit: true,
    }
}
impl Tx {
    fn step(&self, name: &'static str) -> Result<(), Error> {
        self.calls.borrow_mut().push(name);
        if self.fail == Some(name) {
            Err(if name == "commit" {
                Error::OutcomeUnknown
            } else {
                Error::Unavailable
            })
        } else {
            Ok(())
        }
    }
}
impl Transaction for Tx {
    fn lock_and_authorize(&mut self, _: &Request) -> Result<(), Error> {
        self.step("lock")
    }
    fn existing(&mut self, _: &Request) -> Result<Option<Existing>, Error> {
        self.step("lookup")?;
        Ok(self.existing.take())
    }
    fn charge(&mut self, _: &Request) -> Result<Receipt, Error> {
        self.step("charge")?;
        Ok(receipt())
    }
    fn commit(self) -> Result<(), Error> {
        self.step("commit")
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
#[test]
fn new_charge_and_identical_replay_have_distinct_sequences() {
    for reused in [false, true] {
        let calls = Rc::new(RefCell::new(vec![]));
        let tx = Tx {
            calls: calls.clone(),
            existing: reused.then(|| Existing {
                request: request(),
                receipt: receipt(),
            }),
            fail: None,
        };
        assert_eq!(
            record(tx, &request()).unwrap(),
            Recorded {
                receipt: receipt(),
                reused
            }
        );
        assert_eq!(
            *calls.borrow(),
            if reused {
                vec!["lock", "lookup", "commit"]
            } else {
                vec!["lock", "lookup", "charge", "commit"]
            }
        );
    }
}
#[test]
fn conflicting_replay_never_charges_or_commits() {
    let calls = Rc::new(RefCell::new(vec![]));
    let mut changed = request();
    changed.counts.input_tokens += 1;
    let tx = Tx {
        calls: calls.clone(),
        existing: Some(Existing {
            request: changed,
            receipt: receipt(),
        }),
        fail: None,
    };
    assert_eq!(record(tx, &request()), Err(Error::Conflict));
    assert_eq!(*calls.borrow(), vec!["lock", "lookup"]);
}
#[test]
fn failures_stop_without_retry_and_commit_uncertainty_is_explicit() {
    let sequence = ["lock", "lookup", "charge", "commit"];
    for (index, step) in sequence.iter().enumerate() {
        let calls = Rc::new(RefCell::new(vec![]));
        let tx = Tx {
            calls: calls.clone(),
            existing: None,
            fail: Some(step),
        };
        assert_eq!(
            record(tx, &request()),
            Err(if *step == "commit" {
                Error::OutcomeUnknown
            } else {
                Error::Unavailable
            })
        );
        assert_eq!(*calls.borrow(), sequence[..=index]);
    }
}
