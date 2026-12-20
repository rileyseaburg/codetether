//! Pure policy tests, without database substitutes.
use super::{reaper::expired_lease_target, system_actor, task_sync::is_terminal_task_status};
use crate::boards::WorkflowCategory::{Blocked, Ready};

#[test]
fn retries_below_limit_return_to_ready() {
    for (attempts, maximum) in [(0, 5), (4, 5), (i64::MIN, i64::MAX)] {
        assert_eq!(expired_lease_target(attempts, maximum), (Ready, None));
    }
}

#[test]
fn exhausted_retries_block_at_and_above_limit() {
    for (attempts, maximum) in [(5, 5), (6, 5), (0, 0), (i64::MAX, i64::MAX)] {
        assert_eq!(expired_lease_target(attempts, maximum),
            (Blocked, Some("max_attempts_exceeded")));
    }
}

#[test]
fn all_terminal_statuses_are_recognized() {
    for status in ["completed", "failed", "cancelled", "rejected"] {
        assert!(is_terminal_task_status(status), "{status}");
    }
}

#[test]
fn nonterminal_and_inexact_statuses_are_rejected() {
    for status in ["", "queued", "pending", "assigned", "running", "expired",
        "Completed", "completed ", "canceled", "unknown"] {
        assert!(!is_terminal_task_status(status), "{status}");
    }
}

#[test]
fn system_actor_preserves_tenant_and_uses_fixed_identity() {
    for tenant in ["tenant-a", "tenant-b", "", "ténant"] {
        let actor = system_actor(tenant);
        assert_eq!(actor.tenant_id, tenant);
        assert_eq!(actor.user_id, "board-reaper");
        assert_eq!(actor.actor_type, "system");
    }
}