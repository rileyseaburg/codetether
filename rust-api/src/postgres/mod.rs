//! PostgreSQL protocol over explicit local transports, std only. Peer/trust
//! authentication or explicit SCRAM passwords; no TLS, subprocesses or auto-reconnect.
mod scram;
mod transport;
use transport::Transport;
mod wire;
mod batch;
pub mod agent_start;
pub mod agent_registry;
pub mod agent_runtime;
pub mod agent_monitor;
pub mod migrations;
pub mod usage;
mod url;
pub mod execution;
pub mod execution_create;
pub mod execution_create_http;
pub mod execution_http;
pub mod execution_rest;
mod execution_listing;
pub mod ticket_dispatch;
pub mod execution_claim;
pub mod execution_claim_http;
pub mod execution_finish;
pub mod execution_finish_http;
pub mod execution_renew;
pub mod execution_renew_http;
pub mod worker_run;
pub mod execution_timeout;
pub mod timeout_worker;
pub mod tenant_http;
pub mod tenant_admin;
mod tenant_stop;
pub mod tenant_stop_http;
pub mod user_profile;
pub mod user_api_keys;
pub mod user_workspaces;
pub mod user_agent_sessions;
pub mod api_key_auth;
pub mod local_password;
pub mod local_login;
pub mod local_registration;
pub mod password_reset;
pub mod password_reset_worker;
pub mod password_reset_delivery;
pub mod password_reset_issue;
pub mod password_reset_http;
pub mod workspace_http;
pub mod worker_http;
pub mod worker_heartbeat;
pub mod worker_unregister;
pub mod worker_registration;
pub mod worker_registration_http;
pub mod conversations;
pub mod conversation_http;
pub mod conversation_runtime;
mod application_server;
pub mod keycloak_auth;
pub mod keycloak_revocations;
pub mod keycloak_service;
pub mod spiffe_auth;
pub mod authentication;
pub mod auth_session_reads;
pub mod auth_logout;
pub mod auth_refresh;
pub mod auth_enrollment;
pub mod auth_oidc;
pub mod auth_status;
pub mod mcp_auth;
pub mod retired_password_login;
use std::{
    io::{Read, Write},
    net::{Shutdown, SocketAddr, TcpStream},
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};
use wire::Fields;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidInput,
    Io,
    Protocol,
    UnsupportedAuth,
    Server([u8; 5]),
    Limit,
    Closed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transaction {
    Idle,
    InTransaction,
    Failed,
}
pub struct ResultSet {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub command: String,
    pub transaction: Transaction,
}
pub struct Session {
    socket: Transport,
    timeout: Duration,
    closed: bool,
    minor: u32,
}
impl Session {
    pub fn connect(
        path: &Path,
        user: &str,
        database: &str,
        timeout: Duration,
    ) -> Result<Self, Error> {
        if !path.is_absolute() { return Err(Error::InvalidInput); }
        Self::connect_with(user, database, None, timeout, || {
            UnixStream::connect(path).map(Transport::Unix).map_err(|_| Error::Io)
        })
    }
    /// Unencrypted local development connection. Never sends credentials and
    /// never accepts a non-loopback destination or resolves a hostname.
    pub fn connect_tcp(
        address: SocketAddr,
        user: &str,
        database: &str,
        timeout: Duration,
    ) -> Result<Self, Error> {
        if !address.ip().is_loopback() || address.port()==0 { return Err(Error::InvalidInput); }
        Self::connect_with(user, database, None, timeout, || {
            TcpStream::connect_timeout(&address, timeout).map(Transport::Tcp).map_err(|_| Error::Io)
        })
    }
    /// Require SCRAM-SHA-256 over an explicit local socket. Only printable
    /// ASCII passwords are accepted until full SASLprep support is available.
    pub fn connect_password(
        path: &Path, user: &str, database: &str, password: &str, timeout: Duration,
    ) -> Result<Self, Error> {
        if !path.is_absolute() { return Err(Error::InvalidInput); }
        Self::connect_with(user, database, Some(password), timeout, || {
            UnixStream::connect(path).map(Transport::Unix).map_err(|_| Error::Io)
        })
    }
    /// Require SCRAM-SHA-256 on loopback TCP. No cleartext-password, MD5,
    /// trust-authentication fallback, DNS resolution or TLS is performed.
    pub fn connect_tcp_password(
        address: SocketAddr, user: &str, database: &str, password: &str, timeout: Duration,
    ) -> Result<Self, Error> {
        if !address.ip().is_loopback() || address.port()==0 { return Err(Error::InvalidInput); }
        Self::connect_with(user, database, Some(password), timeout, || {
            TcpStream::connect_timeout(&address, timeout).map(Transport::Tcp).map_err(|_| Error::Io)
        })
    }
    fn connect_with(
        user: &str,
        database: &str,
        password: Option<&str>,
        timeout: Duration,
        open: impl FnOnce() -> Result<Transport, Error>,
    ) -> Result<Self, Error> {
        if user.is_empty()
            || database.is_empty()
            || user.len() > 1024
            || database.len() > 1024
            || timeout.is_zero()
            || timeout > Duration::from_secs(60)
            || password.is_some_and(|p| !scram::valid_password(p))
        {
            return Err(Error::InvalidInput);
        }
        let mut body = 196610_u32.to_be_bytes().to_vec(); // protocol 3.2, negotiate older minor versions
        for (key, value) in [
            ("user", user),
            ("database", database),
            ("client_encoding", "UTF8"),
            ("DateStyle", "ISO"),
            ("TimeZone", "UTC"),
            ("application_name", "codetether-rust-api"),
        ] {
            wire::cstring(&mut body, key)?;
            wire::cstring(&mut body, value)?;
        }
        body.push(0);
        let mut startup = ((body.len() + 4) as u32).to_be_bytes().to_vec();
        startup.extend(body);
        let deadline = Instant::now() + timeout;
        let socket = open()?;
        let mut session = Self {
            socket,
            timeout,
            closed: false,
            minor: 2,
        };
        session.send(&startup, deadline)?;
        let (mut authenticated, mut utf8, mut negotiated) = (false, false, false);
        let mut scram = None;
        let mut scram_verified = false;
        let mut budget = 0;
        loop {
            let (tag, body) = session.receive(deadline, &mut budget)?;
            match tag {
                b'R' if !authenticated => {
                    let mut f = Fields(&body);
                    let auth = f.i32()?;
                    match auth {
                        0 => {
                            f.end()?;
                            if password.is_some() && !scram_verified { return Err(Error::Protocol); }
                            authenticated = true;
                        }
                        10 if password.is_some() && scram.is_none() && !scram_verified => {
                            if body.len()>4096 { return Err(Error::Limit); }
                            let mut supported = false;
                            loop {
                                let mechanism = f.string()?;
                                if mechanism.is_empty() { break; }
                                supported |= mechanism == "SCRAM-SHA-256";
                            }
                            f.end()?;
                            if !supported { return Err(Error::UnsupportedAuth); }
                            let (state, first) = scram::Scram::start()?;
                            let mut response = b"SCRAM-SHA-256\0".to_vec();
                            response.extend_from_slice(&(first.len() as u32).to_be_bytes());
                            response.extend_from_slice(first.as_bytes());
                            let mut packet = Vec::new();
                            wire::packet(&mut packet, b'p', &response)?;
                            session.send(&packet, deadline)?;
                            scram = Some(state);
                        }
                        11 if password.is_some() && scram.is_some() && !scram_verified => {
                            let response = scram.as_mut().unwrap().challenge(f.0, password.unwrap(), deadline)?;
                            let mut packet = Vec::new();
                            wire::packet(&mut packet, b'p', response.as_bytes())?;
                            session.send(&packet, deadline)?;
                        }
                        12 if scram.is_some() && !scram_verified => {
                            scram.take().unwrap().finish(f.0)?;
                            scram_verified = true;
                        }
                        _ => return Err(Error::UnsupportedAuth),
                    }
                }
                b'v' if !negotiated => {
                    let mut f = Fields(&body);
                    // PostgreSQL sends PG_PROTOCOL_LATEST as a packed major/minor.
                    let version = f.i32()?;
                    if version >> 16 != 3 || version & 0xffff > 2 || f.i32()? != 0 {
                        return Err(Error::Protocol);
                    }
                    f.end()?;
                    session.minor = (version & 0xffff) as u32;
                    negotiated = true;
                }
                b'S' => {
                    if parameter(&body)? {
                        utf8 = true;
                    }
                }
                b'K' if authenticated && (8..=260).contains(&body.len()) => {}
                b'N' => {
                    wire::server_error(&body)?;
                }
                b'E' => return Err(wire::server_error(&body)?),
                b'Z' if authenticated && utf8 && body == b"I" => return Ok(session),
                _ => return Err(Error::Protocol),
            }
        }
    }
    pub fn protocol_minor(&self) -> u32 {
        self.minor
    }
    /// Execute one statement with separate text/NULL bind parameters. Any I/O,
    /// server or protocol error closes this session; callers must not retry a
    /// possibly committed write. Transaction commands are explicit statements.
    pub fn query(&mut self, sql: &str, parameters: &[Option<&str>]) -> Result<ResultSet, Error> {
        if self.closed {
            return Err(Error::Closed);
        }
        let packet = wire::query(sql, parameters)?;
        let result = self.execute(&packet);
        if result.is_err() {
            self.closed = true;
            let _ = self.socket.shutdown(Shutdown::Both);
        }
        result
    }
    fn execute(&mut self, packet: &[u8]) -> Result<ResultSet, Error> {
        let deadline = Instant::now() + self.timeout;
        self.send(packet, deadline)?;
        let mut result = ResultSet {
            columns: vec![],
            rows: vec![],
            command: String::new(),
            transaction: Transaction::Idle,
        };
        let (mut step, mut budget) = (0, 0);
        loop {
            let (tag, body) = self.receive(deadline, &mut budget)?;
            let mut f = Fields(&body);
            match tag {
                b'1' if step == 0 => {
                    f.end()?;
                    step = 1;
                }
                b'2' if step == 1 => {
                    f.end()?;
                    step = 2;
                }
                b'n' if step == 2 => {
                    f.end()?;
                    step = 3;
                }
                b'T' if step == 2 => {
                    let count = f.u16()?;
                    if count > 1024 {
                        return Err(Error::Limit);
                    }
                    for _ in 0..count {
                        result.columns.push(f.string()?.into());
                        f.take(16)?;
                        if f.u16()? != 0 {
                            return Err(Error::Protocol);
                        }
                    }
                    f.end()?;
                    step = 3;
                }
                b'D' if step == 3 => {
                    let count = f.u16()?;
                    if count != result.columns.len() || result.rows.len() >= 100_000 {
                        return Err(Error::Limit);
                    }
                    let mut row = Vec::with_capacity(count);
                    for _ in 0..count {
                        let len = f.i32()?;
                        row.push(if len == -1 {
                            None
                        } else if len < 0 {
                            return Err(Error::Protocol);
                        } else {
                            Some(
                                std::str::from_utf8(f.take(len as usize)?)
                                    .map_err(|_| Error::Protocol)?
                                    .into(),
                            )
                        });
                    }
                    f.end()?;
                    result.rows.push(row);
                }
                b'C' if step == 3 => {
                    result.command = f.string()?.into();
                    f.end()?;
                    step = 4;
                }
                b'I' if step == 3 => {
                    f.end()?;
                    step = 4;
                }
                b'Z' if step == 4 => {
                    result.transaction = match body.as_slice() {
                        b"I" => Transaction::Idle,
                        b"T" => Transaction::InTransaction,
                        b"E" => Transaction::Failed,
                        _ => return Err(Error::Protocol),
                    };
                    return Ok(result);
                }
                b'S' => {
                    parameter(&body)?;
                }
                b'N' => {
                    wire::server_error(&body)?;
                }
                b'E' => return Err(wire::server_error(&body)?),
                _ => return Err(Error::Protocol),
            }
        }
    }
    fn send(&mut self, mut bytes: &[u8], deadline: Instant) -> Result<(), Error> {
        while !bytes.is_empty() {
            self.socket
                .set_write_timeout(Some(remaining(deadline)?))
                .map_err(|_| Error::Io)?;
            let n = self.socket.write(bytes).map_err(|_| Error::Io)?;
            if n == 0 {
                return Err(Error::Io);
            }
            bytes = &bytes[n..];
        }
        Ok(())
    }
    fn exact(&mut self, mut bytes: &mut [u8], deadline: Instant) -> Result<(), Error> {
        while !bytes.is_empty() {
            self.socket
                .set_read_timeout(Some(remaining(deadline)?))
                .map_err(|_| Error::Io)?;
            let n = self.socket.read(bytes).map_err(|_| Error::Io)?;
            if n == 0 {
                return Err(Error::Io);
            }
            bytes = &mut bytes[n..];
        }
        Ok(())
    }
    fn receive(&mut self, deadline: Instant, budget: &mut usize) -> Result<(u8, Vec<u8>), Error> {
        let mut header = [0; 5];
        self.exact(&mut header, deadline)?;
        let length = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
        if !(4..=wire::FRAME_LIMIT).contains(&length) {
            return Err(Error::Limit);
        }
        *budget += length + 1;
        if *budget > 64 * 1024 * 1024 {
            return Err(Error::Limit);
        }
        let mut body = vec![0; length - 4];
        self.exact(&mut body, deadline)?;
        Ok((header[0], body))
    }
}
fn remaining(deadline: Instant) -> Result<Duration, Error> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(Error::Io)
}
fn parameter(body: &[u8]) -> Result<bool, Error> {
    let mut f = Fields(body);
    let key = f.string()?;
    let value = f.string()?;
    f.end()?;
    if key == "client_encoding" && value != "UTF8" {
        return Err(Error::Protocol);
    }
    Ok(key == "client_encoding")
}

