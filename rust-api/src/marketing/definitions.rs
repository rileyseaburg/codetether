use super::{Action, Condition, Step};
pub fn steps(name: &str) -> Option<&'static [Step]> {
    match name {
        "roas_recovery" => Some(&[
            Step {
                name: "fetch_report",
                description: "Pull current performance report to identify weak campaigns",
                action: Action::FetchReport,
                condition: Condition::Unconditional,
            },
            Step {
                name: "pause_weak_campaigns",
                description: "Run ad sync with optimization to pause underperformers",
                action: Action::AdSync { dry_run: false },
                condition: Condition::PreviousSuccess,
            },
            Step {
                name: "generate_fresh_creative",
                description: "Generate a new video ad with a different angle",
                action: Action::GenerateVideo {
                    script_style: "problem_focused",
                },
                condition: Condition::PreviousSuccess,
            },
            Step {
                name: "snapshot_funnel",
                description: "Snapshot FunnelBrain state before variant changes",
                action: Action::SnapshotFunnel,
                condition: Condition::Always,
            },
        ]),
        "conversion_spike" => Some(&[
            Step {
                name: "fetch_report",
                description: "Pull performance report to confirm spike",
                action: Action::FetchReport,
                condition: Condition::Unconditional,
            },
            Step {
                name: "scale_winners",
                description: "Run ad sync to scale up winning campaigns",
                action: Action::AdSync { dry_run: false },
                condition: Condition::PreviousSuccess,
            },
            Step {
                name: "snapshot_funnel",
                description: "Snapshot winning funnel state for future reference",
                action: Action::SnapshotFunnel,
                condition: Condition::Always,
            },
        ]),
        "creative_refresh" => Some(&[
            Step {
                name: "fetch_report",
                description: "Pull current metrics",
                action: Action::FetchReport,
                condition: Condition::Unconditional,
            },
            Step {
                name: "generate_result_video",
                description: "Generate result-focused video creative",
                action: Action::GenerateVideo {
                    script_style: "result_focused",
                },
                condition: Condition::Unconditional,
            },
            Step {
                name: "generate_comparison_video",
                description: "Generate comparison-focused video creative",
                action: Action::GenerateVideo {
                    script_style: "comparison",
                },
                condition: Condition::Always,
            },
        ]),
        _ => None,
    }
}
