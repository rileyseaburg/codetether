//! Forgejo coding-agent event publication using explicitly configured transport.
pub mod events;
pub mod publisher;
pub mod client;
pub mod lifecycle;
pub mod config;

pub mod comments;

pub mod review;

pub mod pull_request;
pub mod review_handoff;
pub mod fix_handoff;

pub mod pull_reviews;

pub mod review_evidence;

pub mod review_capture;

pub mod review_checks;

pub mod commit_status;

pub mod owner_identity;

pub mod retry_checks;

pub mod webhook;
pub mod webhook_config;
pub mod recovery_plan;
pub mod recovery_writer;
pub mod recovery_progress;
pub mod merge_gate;
pub mod merge_observation;
pub mod merge_transport;

pub mod job_environment;
pub mod job_reclamation;

pub mod session_link;

pub mod control;

pub mod issue_event;

pub mod task_creation;

pub mod issue_plan;

pub mod issue_prompt;

pub mod related_pr;

pub mod workflow;

pub mod triage;
pub mod issue_closure;
pub mod finalization;

pub mod issue_pr;

pub mod remediation;

pub mod remediation_provenance;

pub mod remediation_verification;

pub mod status_event;

pub mod status_target;

pub mod status_plan;

pub mod legacy_recovery;

pub mod legacy_inbox;

pub mod legacy_task;
pub mod board_correlation;
pub mod board_projection;
pub mod board_outbound;