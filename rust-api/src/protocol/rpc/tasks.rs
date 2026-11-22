//! Task authorization contract shared by policy, conversations and A2A 1.0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessError {
    Unauthenticated,
    Forbidden,
    Unavailable,
}
/// Implementations must verify identity, permission, and resource tenancy.
/// This is an integration boundary, not itself an identity verifier.
pub trait TaskAccess {
    fn check(&self, permission: &str, task_id: &str) -> Result<(), AccessError>;
}
