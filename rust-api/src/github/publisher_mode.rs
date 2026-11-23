//! GITHUB_APP_STATUS_PUBLISHER values shared with the former Python publisher.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Checks,
    Statuses,
    Off,
}
impl Mode {
    /// Unknown settings retain the established Checks default. Hosts may log
    /// invalid configuration separately; no environment is read implicitly.
    pub fn from_setting(value: Option<&str>) -> Self {
        match value.unwrap_or("").trim().to_ascii_lowercase().as_str() {
            "off" => Self::Off,
            "status" | "statuses" | "commit-status" | "commit_status" | "commit-statuses"
            | "commit_statuses" => Self::Statuses,
            _ => Self::Checks,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retains_legacy_aliases_and_default() {
        for input in [
            None,
            Some(""),
            Some("checks"),
            Some("check"),
            Some("check-runs"),
            Some("check_runs"),
            Some("invalid"),
        ] {
            assert_eq!(Mode::from_setting(input), Mode::Checks);
        }
        for input in [
            "status",
            "statuses",
            "commit-status",
            "commit_status",
            "commit-statuses",
            "commit_statuses",
            " STATUSES ",
        ] {
            assert_eq!(Mode::from_setting(Some(input)), Mode::Statuses);
        }
        assert_eq!(Mode::from_setting(Some(" OFF ")), Mode::Off);
    }
}
