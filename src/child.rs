//! A private channel doubles as an ownership signal: closing the supervisor's
//! end sends EOF even on SIGKILL. A wedged orphan still holds writer.lock, in
//! which case the supervisor must fail closed instead of trusting a saved PID.
use crate::protocol::{Reply, Request, VERSION};
use crate::releases::{Release, verified};
use anyhow::{Context, Result, bail, ensure};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

pub(crate) struct Server {
    child: Child,
    channel: BufReader<UnixStream>,
    sha256: String,
    generation: u64,
    tick: u64,
}

impl Server {
    pub fn launch(
        home: &Path,
        state: &Path,
        release: &Release,
        log: &Path,
        generation: u64,
        rehearse: bool,
    ) -> Result<Self> {
        let exe = verified(home, release)?;
        let stderr = OpenOptions::new().create(true).append(true).open(log)?;
        let (parent, child) = UnixStream::pair()?;
        let mut cmd = Command::new(&exe);
        cmd.current_dir(state)
            .env_clear()
            .env("HOME", state)
            .env("TMPDIR", state)
            .arg("--generation")
            .arg(generation.to_string())
            .stdin(Stdio::from(OwnedFd::from(child.try_clone()?)))
            .stdout(Stdio::from(OwnedFd::from(child)))
            .stderr(stderr);
        if rehearse {
            cmd.arg("--rehearse");
        }
        let child = cmd.spawn().context("launch staged server")?;
        Ok(Self {
            child,
            channel: BufReader::new(parent),
            sha256: release.sha256.clone(),
            generation,
            tick: 0,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn check_exit(&mut self) -> Result<()> {
        if let Some(status) = self.child.try_wait()? {
            bail!("server exited ({status})");
        }
        Ok(())
    }

    pub fn exchange(&mut self, request: Request, timeout: Duration) -> Result<Reply> {
        self.check_exit()?;
        let limit = Instant::now() + timeout;
        let mut msg = serde_json::to_vec(&request)?;
        msg.push(b'\n');
        let socket = self.channel.get_mut();
        socket.set_write_timeout(Some(timeout))?;
        socket.write_all(&msg)?;
        let mut response = Vec::new();
        loop {
            let remaining = limit.saturating_duration_since(Instant::now());
            ensure!(!remaining.is_zero(), "server reply deadline exceeded");
            self.channel.get_ref().set_read_timeout(Some(remaining))?;
            let buf = self
                .channel
                .fill_buf()
                .context("waiting for server reply")?;
            ensure!(!buf.is_empty(), "server closed the control channel");
            let end = buf.iter().position(|&b| b == b'\n');
            let n = end.map_or(buf.len(), |i| i + 1);
            ensure!(response.len() + n <= 1024 * 1024, "oversized server reply");
            response.extend_from_slice(&buf[..n]);
            self.channel.consume(n);
            if end.is_some() {
                return Ok(serde_json::from_slice(&response)?);
            }
        }
    }

    pub fn control(&mut self, request: Request, timeout: Duration) -> Result<()> {
        match self.exchange(request, timeout)? {
            Reply::Ok => Ok(()),
            Reply::Error(e) => bail!("{e}"),
            _ => bail!("unexpected control reply"),
        }
    }

    pub fn probe(&mut self, timeout: Duration) -> Result<bool> {
        match self.exchange(Request::Probe, timeout)? {
            Reply::Health {
                sha256,
                generation,
                tick,
                protocol,
            } => {
                ensure!(
                    sha256 == self.sha256 && generation == self.generation && protocol == VERSION,
                    "wrong build identity, activation generation, or protocol"
                );
                if tick <= self.tick {
                    return Ok(false);
                }
                self.tick = tick;
                Ok(true)
            }
            Reply::Error(e) => bail!("readiness check failed: {e}"),
            _ => bail!("unexpected probe reply"),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.channel.get_ref().shutdown(Shutdown::Write);
        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            sleep(Duration::from_millis(5));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