pub mod worker_events;

pub mod worker_pending;

pub mod worker_runs;

pub mod worker_input;

mod release_session;

pub mod loop_completion;
pub mod loop_dispatch;
pub mod loop_worker;
pub mod loop_runtime;
pub mod loop_maintenance;

mod decision_audit;
pub mod task_status_audit;

pub mod loop_http;

mod loop_listing;

mod loop_mutation;

pub mod decision_http;

pub mod proactive_status;

mod health_config;
pub mod health_http;

pub mod health_queue;

pub mod health_worker;

mod rule_condition;
pub mod rule_dispatch;

pub mod rule_scan;

pub mod rule_runtime;

pub mod health_rules;

pub mod health_rule_worker;

pub mod rule_http;

mod rule_mutation;

pub mod cron_worker;

mod health_metric;

pub mod profile_http;

mod profile_mutation;

pub mod profile_assignment;

pub mod agent_definition_http;

mod agent_definition_mutation;

pub mod workspace_registration;

mod workspace_request;

pub mod task_output;
pub mod task_output_http;

pub mod task_output_stream;

mod output_transcript;
pub mod forgejo_transcript;
mod forgejo_runtime;
pub mod forgejo_worker;

pub mod queue_runs;
pub mod queue_summary;
pub mod queue_admin;

