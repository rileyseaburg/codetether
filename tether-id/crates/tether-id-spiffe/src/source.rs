//! Fail-closed JWT-SVID sources (rotating file and SPIRE Workload API socket validation).

use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::Error;

/// Source capable of providing a fresh SPIFFE JWT-SVID in memory.
pub trait SvidSource {
    /// Fetch a current JWT-SVID wrapped in [`Zeroizing`] memory.
    fn fetch_jwt_svid(&self) -> Result<Zeroizing<String>, Error>;
}

/// Rotating file-backed JWT-SVID source (matches `spiffe-helper` / SpotlessBinCo VROOM).
///
/// Re-reads the file on every call so rotated tokens take effect without restart,
/// and fails closed if the file is unreadable or empty.
#[derive(Clone, Debug)]
pub struct RotatingFileSvidSource {
    path: PathBuf,
}

impl RotatingFileSvidSource {
    /// Create a source pointing to an absolute file path.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, Error> {
        let path = path.into();
        if !path.is_absolute() {
            return Err(Error::InvalidSource(format!(
                "SVID file path must be absolute: {}",
                path.display()
            )));
        }
        Ok(Self { path })
    }

    /// Configured file path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl SvidSource for RotatingFileSvidSource {
    fn fetch_jwt_svid(&self) -> Result<Zeroizing<String>, Error> {
        let content = std::fs::read_to_string(&self.path).map_err(|e| {
            Error::SourceUnavailable(format!("cannot read {}: {e}", self.path.display()))
        })?;
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err(Error::SourceUnavailable(format!(
                "{} is empty",
                self.path.display()
            )));
        }
        Ok(Zeroizing::new(trimmed.to_string()))
    }
}

/// Validated `SPIFFE_ENDPOINT_SOCKET` Unix domain socket path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkloadSocketPath(PathBuf);

impl WorkloadSocketPath {
    /// Parse a `unix:///absolute/path.sock` URI per the SPIFFE Workload Endpoint spec.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        const PREFIX: &str = "unix://";
        let rest = raw
            .strip_prefix(PREFIX)
            .ok_or_else(|| Error::InvalidSource("socket must start with unix://".into()))?;
        let path = PathBuf::from(rest);
        if !path.is_absolute() || rest.contains('\0') {
            return Err(Error::InvalidSource(
                "socket path must be an absolute path without NUL bytes".into(),
            ));
        }
        Ok(Self(path))
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }
}
