//! Reload an operator-provisioned SPIFFE bundle for each authentication.
use super::spiffe::{Error, TrustedBundle, VerifiedSvid};
use std::{fs, io::Read, path::PathBuf};

/// Configuration stays pinned while trusted key material can rotate. The file
/// must be updated atomically by its trusted owner. No stale keys are retained.
/// Rotation does not extend the configured deadline or trust a different domain.
#[derive(Clone)]
pub struct BundleFile {
    path: PathBuf,
    domain: String,
    audience: String,
    issuer: Option<String>,
    valid_until: i64,
}
impl BundleFile {
    pub fn new(
        path: PathBuf,
        domain: String,
        audience: String,
        issuer: Option<String>,
        valid_until: i64,
    ) -> Result<Self, Error> {
        if !path.is_absolute() {
            return Err(Error::Configuration);
        }
        let source = Self {
            path,
            domain,
            audience,
            issuer,
            valid_until,
        };
        source.load()?;
        Ok(source)
    }
    fn load(&self) -> Result<TrustedBundle, Error> {
        if !fs::metadata(&self.path)
            .map_err(|_| Error::BundleUnavailable)?
            .is_file()
        {
            return Err(Error::BundleUnavailable);
        }
        let file = fs::File::open(&self.path).map_err(|_| Error::BundleUnavailable)?;
        let metadata = file.metadata().map_err(|_| Error::BundleUnavailable)?;
        if !metadata.is_file() || metadata.len() > 262144 {
            return Err(Error::BundleUnavailable);
        }
        let mut bundle = String::new();
        file.take(262145)
            .read_to_string(&mut bundle)
            .map_err(|_| Error::BundleUnavailable)?;
        TrustedBundle::new(
            &self.domain,
            &self.audience,
            self.issuer.clone(),
            &bundle,
            self.valid_until,
        )
    }
    pub fn verify(&self, compact: &str, now: i64) -> Result<VerifiedSvid, Error> {
        if now >= self.valid_until {
            return Err(Error::ExpiredBundle);
        }
        self.load()?.verify(compact, now)
    }
}