pub mod notifications;

pub mod notification_runtime;

pub mod notification_webhook;

pub mod webhook_config;
pub mod notification_worker;
pub mod notification_job;
pub mod email_config;
pub mod email_contact;

pub mod notification_email;

pub mod email_inbound;

pub mod email_http;
pub mod email_debug;
pub mod email_preview;

pub mod a2a_http;

mod a2a_submit;

mod a2a_stream;

pub mod workflow_monitor;

pub mod analytics_reports;

pub mod analytics_queue;

pub mod analytics_identity;

pub mod analytics_track;

pub mod crash_reports;

pub mod finops_costs;

pub mod finops_alerts;

pub mod finops_recommendations;

pub mod finops_generate;

pub mod finops_snapshots;

pub mod finops_forecast;

pub mod finops_policies;

pub mod finops_evaluate;

pub mod finops_guard;

pub mod finops_anomalies;

pub mod token_recent;

pub mod token_summary;

pub mod token_limit;

pub mod token_config;

pub mod token_pricing;

pub mod token_pricing_write;

pub mod token_credits;

pub mod token_budget;

pub mod transcript_ingest;

pub mod session_view;

pub mod stripe_meter;

pub mod billing_usage;

pub mod funnel_state;

pub mod cronjob_history;

pub mod cronjob_read;

