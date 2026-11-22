use codetether_api::redis::{Client, Endpoint};
use std::{
    fs::{self, OpenOptions},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

pub struct Redis {
    pub directory: PathBuf,
    child: Option<Child>,
    password: Option<&'static str>,
}
impl Redis {
    pub fn start(password: Option<&'static str>) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = loop {
            let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let candidate = std::env::temp_dir()
                .join(format!("ct-rs-{}-{unique}-{sequence}", std::process::id()));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("could not create isolated Redis directory: {error}"),
            }
        };
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        eprintln!("Isolated Redis test evidence: {}", directory.display());
        let mut server = Self {
            directory,
            child: None,
            password,
        };
        server.launch();
        server
    }
    pub fn client(&self) -> Client {
        let client = Client::new(Endpoint::Unix(self.directory.join("redis.sock"))).unwrap();
        match self.password {
            Some(password) => client.credentials(None, password.into()),
            None => client,
        }
    }
    fn launch(&mut self) {
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.directory.join("redis.log"))
            .unwrap();
        let mut command = Command::new("redis-server");
        command
            .args(["--port", "0", "--unixsocket"])
            .arg(self.directory.join("redis.sock"))
            .args([
                "--unixsocketperm",
                "700",
                "--appendonly",
                "yes",
                "--appendfsync",
                "always",
                "--save",
                "",
                "--dir",
            ])
            .arg(&self.directory)
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
        if let Some(password) = self.password {
            command.args(["--requirepass", password]);
        }
        self.child = Some(
            command
                .spawn()
                .expect("redis-server must be installed for integration tests"),
        );
        for _ in 0..500 {
            if self.client().ping().is_ok() {
                return;
            }
            assert!(
                self.child.as_mut().unwrap().try_wait().unwrap().is_none(),
                "Redis exited; see redis.log"
            );
            thread::sleep(Duration::from_millis(10));
        }
        panic!("Redis did not become ready; see redis.log");
    }
    pub fn restart(&mut self) {
        self.stop();
        self.launch();
    }
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
impl Drop for Redis {
    fn drop(&mut self) {
        self.stop();
    }
}
