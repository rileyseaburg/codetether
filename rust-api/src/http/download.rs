//! Finite file downloads with known length, bounded reads and fresh authority.
//! Callers supply an immutable staged file; this transport never resolves paths.
use super::{Response, response::write_head};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
pub struct Download {
    file: File,
    remaining: u64,
    headers: Vec<u8>,
    until: Instant,
    authorize: Box<dyn Fn() -> bool + Send>,
}
impl Download {
    pub fn new(
        mut file: File,
        headers: Vec<(String, String)>,
        lifetime: Duration,
        authorize: impl Fn() -> bool + Send + 'static,
    ) -> io::Result<Self> {
        if lifetime.is_zero() || lifetime > Duration::from_secs(900) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        file.seek(SeekFrom::Start(0))?;
        let mut encoded = Vec::new();
        write_head(
            &mut encoded,
            &Response {
                status: 200,
                headers,
                body: vec![],
            },
            metadata.len(),
        )?;
        Ok(Self {
            file,
            remaining: metadata.len(),
            headers: encoded,
            until: Instant::now() + lifetime,
            authorize: Box::new(authorize),
        })
    }
    fn check(&self, shutdown: &AtomicBool) -> io::Result<()> {
        if shutdown.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if Instant::now() >= self.until {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if !(self.authorize)() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if Instant::now() >= self.until || shutdown.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }
    /// Authorization is checked before headers and before every body write.
    /// Errors stop the response. Truncation never produces a complete body with
    /// the advertised Content-Length, so receivers can detect incomplete data.
    pub fn drive(
        mut self,
        head: bool,
        shutdown: &AtomicBool,
        mut write: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        self.check(shutdown)?;
        write(&self.headers)?;
        if head {
            return Ok(());
        }
        let mut buffer = [0u8; 65536];
        while self.remaining > 0 {
            self.check(shutdown)?;
            let capacity = self.remaining.min(buffer.len() as u64) as usize;
            let n = self.file.read(&mut buffer[..capacity])?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.check(shutdown)?;
            write(&buffer[..n])?;
            self.remaining -= n as u64;
        }
        Ok(())
    }
}
