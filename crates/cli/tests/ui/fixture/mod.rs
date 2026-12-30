use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

pub(super) struct Fixture(pub(super) PathBuf);

impl Fixture {
    pub(super) fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "dashboard-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("project")).unwrap();
        Self(root)
    }

    pub(super) fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hookah"));
        cmd.arg("ui")
            .current_dir(self.0.join("project"))
            .env("HOME", self.0.join("home"))
            .env("USERPROFILE", self.0.join("home"))
            .env("XDG_CONFIG_HOME", self.0.join("home/config"))
            .env("PI_CODING_AGENT_DIR", self.0.join("home/pi"))
            .env("HERMES_HOME", self.0.join("home/hermes"))
            .env("OPENCLAW_STATE_DIR", self.0.join("home/openclaw"))
            .env("HOOKAH_CACHE_DIR", self.0.join("cache"));
        cmd
    }

    pub(super) fn run(&self, args: &[&str]) -> Output {
        let mut child = self
            .command()
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if child.try_wait().unwrap().is_some() {
                return child.wait_with_output().unwrap();
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let output = child.wait_with_output().unwrap();
                panic!("UI command {args:?} should exit: {output:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn git(&self, args: &[&str]) {
        let output = Command::new("git")
            .env("GIT_CONFIG_GLOBAL", self.0.join("no-git-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .current_dir(self.0.join("project"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {:?}", output);
    }

    pub(super) fn serve(&self) -> Server {
        let mut server = Server {
            child: self
                .command()
                .args(["--port", "0"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
            port: 0,
        };
        let stdout = server.child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(stdout).read_line(&mut line).unwrap();
            let _ = tx.send(line);
        });
        let line = rx.recv_timeout(Duration::from_secs(15)).unwrap();
        server.port = line
            .trim_end()
            .strip_prefix("hookah ui: http://127.0.0.1:")
            .unwrap()
            .parse()
            .unwrap();
        assert_ne!(server.port, 0);
        server
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) struct Server {
    child: Child,
    pub(super) port: u16,
}

impl Server {
    pub(super) fn fetch(
        &self,
        method: &str,
        route: &str,
        headers: &str,
        body: &str,
    ) -> (String, String) {
        let request = format!(
            "{method} {route} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            self.port,
            body.len()
        );
        self.raw(&request)
    }

    pub(super) fn raw(&self, request: &str) -> (String, String) {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .unwrap_or_else(|err| panic!("{request:?}: {err}"));
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(headers.contains("X-Content-Type-Options: nosniff"));
        assert!(headers.contains("Cache-Control: no-store"));
        assert!(headers.contains("Connection: close"));
        assert!(headers.contains("Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:"));
        assert!(!headers.contains("Access-Control-Allow-Origin"));
        assert!(headers.contains(&format!("Content-Length: {}\r\n", body.len())));
        (headers.to_owned(), body.to_owned())
    }

    pub(super) fn json(
        &self,
        method: &str,
        route: &str,
        headers: &str,
        input: &str,
        status: &str,
    ) -> Value {
        let (headers, body) = self.fetch(method, route, headers, input);
        assert!(
            headers.starts_with(&format!("HTTP/1.1 {status}\r\n")),
            "{headers}\n{body}"
        );
        assert!(headers.contains("Content-Type: application/json; charset=utf-8"));
        serde_json::from_str(&body).unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
