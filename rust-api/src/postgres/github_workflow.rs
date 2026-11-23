//! One bounded workflow cycle for a trusted repository binding. Authentication,
//! token refresh, and scheduling belong to the service host; every stage retains
//! its own live identity and workspace checks. Never enable merges implicitly.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    github_failure, github_fix_scheduler,
    github_inbox::Binding,
    github_merge_recovery, github_merge_scheduler, github_process,
    github_publish::Gateway,
    github_review_recovery, github_review_runtime, github_success_runtime,
};
use super::{github_check_scheduler, github_progress_scheduler, github_status_scheduler};
use crate::{github::publisher_mode::Mode, http::Request};
#[derive(Clone, Debug)]
pub struct Options {
    pub app_slug: String,
    pub batch_size: u32,
    pub auto_merge: bool,
    pub publisher: Mode,
    pub progress_interval_seconds: Option<u32>,
}
impl Options {
    pub fn validate(&self) -> Result<(), Error> {
        if self
            .progress_interval_seconds
            .is_some_and(|n| !(60..=3600).contains(&n))
            || !(1..=32).contains(&self.batch_size)
            || self.app_slug.is_empty()
            || self.app_slug.len() > 100
            || !self
                .app_slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct Failure {
    pub phase: &'static str,
    pub cause: Error,
}
#[derive(Debug)]
pub struct CheckPublications {
    pub checks: Vec<github_check_scheduler::Processed>,
    pub fallback: Vec<github_status_scheduler::Processed>,
}
#[derive(Debug)]
pub enum Publications {
    Off,
    Checks(CheckPublications),
    Statuses(Vec<github_status_scheduler::Processed>),
}
#[derive(Debug)]
pub struct Report {
    pub recovered_reviews: Vec<github_review_recovery::Recovery>,
    pub recovered_merges: Vec<github_merge_recovery::Recovery>,
    pub inbox: github_process::Outcome,
    pub failed_task: github_failure::Outcome,
    pub completed_task: github_success_runtime::Outcome,
    pub review: github_review_runtime::Outcome,
    pub fixes: Vec<github_fix_scheduler::Processed>,
    /// None means automatic merging is explicitly disabled for this cycle.
    pub merges: Option<Vec<github_merge_scheduler::Processed>>,
    /// Publication failures are reported without undoing completed workflow work.
    pub publications: Result<Publications, Error>,
    pub progress_comments: Result<Vec<github_progress_scheduler::Processed>, Error>,
}
impl<A: Authenticate> Runtime<A> {
    pub fn publish_github_progress_comments(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        credential: &Request,
        options: &Options,
    ) -> Result<Vec<github_progress_scheduler::Processed>, Error> {
        options.validate()?;
        match options.progress_interval_seconds {
            None => Ok(vec![]),
            Some(interval) => self.process_github_progress_comments(
                binding,
                gateway,
                credential,
                interval,
                options.batch_size,
            ),
        }
    }
    pub fn publish_github_progress(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        credential: &Request,
        options: &Options,
    ) -> Result<Publications, Error> {
        options.validate()?;
        match options.publisher {
            Mode::Off => Ok(Publications::Off),
            Mode::Checks => {
                let checks = self.process_github_checks(
                    binding,
                    gateway,
                    credential,
                    &options.app_slug,
                    options.batch_size,
                )?;
                let fallback = self.process_github_status_fallbacks(
                    binding,
                    gateway,
                    credential,
                    options.batch_size,
                )?;
                Ok(Publications::Checks(CheckPublications { checks, fallback }))
            }
            Mode::Statuses => self
                .process_github_statuses(binding, gateway, credential, options.batch_size)
                .map(Publications::Statuses),
        }
    }
    pub fn tick_github_workflow(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        credential: &Request,
        options: &Options,
    ) -> Result<Report, Failure> {
        options.validate().map_err(|cause| Failure {
            phase: "configuration",
            cause,
        })?;
        // Resolve prior writes first. A per-item mismatch remains visible in the
        // report; a failed stage-level authorization/database check stops the cycle.
        let recovered_reviews = self
            .recover_github_reviews(
                binding,
                gateway,
                &options.app_slug,
                credential,
                options.batch_size,
            )
            .map_err(|cause| Failure {
                phase: "review_recovery",
                cause,
            })?;
        let recovered_merges = self
            .recover_github_merges(
                binding,
                gateway,
                &options.app_slug,
                credential,
                options.batch_size,
            )
            .map_err(|cause| Failure {
                phase: "merge_recovery",
                cause,
            })?;
        let inbox = self
            .process_github_task(binding, gateway.address, gateway.token, credential)
            .map_err(|cause| Failure {
                phase: "intake",
                cause,
            })?;
        let failed_task = self
            .report_github_failure(binding, gateway, credential)
            .map_err(|cause| Failure {
                phase: "failure_publication",
                cause,
            })?;
        let completed_task = self
            .report_github_success(binding, gateway, credential)
            .map_err(|cause| Failure {
                phase: "completion_publication",
                cause,
            })?;
        let review = self
            .report_github_review(binding, gateway, credential)
            .map_err(|cause| Failure {
                phase: "review_publication",
                cause,
            })?;
        let fixes = self
            .process_github_fixes(binding, gateway, credential, options.batch_size)
            .map_err(|cause| Failure {
                phase: "fix_followup",
                cause,
            })?;
        let merges = if options.auto_merge {
            Some(
                self.process_github_merges(binding, gateway, credential, options.batch_size)
                    .map_err(|cause| Failure {
                        phase: "merge",
                        cause,
                    })?,
            )
        } else {
            None
        };
        let publications = self.publish_github_progress(binding, gateway, credential, options);
        let progress_comments =
            self.publish_github_progress_comments(binding, gateway, credential, options);
        Ok(Report {
            recovered_reviews,
            recovered_merges,
            inbox,
            failed_task,
            completed_task,
            review,
            fixes,
            merges,
            publications,
            progress_comments,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unbounded_batches_and_unsafe_app_identity() {
        let options = Options {
            app_slug: "codetether".into(),
            batch_size: 8,
            auto_merge: false,
            publisher: Mode::Checks,
            progress_interval_seconds: Some(300),
        };
        assert!(options.validate().is_ok());
        for seconds in [0, 59, 3601] {
            assert!(
                Options {
                    progress_interval_seconds: Some(seconds),
                    ..options.clone()
                }
                .validate()
                .is_err()
            );
        }
        for batch_size in [0, 33, u32::MAX] {
            assert!(
                Options {
                    batch_size,
                    ..options.clone()
                }
                .validate()
                .is_err()
            );
        }
        for app_slug in ["", "bad/slug", "bad\r\nheader"] {
            assert!(
                Options {
                    app_slug: app_slug.into(),
                    ..options.clone()
                }
                .validate()
                .is_err()
            );
        }
    }
}