pub mod cronjob_create;

pub mod cronjob_mutation;

pub mod cronjob_dispatch;

pub mod cronjob_trigger;

pub mod cronjob_scan;

pub mod cronjob_runtime;

pub mod cronjob_worker;

pub mod cronjob_reconcile;

pub mod cron_reconcile_worker;

pub mod conversion_stats;
pub mod conversion_record;
pub mod conversion_delivery;

pub mod conversion_retry;

pub mod funnel_snapshot;

pub mod funnel_worker;

pub mod marketing_playbooks;

pub mod playbook_admission;

pub mod playbook_execution;

pub mod playbook_http;

pub mod playbook_status;

pub mod playbook_events;

pub mod user_subscription;
pub mod stripe_webhook;
pub mod stripe_processing;
pub mod tenant_subscription;
pub mod stripe_invoice;
pub mod user_checkout;
pub mod stripe_dispatch;
pub mod stripe_instance;
pub mod billing_worker;
pub mod conversion_forward;
pub mod conversion_rules;

pub mod stripe_creation;

pub mod billing_portal;

pub mod billing_portal_http;

pub mod billing_checkout;

pub mod user_billing_status;

pub mod tenant_invoices;

pub mod tenant_subscription_read;

pub mod tenant_billing_operations;

pub mod tenant_portal;

