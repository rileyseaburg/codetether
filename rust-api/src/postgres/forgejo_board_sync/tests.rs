//! Pure behavior tests; no database, mocks, or external services.
use super::{target_category_for_pr, webhook_actor};
use crate::boards::WorkflowCategory::{Done, InProgress, InReview, Ready};

#[test]
fn webhook_identity_preserves_tenant_and_uses_dedicated_actor() {
    for tenant in ["tenant-a", "tenant-b", "", "租户"] {
        let actor = webhook_actor(tenant);
        assert_eq!(actor.tenant_id, tenant);
        assert_eq!(actor.user_id, "forgejo-webhook");
        assert_eq!(actor.actor_type, "forgejo_webhook");
    }
    assert_ne!(webhook_actor("tenant-a"), webhook_actor("tenant-b"));
}

#[test]
fn every_pr_state_and_draft_flag_obeys_precedence() {
    let cases = [
        ("merged", Some(Done), Some(Done)),
        ("closed", Some(Ready), Some(Ready)),
        ("draft", Some(InProgress), Some(InProgress)),
        ("open", Some(InReview), Some(InProgress)),
        ("deleted", None, Some(InProgress)),
        ("unknown", None, Some(InProgress)),
        ("", None, Some(InProgress)),
        ("OPEN", None, Some(InProgress)),
        (" merged ", None, Some(InProgress)),
    ];
    for (state, regular, draft) in cases {
        for (is_draft, expected) in [(false, regular), (true, draft)] {
            assert_eq!(target_category_for_pr(state, is_draft), expected,
                "state={state:?}, is_draft={is_draft}");
        }
    }
}