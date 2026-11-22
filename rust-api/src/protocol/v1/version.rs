//! Version selection for the clean-cutover interface. The router supplies all
//! header/query occurrences; conflicting or duplicate declarations are invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionError {
    Invalid,
    Unsupported,
}
pub fn require_current(values: &[&str]) -> Result<(), VersionError> {
    let value = match values {
        [] => return Err(VersionError::Unsupported), // absent means legacy 0.3
        [value] => value.trim(),
        _ => return Err(VersionError::Invalid),
    };
    if value.is_empty() {
        return Err(VersionError::Unsupported);
    }
    let components: Vec<_> = value.split('.').collect();
    if !(2..=3).contains(&components.len())
        || components
            .iter()
            .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(VersionError::Invalid);
    }
    // Patch numbers do not participate in A2A wire compatibility.
    if components[0] == "1" && components[1] == "0" {
        Ok(())
    } else {
        Err(VersionError::Unsupported)
    }
}
