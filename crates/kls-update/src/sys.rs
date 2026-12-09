//! The outside world: commands and the network. Tests replace it; files are
//! real in both.

use crate::release::RELEASE_PUBLIC_KEY;
use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// A finished command: exit code (None: killed or timed out) and its
/// combined output (the last 64 KiB).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ran {
    pub code: Option<i32>,
    pub out: String,
}

impl Ran {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }

    /// The last non-empty output line without control characters, capped.
    /// Command output is untrusted: this is all a person is shown of it.
    pub fn last_line(&self) -> String {
        let line = self.out.lines().rev().find(|l| !l.trim().is_empty());
        line.unwrap_or("")
            .chars()
            .filter(|c| !c.is_control())
            .take(300)
            .collect()
    }
}

#[async_trait]
pub trait Sys: Send + Sync {
    fn os(&self) -> &str {
        std::env::consts::OS
    }
    fn arch(&self) -> &str {
        std::env::consts::ARCH
    }
    /// Where releases are ("https://github.com").
    fn github(&self) -> &str {
        "https://github.com"
    }
    fn release_key(&self) -> &str {
        RELEASE_PUBLIC_KEY
    }
    /// Runs an argv (no shell, no stdin) with extra environment variables.
    async fn run(&self, argv: &[String], env: &[(&str, &str)], timeout: Duration) -> Result<Ran>;
    /// GETs a URL; None on 404.
    async fn fetch(&self, url: &str, max: usize) -> Result<Option<Vec<u8>>>;
    /// Where a URL redirects; None on 404 or no redirect.
    async fn redirect(&self, url: &str) -> Result<Option<String>>;
    /// Streams a URL into the new file `dest`; returns its SHA-256.
    async fn download(&self, url: &str, dest: &Path) -> Result<String>;
}

/// Largest asset taken (belai's largest build carries two models).
const MAX_ASSET: u64 = 2 * 1024 * 1024 * 1024;
const DOWNLOAD: Duration = Duration::from_secs(60 * 60);
const QUICK: Duration = Duration::from_secs(60);

/// [`Sys`] on this machine. Commands and their output are appended to `log`.
pub struct RealSys {
    log: PathBuf,
    github: String,
    key: String,
}

impl RealSys {
    pub fn new(log: &Path) -> Self {
        let (mut github, mut key) = (
            "https://github.com".to_string(),
            RELEASE_PUBLIC_KEY.to_string(),
        );
        // End-to-end tests serve their own releases, signed with their own
        // key. A release build has no way to change either.
        if cfg!(debug_assertions) {
            if let Ok(v) = std::env::var("KLS_TEST_RELEASES") {
                github = v;
            }
            if let Ok(v) = std::env::var("KLS_TEST_RELEASE_KEY") {
                key = v;
            }
        }
        Self {
            log: log.to_path_buf(),
            github,
            key,
        }
    }

    fn client(&self, timeout: Duration, follow: bool) -> Result<reqwest::Client> {
        let local = cfg!(debug_assertions) && self.github.starts_with("http://127.0.0.1:");
        reqwest::Client::builder()
            .https_only(!local)
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(QUICK)
            .timeout(timeout)
            .redirect(if follow {
                reqwest::redirect::Policy::limited(5)
            } else {
                reqwest::redirect::Policy::none()
            })
            .user_agent(concat!("keleustes/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| anyhow!("http client: {e}"))
    }

    fn note(&self, argv: &[String], ran: &Ran) {
        use std::io::Write;
        if let Ok(mut l) = std::fs::File::options()
            .create(true)
            .append(true)
            .open(&self.log)
        {
            let at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let code = ran.code.map_or("none".into(), |c| c.to_string());
            let _ = writeln!(l, "[{at}] $ {}\n{}[exit {code}]", argv.join(" "), ran.out);
        }
    }
}

/// The end of the file, at most 64 KiB.
fn tail(p: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    const MAX: u64 = 64 * 1024;
    let mut buf = Vec::new();
    if let Ok(mut f) = std::fs::File::open(p) {
        let len = f.metadata().map_or(0, |m| m.len());
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(MAX)));
        let _ = f.take(MAX).read_to_end(&mut buf);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

#[async_trait]
impl Sys for RealSys {
    fn github(&self) -> &str {
        &self.github
    }

    fn release_key(&self) -> &str {
        &self.key
    }

    async fn run(&self, argv: &[String], env: &[(&str, &str)], timeout: Duration) -> Result<Ran> {
        let (prog, args) = argv.split_first().ok_or_else(|| anyhow!("empty command"))?;
        if let Some(d) = self.log.parent() {
            std::fs::create_dir_all(d)?;
        }
        // A file, not a pipe: if this process quits, a package manager halfway
        // through an upgrade finishes it instead of dying on its next write.
        let out_path = self
            .log
            .with_file_name(format!(".update-{}.out", uuid::Uuid::new_v4().simple()));
        let out = std::fs::File::options()
            .create_new(true)
            .append(true)
            .open(&out_path)?;
        let err = out.try_clone()?;
        let mut cmd = tokio::process::Command::new(prog);
        cmd.args(args)
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let spawned = cmd.spawn().with_context(|| format!("run {prog}"));
        drop(cmd);
        let code = match spawned {
            Err(e) => {
                let _ = std::fs::remove_file(&out_path);
                return Err(e);
            }
            Ok(mut child) => match tokio::time::timeout(timeout, child.wait()).await {
                Ok(st) => st?.code(),
                Err(_) => {
                    let _ = child.kill().await;
                    None
                }
            },
        };
        let ran = Ran {
            code,
            out: tail(&out_path),
        };
        let _ = std::fs::remove_file(&out_path);
        self.note(argv, &ran);
        Ok(ran)
    }

    async fn fetch(&self, url: &str, max: usize) -> Result<Option<Vec<u8>>> {
        let mut resp = self
            .client(QUICK, true)?
            .get(url)
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            bail!("GET {url}: {}", resp.status());
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.with_context(|| format!("GET {url}"))? {
            if body.len() + chunk.len() > max {
                bail!("GET {url}: larger than {max} bytes");
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Some(body))
    }

    async fn redirect(&self, url: &str) -> Result<Option<String>> {
        let resp = self
            .client(QUICK, false)?
            .head(url)
            .send()
            .await
            .with_context(|| format!("HEAD {url}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_redirection() {
            bail!("HEAD {url}: {}", resp.status());
        }
        Ok(resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(String::from))
    }

    async fn download(&self, url: &str, dest: &Path) -> Result<String> {
        use tokio::io::AsyncWriteExt;
        let mut resp = self
            .client(DOWNLOAD, true)?
            .get(url)
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        if !resp.status().is_success() {
            bail!("GET {url}: {}", resp.status());
        }
        let mut f = tokio::fs::File::options()
            .create_new(true)
            .write(true)
            .open(dest)
            .await
            .with_context(|| format!("create {}", dest.display()))?;
        let (mut hash, mut len) = (Sha256::new(), 0u64);
        while let Some(chunk) = resp.chunk().await.with_context(|| format!("GET {url}"))? {
            len += chunk.len() as u64;
            if len > MAX_ASSET {
                bail!("GET {url}: larger than {MAX_ASSET} bytes");
            }
            hash.update(&chunk);
            f.write_all(&chunk).await?;
        }
        f.flush().await?;
        f.sync_all().await?;
        // Closed for certain before it is run.
        drop(f.into_std().await);
        Ok(hex::encode(hash.finalize()))
    }
}
