//! Standard-library implementation of the CodeTether control-plane API.
//!
//! This crate is being migrated incrementally; it is not yet a replacement for
//! the running Python API. No third-party dependencies are permitted.
pub mod app;
pub mod billing;
pub mod cloudflare;
pub mod broker;
mod compat;
pub mod conversations;
pub mod cron;
pub mod dispatch;
pub mod execution;
pub mod http;
pub mod git_remote;
pub mod git_credentials;
mod hash;
pub mod identity;
pub mod ids;
pub mod json;
pub mod mcp;
pub mod migrations;
pub mod policy;
#[cfg(unix)]
pub mod postgres;
pub mod protocol;
pub mod redis;
pub mod registry;
pub mod retry;
pub mod routing;
pub mod rules;
pub mod sessions;
pub mod task_state;
pub mod tasks;
pub mod timestamp;
pub mod workers;
pub mod forgejo;
pub mod github;
#[cfg(unix)]
pub mod migration_cli;

pub mod notifications;

#[cfg(target_os = "linux")]
pub mod job_process;

#[cfg(target_os = "linux")]
pub mod job_bootstrap;

pub mod job_supervisor;

pub mod marketing;
pub mod instance_scaling;

pub mod keycloak_admin;

pub mod keycloak_users;

pub mod keycloak_role_assignment;

pub mod agent_identity;

pub mod knative_event;

pub mod knative_worker;

mod base64;
pub mod temporal;

pub mod task_jobs;

pub mod provenance;

pub mod vault;

pub mod tenant_signup;

pub mod tenant_instance;

pub mod object_storage;

pub mod vault_transit;

pub mod workspace_events;

pub mod monitor_ui;

pub mod livekit;

pub mod builtin_agents;

pub mod agent_memory;

pub mod health_probe;

mod queue_order;

pub mod harvester_review;

pub mod keycloak_redirects;
pub mod boards;