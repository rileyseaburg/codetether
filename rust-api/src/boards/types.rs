//! Wire enums and bounded ticket priority.
//! ```rust
//! assert_eq!(codetether_api::boards::Priority::new(2).unwrap().value(), 2);
//! ```
macro_rules! string_enum {
    ($(#[$doc:meta])* $name:ident { $($variant:ident => $wire:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name { $(#[doc = concat!("Wire spelling: `", $wire, "`.")] $variant),+ }
        impl $name {
            /// Parse an exact wire spelling, rejecting unknown values.
            #[doc = concat!("```rust\nassert!(codetether_api::boards::types::", stringify!($name), "::parse(\"invalid\").is_none());\n```")]
            pub fn parse(value: &str) -> Option<Self> {
                match value { $($wire => Some(Self::$variant),)+ _ => None }
            }
            /// Return the stable lowercase wire spelling.
            #[doc = concat!("```rust\nuse codetether_api::boards::types::", stringify!($name), ";\nlet value = ", stringify!($name), "::parse(\"", string_enum!(@first $($wire),+), "\").unwrap();\nassert_eq!(", stringify!($name), "::parse(value.as_str()), Some(value));\n```")]
            pub fn as_str(self) -> &'static str { match self { $(Self::$variant => $wire),+ } }
        }
    };
    (@first $first:literal $(, $rest:literal)*) => { $first };
}
string_enum! {
    /// The kind of work represented by a ticket.
    /// ```rust
    /// use codetether_api::boards::TicketType;
    /// assert_eq!(TicketType::Task.as_str(), "task");
    /// ```
    TicketType { Epic => "epic", Story => "story", Task => "task", Bug => "bug", Chore => "chore", Review => "review" }
}
string_enum! {
    /// The purpose of a worker's claim.
    /// ```rust
    /// use codetether_api::boards::ClaimRole;
    /// assert_eq!(ClaimRole::Implement.as_str(), "implement");
    /// ```
    ClaimRole { Triage => "triage", Prepare => "prepare", Implement => "implement", Review => "review", Fix => "fix", Remediate => "remediate", Verify => "verify" }
}
string_enum! {
    /// The direction and scope of Forgejo synchronization.
    /// ```rust
    /// use codetether_api::boards::ForgejoSyncMode;
    /// assert_eq!(ForgejoSyncMode::LinkOnly.as_str(), "link_only");
    /// ```
    ForgejoSyncMode { None => "none", LinkOnly => "link_only", MirrorOutbound => "mirror_outbound", Bidirectional => "bidirectional" }
}
string_enum! {
    /// A directed relationship between tickets.
    /// ```rust
    /// use codetether_api::boards::RelationType;
    /// assert_eq!(RelationType::Blocks.as_str(), "blocks");
    /// ```
    RelationType { Blocks => "blocks", RelatesTo => "relates_to", Duplicates => "duplicates" }
}
/// Ticket priority in the inclusive range zero through four.
/// ```rust
/// use codetether_api::boards::Priority;
/// assert_eq!(Priority::new(5), None);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Priority(u8);
impl Priority {
    /// Construct a priority only when its level is within bounds.
    /// ```rust
    /// assert!(codetether_api::boards::Priority::new(4).is_some());
    /// ```
    pub fn new(level: u8) -> Option<Self> { (level <= 4).then_some(Self(level)) }
    /// Read the validated priority level.
    /// ```rust
    /// assert_eq!(codetether_api::boards::Priority::new(0).unwrap().value(), 0);
    /// ```
    pub fn value(self) -> u8 { self.0 }
}