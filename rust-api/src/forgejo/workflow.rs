//! Deterministic Forgejo workflow decisions. No network, clock, or credentials.
//! The durable runner must commit state and the requested effect atomically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Prepare,
    Code,
    Review,
    Fix,
    Remediate,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Completed,
    Failed,
    Cancelled,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Approved,
    ChangesRequested,
    Blocked,
    Unknown,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Dispatch(Stage),
    Wait(Stage),
    Triage,
    PublishReview { recovery_owner: bool },
    Cancel { stage: Stage, status: Status },
    Finalize { status: Status, error: String },
    AwaitRetry,
    Done,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Dispatched(String),
    Terminal {
        task: String,
        status: Status,
        verdict: Verdict,
        review_owner: bool,
    },
    Triaged(String),
    Published(Verdict),
    Cancel,
    Retry,
    StageTimedOut,
    Cancelled,
    Finalized,
    RetryWindowElapsed,
    ActivityFailed(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    UnexpectedEvent,
    InvalidInput,
    AttemptOverflow,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    phase: Phase,
    attempt: u32,
    is_pr: bool,
    remediation: bool,
    active: String,
    parent: String,
    review: String,
    fix_round: u8,
    completed: Vec<Stage>,
    verdict: Option<Verdict>,
    retry: bool,
    cancel: bool,
}
impl State {
    pub fn new(is_pr: bool, remediation: bool) -> Self {
        Self {
            phase: Phase::Dispatch(if remediation {
                Stage::Remediate
            } else {
                Stage::Prepare
            }),
            attempt: 1,
            is_pr,
            remediation,
            active: String::new(),
            parent: String::new(),
            review: String::new(),
            fix_round: 0,
            completed: Vec::new(),
            verdict: None,
            retry: false,
            cancel: false,
        }
    }
    pub fn phase(&self) -> &Phase {
        &self.phase
    }
    pub fn attempt(&self) -> u32 {
        self.attempt
    }
    pub fn active_task(&self) -> &str {
        &self.active
    }
    pub fn parent_task(&self) -> &str {
        &self.parent
    }
    pub fn review_task(&self) -> &str {
        &self.review
    }
    pub fn fix_round(&self) -> u8 {
        self.fix_round
    }
    pub fn completed_stages(&self) -> &[Stage] {
        &self.completed
    }
    pub fn review_verdict(&self) -> Option<Verdict> {
        self.verdict
    }
    /// Invalid or stale events leave the state unchanged. Terminal task IDs
    /// fence old attempt/stage notifications; receipt deduplication is the runner's job.
    pub fn apply(&mut self, event: Event) -> Result<(), Error> {
        let mut next = self.clone();
        next.transition(event)?;
        *self = next;
        Ok(())
    }
    fn finish(&mut self, status: Status, error: &str) {
        self.phase = Phase::Finalize {
            status,
            error: error.into(),
        };
    }
    fn restart(&mut self) -> Result<(), Error> {
        let attempt = self.attempt.checked_add(1).ok_or(Error::AttemptOverflow)?;
        *self = Self::new(self.is_pr, self.remediation);
        self.attempt = attempt;
        Ok(())
    }
    fn transition(&mut self, event: Event) -> Result<(), Error> {
        match event {
            Event::Cancel | Event::Retry => {
                if self.phase == Phase::Done {
                    return Err(Error::UnexpectedEvent);
                }
                if event == Event::Retry {
                    self.retry = true;
                }
                self.cancel = true;
                match self.phase {
                    Phase::AwaitRetry if self.retry => self.restart()?,
                    Phase::Dispatch(_) => (),
                    Phase::Wait(stage) => {
                        self.phase = Phase::Cancel {
                            stage,
                            status: Status::Cancelled,
                        }
                    }
                    _ => (), // An admitted activity must report before the next effect.
                }
            }
            Event::Dispatched(task) => {
                let Phase::Dispatch(stage) = self.phase else {
                    return Err(Error::UnexpectedEvent);
                };
                valid(&task)?;
                self.active = task;
                self.phase = if self.cancel {
                    Phase::Cancel {
                        stage,
                        status: Status::Cancelled,
                    }
                } else {
                    Phase::Wait(stage)
                };
            }
            Event::Terminal {
                task,
                status,
                verdict,
                review_owner,
            } => {
                let Phase::Wait(stage) = self.phase else {
                    return Err(Error::UnexpectedEvent);
                };
                if task != self.active {
                    return Err(Error::UnexpectedEvent);
                }
                if status == Status::Completed {
                    self.completed.push(stage);
                }
                let recovery_owner = stage == Stage::Review && review_owner;
                if status != Status::Completed && !(recovery_owner && verdict == Verdict::Blocked) {
                    self.finish(status, stage_error(stage));
                    return Ok(());
                }
                match stage {
                    Stage::Prepare => {
                        self.parent = self.active.clone();
                        self.phase = Phase::Dispatch(Stage::Code);
                    }
                    Stage::Code => {
                        self.parent = self.active.clone();
                        self.phase = if self.is_pr {
                            Phase::Dispatch(Stage::Review)
                        } else {
                            Phase::Triage
                        };
                    }
                    Stage::Review => {
                        self.review = self.active.clone();
                        self.phase = Phase::PublishReview { recovery_owner };
                    }
                    Stage::Fix => {
                        self.parent = self.active.clone();
                        self.phase = Phase::Dispatch(Stage::Review);
                    }
                    Stage::Remediate => self.finish(Status::Completed, ""),
                }
            }
            Event::Triaged(verdict) => {
                if self.phase != Phase::Triage {
                    return Err(Error::UnexpectedEvent);
                }
                valid(&verdict)?;
                if self.cancel {
                    self.finish(Status::Cancelled, "code_failed");
                } else if verdict == "proceed" {
                    self.phase = Phase::Dispatch(Stage::Review);
                } else {
                    self.finish(Status::Completed, &format!("triage_{verdict}"));
                }
            }
            Event::Published(verdict) => {
                let Phase::PublishReview { recovery_owner } = self.phase else {
                    return Err(Error::UnexpectedEvent);
                };
                self.verdict = Some(verdict);
                if self.cancel {
                    self.finish(Status::Cancelled, "review_failed");
                } else {
                    match verdict {
                        Verdict::Approved => self.finish(Status::Completed, ""),
                        Verdict::Blocked if !recovery_owner => {
                            self.finish(Status::Failed, "review_blocked")
                        }
                        Verdict::Unknown => self.finish(Status::Failed, "review_unresolved"),
                        _ if self.fix_round >= 2 => {
                            self.finish(Status::Failed, "fix_attempts_exhausted")
                        }
                        _ => {
                            self.fix_round += 1;
                            self.phase = Phase::Dispatch(Stage::Fix);
                        }
                    }
                }
            }
            Event::StageTimedOut => {
                let Phase::Wait(stage) = self.phase else {
                    return Err(Error::UnexpectedEvent);
                };
                self.phase = Phase::Cancel {
                    stage,
                    status: Status::Failed,
                };
            }
            Event::Cancelled => {
                let Phase::Cancel { stage, status } = self.phase else {
                    return Err(Error::UnexpectedEvent);
                };
                self.finish(status, stage_error(stage));
            }
            Event::Finalized => {
                let Phase::Finalize { status, .. } = self.phase else {
                    return Err(Error::UnexpectedEvent);
                };
                if status == Status::Completed {
                    self.phase = Phase::Done;
                } else if self.retry {
                    self.restart()?;
                } else {
                    self.phase = Phase::AwaitRetry;
                }
            }
            Event::RetryWindowElapsed => {
                if self.phase != Phase::AwaitRetry {
                    return Err(Error::UnexpectedEvent);
                }
                self.phase = Phase::Done;
            }
            Event::ActivityFailed(error) => {
                if matches!(
                    self.phase,
                    Phase::Done | Phase::AwaitRetry | Phase::Finalize { .. } | Phase::Wait(_)
                ) {
                    return Err(Error::UnexpectedEvent);
                }
                valid(&error)?;
                self.finish(Status::Failed, &error);
            }
        }
        Ok(())
    }
}
fn stage_error(stage: Stage) -> &'static str {
    match stage {
        Stage::Prepare => "prepare_failed",
        Stage::Code => "code_failed",
        Stage::Review => "review_failed",
        Stage::Fix => "fix_failed",
        Stage::Remediate => "review_remediation_failed",
    }
}
fn valid(value: &str) -> Result<(), Error> {
    if value.is_empty() || value.len() > 255 || value.chars().any(char::is_control) {
        Err(Error::InvalidInput)
    } else {
        Ok(())
    }
}

mod codec;