pub mod tenant_checkout;

pub mod tenant_setup;

pub mod tenant_subscription_write;

pub mod marketing_automation;

pub mod marketing_worker;

pub mod marketing_status;

pub mod marketing_rules;

pub mod marketing_loop;

pub mod admin_directory;

pub mod admin_email;

pub mod admin_metrics;

pub mod admin_health;

pub mod admin_instances;
pub mod admin_dashboard;

pub mod admin_instance_control;

mod admin_instance_delete;

pub mod admin_policy;

pub mod admin_rbac;

pub mod admin_rbac_users;

pub mod admin_role_assignment;

pub mod agent_identity_binding;

pub mod agent_identity_operation;

pub mod agent_identity_provision;

pub mod automation_read;

pub mod automation_cancel;

pub mod automation_info;

mod automation_input;

pub mod automation_create;

pub mod dispatch_read;

pub mod dispatch_operation;

mod dispatch_input;
pub mod dispatch_create;

pub mod agent_trigger_operation;

pub mod agent_trigger_execute;

pub mod agent_trigger_input;
pub mod agent_trigger_admit;

pub mod agent_trigger_config;
pub mod agent_trigger_http;

pub mod agent_trigger_queue;

pub mod workspace_agent_status;

pub mod workspace_watch;

pub mod agent_runtime_config;
pub mod agent_stop;

pub mod workspace_message;

pub mod session_worker_status;

pub mod knative_cleanup;

pub mod knative_cleanup_execute;

pub mod knative_cleanup_cycle;

pub mod knative_cleanup_worker;

pub mod knative_cleanup_legacy;

pub mod knative_cleanup_discovery;

pub mod stuck_tasks;

pub mod task_requeue;

pub mod stuck_recovery;

pub mod reaper_worker;
pub mod reaper_health;

pub mod forgejo_terminal;

pub mod temporal_signals;

pub mod forgejo_review_admission;

pub mod forgejo_review_runtime;

pub mod forgejo_active_task;

