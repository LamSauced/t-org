//! Test helper: run a throwaway Radicale CalDAV server (feature `radicale-test`).
//! Tests call [`Radicale::start`] and skip themselves when it returns `None`
//! (Radicale not installed).

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct Radicale {
    child: Child,
    _dir: tempfile::TempDir,
    pub port: u16,
}

impl Radicale {
    /// Users `alice` / `bob`, password `secret123`.
    pub fn start() -> Option<Radicale> {
        Self::start_with_users(&[("alice", "secret123"), ("bob", "secret123")])
    }

    pub fn start_with_users(users_list: &[(&str, &str)]) -> Option<Radicale> {
        if Command::new("radicale")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            eprintln!("radicale not installed; skipping CalDAV integration test");
            return None;
        }
        let dir = tempfile::tempdir().ok()?;
        let users = dir.path().join("users");
        let lines: String = users_list
            .iter()
            .map(|(u, p)| format!("{u}:{p}\n"))
            .collect();
        std::fs::write(&users, lines).ok()?;
        let port = TcpListener::bind("127.0.0.1:0")
            .ok()?
            .local_addr()
            .ok()?
            .port();
        let child = Command::new("radicale")
            .args(["--server-hosts", &format!("127.0.0.1:{port}")])
            .args([
                "--storage-filesystem-folder",
                dir.path().join("collections").to_str()?,
            ])
            .args(["--auth-type", "htpasswd"])
            .args(["--auth-htpasswd-filename", users.to_str()?])
            .args(["--auth-htpasswd-encryption", "plain"])
            .args(["--rights-type", "owner_only"])
            .args(["--logging-level", "warning"])
            .args(["--config", ""])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let r = Radicale {
            child,
            _dir: dir,
            port,
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            if Instant::now() > deadline {
                eprintln!("radicale did not start");
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Some(r)
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }
}

impl Drop for Radicale {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
