//! Fractional ordering with explicit rebalance signaling.
//! ```rust
//! assert_eq!(codetether_api::boards::rank::rank_between(None, None), Some(1000.0));
//! ```
/// Spacing used for initial ranks and rebalancing.
/// ```rust
/// assert_eq!(codetether_api::boards::rank::RANK_STEP, 1000.0);
/// ```
pub const RANK_STEP: f64 = 1000.0;
/// Gaps at or below this size require rebalancing.
/// ```rust
/// assert_eq!(codetether_api::boards::rank::MIN_GAP, 1e-6);
/// ```
pub const MIN_GAP: f64 = 1e-6;
/// Choose a rank by the frozen arithmetic, or signal invalid neighbors/gaps.
/// ```rust
/// use codetether_api::boards::rank::rank_between;
/// assert_eq!(rank_between(Some(1000.0), Some(2000.0)), Some(1500.0));
/// ```
pub fn rank_between(before: Option<f64>, after: Option<f64>) -> Option<f64> {
    let rank = match (before, after) {
        (None, None) => RANK_STEP,
        (Some(b), None) if b.is_finite() => b + RANK_STEP,
        (None, Some(a)) if a.is_finite() => a - RANK_STEP,
        (Some(b), Some(a)) if b.is_finite() && a.is_finite() && a > b && a - b > MIN_GAP => {
            return Some(b + (a - b) / 2.0);
        }
        _ => return None,
    };
    rank.is_finite().then_some(rank)
}
/// Assign increasing ranks in input order, starting at one step.
/// ```rust
/// use codetether_api::boards::rank::rebalance_ranks;
/// assert_eq!(rebalance_ranks(2), vec![1000.0, 2000.0]);
/// ```
pub fn rebalance_ranks(count: usize) -> Vec<f64> {
    (0..count).map(|index| (index as f64 + 1.0) * RANK_STEP).collect()
}