pub mod forgejo_review_delivery;

pub mod forgejo_review_snapshot;

pub mod forgejo_review_prepare;

pub mod forgejo_chunk_admission;

pub mod forgejo_owner_runtime;

pub mod forgejo_chunk_result;

pub mod forgejo_review_aggregate;

pub mod forgejo_owner_delivery;

pub mod forgejo_owner_finish;

pub mod forgejo_owner_cancel;

pub mod forgejo_owner_progress;

pub mod forgejo_owner_create;

pub mod forgejo_owner_pending;

pub mod forgejo_owner_deadlines;

pub mod forgejo_owner_retry;

pub mod forgejo_owner_job;

pub mod forgejo_owner_ci;

pub mod forgejo_review_inbox;
pub mod forgejo_webhook;
pub mod forgejo_enrollments;
pub mod forgejo_review_consume;
pub mod forgejo_execution_ownership;
pub mod forgejo_recovery_context;
pub mod forgejo_recovery_admission;
pub mod forgejo_recovery_runtime;
pub mod forgejo_recovery_outcome;
pub mod forgejo_recovery_cancel;
mod forgejo_recovery_job;
pub mod forgejo_recovery_diagnostic;
pub mod forgejo_merge_context;
pub mod forgejo_merge_journal;

pub mod forgejo_merge_runtime;

mod forgejo_merge_job;

pub mod task_job_launch;

pub mod task_job_runtime;
mod task_job_scheduler;

pub mod task_progress;

pub mod silent_runs;

pub mod extended_claim;

pub mod worker_discovery;

mod post_clone;

pub mod github_inbox;
pub mod github_webhook;
pub mod github_admission;
pub mod github_runtime;
pub mod github_pending;
pub mod github_process;
mod github_clone;

pub mod github_comments;

pub mod github_publish;

mod github_notice;

pub mod github_reconcile;

pub mod github_failure;

pub mod github_success;

pub mod github_success_runtime;

pub mod github_reject_completion;

pub mod github_review_admission;

pub mod github_reviews;

pub mod github_review_publish;

pub mod github_review_completed;

pub mod github_review_runtime;

pub mod github_review_reconcile;

pub mod github_review_recovery;

pub mod github_fix_admission;

pub mod github_fix_runtime;

pub mod github_fix_scheduler;

pub mod github_merges;

pub mod github_merge_execute;

pub mod github_merge_review;

pub mod github_merge_runtime;

pub mod github_merge_scheduler;

pub mod github_merge_reconcile;

pub mod github_merge_recovery;

pub mod github_workflow;

pub mod github_session;

pub mod github_statuses;

pub mod github_status_publish;

pub mod github_status_task;

pub mod github_status_scheduler;

pub mod github_checks;

pub mod github_check_publish;

pub mod github_check_task;

pub mod github_check_scheduler;

pub mod github_worker;

pub mod github_progress;

pub mod github_progress_scheduler;

pub mod github_issues;

pub mod github_issue_publish;

pub mod github_incident_reports;

pub mod github_incident_plan;

pub mod github_incident_runtime;

pub mod github_incident_http;

mod github_incident_receipt;

pub mod ralph_logs;

pub mod ralph_runs;

pub mod ralph_stream;

pub mod ralph_execution;

pub mod ralph_tick;

pub mod ralph_runtime;
pub mod ralph_worker;

pub mod ralph_create;

pub mod ralph_cancel;

pub mod ralph_recover;

pub mod prd_sessions;

pub mod prd_input;
pub mod prd_chat;

mod prd_completion;

mod mcp_ralph;

pub mod mcp_models;
pub mod provider_catalog;
pub mod provider_keys;
pub mod vault_status;

mod mcp_workspaces;

mod mcp_queue;

mod mcp_registry;

mod mcp_agent_discovery;

mod mcp_task_create;

mod mcp_messages;

mod mcp_send_message;

mod mcp_send_to_agent;

mod deadline_recovery;

pub mod workspace_remove;

pub mod workspace_remove_http;

pub mod spotless_operation;

mod mcp_spotless;

pub mod tenant_provision;

pub mod tenant_provisioning;

pub mod tenant_provisioning_secrets;

pub mod tenant_signup;

pub mod tenant_signup_stored;

pub mod signup_intake;

pub mod tenant_signup_http;

pub mod signup_admission;
pub mod signup_runtime;

pub mod tenant_dns;

pub mod tenant_instance_resources;

pub mod tenant_instance_provisioning;

pub mod tenant_instance_reconcile;

pub mod spiffe_service;

pub mod okr;

pub mod runtime_sessions;

pub mod agent_status;

pub mod workspace_download;

pub mod workspace_sync;

pub mod workspace_upload;

mod execution_clone;

pub mod git_credential_http;

pub mod git_credential_management;

pub mod workspace_event_source;

pub mod workspace_stream;

pub mod local_workspace_stream;

pub mod monitor_messages;

pub mod monitor_http;

pub mod monitor_import;

pub mod monitor_registry;

pub mod monitor_intervention;

pub mod monitor_events;
pub mod monitor_stream;

pub mod monitor_export;

pub mod monitor_export_http;

pub mod voice_http;

pub mod livekit_token;

pub mod mcp_media;

pub mod mcp_builtin;

pub mod agent_memory;
pub mod mcp_memory;

pub mod health_sql_probe;

pub mod rule_events;
pub mod mcp_events;

pub mod rule_event_worker;

pub mod github_host;

pub mod forgejo_controls;

pub mod forgejo_control_http;

pub mod forgejo_issue_inbox;

pub mod forgejo_task_creation;

pub mod forgejo_issue_plans;

mod forgejo_issue_runtime;

pub mod forgejo_issue_dispatch;

pub mod forgejo_issue_consumer;

pub mod forgejo_workflow_journal;

pub mod forgejo_prepare_admission;

pub mod forgejo_prepare_observation;

pub mod forgejo_workflow_scheduler;

pub mod forgejo_triage_context;
pub mod forgejo_triage_intent;
pub mod forgejo_triage_execution;
pub mod forgejo_triage_comment;
pub mod forgejo_triage_close;
pub mod forgejo_finalization_status;
pub mod forgejo_finalization_comment;
pub mod forgejo_workflow_timer;
pub mod forgejo_workflow_review_target;
pub mod forgejo_workflow_review_admission;
pub mod forgejo_workflow_review_publication;

pub mod forgejo_native_controls;

pub mod forgejo_workflow_owner_attach;

pub mod forgejo_workflow_owner_result;

pub mod forgejo_workflow_owner_cancel;

pub mod forgejo_workflow_recovery_attach;

pub mod forgejo_workflow_recovery_review;

pub mod forgejo_remediation_inbox;

pub mod forgejo_remediation_verification;

pub mod forgejo_remediation_creation;

pub mod forgejo_remediation_admission;

mod forgejo_remediation_finalization;

pub mod forgejo_remediation_scheduler;

pub mod forgejo_remediation_http;

mod execution_cancellation;

pub mod worker_cancellation;

pub mod forgejo_status_inbox;

pub mod forgejo_status_resolution;

pub mod forgejo_status_admission;

pub mod forgejo_status_scheduler;
mod forgejo_status_runtime;

mod forgejo_status_http;

pub mod forgejo_legacy_recovery;

pub mod forgejo_legacy_admission;

pub mod forgejo_recovery_http;

pub mod forgejo_legacy_transfer;

pub mod forgejo_legacy_group;

pub mod forgejo_legacy_scheduler;

pub mod forgejo_legacy_task;

pub mod forgejo_owner_control;

pub mod forgejo_legacy_cancel;

pub mod forgejo_legacy_cancel_http;

pub mod rls_admin;
pub mod boards;
pub mod tickets;
pub mod ticket_claim;
pub mod board_reaper;
pub mod ticket_forgejo;
pub mod mcp_boards;
pub mod forgejo_board_sync;
pub mod board_events_http;
