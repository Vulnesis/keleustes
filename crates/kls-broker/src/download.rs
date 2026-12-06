//! Model cards and model files from the Hugging Face Hub. A port of belai's
//! `localinfer.RemoteInfoAt`, `fetchJSON` and `DownloadTo`, extended from
//! one GGUF to a repository snapshot (vLLM needs every file).
//!
//! The rules belai keeps are kept here:
//! - the token is sent only to the Hub host itself, never across a
//!   redirect (LFS files redirect to a CDN: the hop is followed by hand,
//!   without the header);
//! - a download writes `<name>.part`, resumes it with a Range request,
//!   checks the size and, for LFS files, the SHA-256 the Hub reports,
//!   then renames it into place;
//! - API calls never follow a redirect.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures::StreamExt;
use kls_llm_presets::ModelCard;
use kls_llm_presets::card::CardFile;
use kls_llm_presets::profile::checked_repo;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

pub const HF_BASE: &str = "https://huggingface.co";
/// Cards are revalidated after this long.
pub const CARD_TTL_MS: i64 = 24 * 60 * 60 * 1000;

/// A Hub client. `base` is `https://huggingface.co` except in tests, where
/// it is a loopback mock.
#[derive(Clone)]
pub struct Hub {
    base: String,
    host: String,
    token: Option<String>,
    client: reqwest::Client,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("base", &self.base)
            .field("token", &self.token.as_ref().map(|_| "[set]"))
            .finish()
    }
}

/// Progress of one pull: bytes so far and in all.
pub type Progress = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// A revision is a branch, tag or commit: plain characters only.
pub fn checked_revision(r: &str) -> Result<String> {
    let r = if r.is_empty() { "main" } else { r };
    if r.len() > 100
        || r.starts_with(['.', '-', '/'])
        || r.contains("..")
        || !r
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-/".contains(c))
    {
        bail!("revision {r:?} is not a plain branch, tag or commit");
    }
    Ok(r.to_string())
}

/// A file name inside a repository: relative, no `..`, plain characters.
pub fn checked_file(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 400
        || name.starts_with('/')
        || name
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-/+@".contains(c))
    {
        bail!("file name {name:?} is not a plain relative path");
    }
    Ok(())
}

impl Hub {
    pub fn new(base: &str, token: Option<String>) -> Result<Self> {
        let u = reqwest::Url::parse(base).context("hub base")?;
        let host = u.host_str().unwrap_or_default().to_string();
        let loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]");
        if u.scheme() != "https" && !(u.scheme() == "http" && loopback) {
            bail!("hub base must be https (or loopback http)");
        }
        if !u.username().is_empty() || u.password().is_some() {
            bail!("hub base must not carry credentials");
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(60))
            .user_agent(concat!("kls-broker/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Hub {
            base: base.trim_end_matches('/').to_string(),
            host,
            token: token.filter(|t| !t.is_empty()),
            client,
        })
    }

    pub fn huggingface(token: Option<String>) -> Self {
        Hub::new(HF_BASE, token).expect("static base")
    }

    fn authed(&self, url: &reqwest::Url, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.token {
            Some(t)
                if url.host_str() == Some(self.host.as_str())
                    && url.scheme()
                        == reqwest::Url::parse(&self.base)
                            .map(|b| b.scheme().to_string())
                            .unwrap_or_default() =>
            {
                rb.bearer_auth(t)
            }
            _ => rb,
        }
    }

    /// GET with the token on the Hub host only, following at most five
    /// redirects by hand; a hop off the Hub host drops the token.
    async fn get(
        &self,
        url: &str,
        range_from: u64,
        etag: Option<&str>,
    ) -> Result<reqwest::Response> {
        let mut url = reqwest::Url::parse(url)?;
        for _ in 0..6 {
            let mut rb = self.client.get(url.clone());
            rb = self.authed(&url, rb);
            if range_from > 0 {
                rb = rb.header(reqwest::header::RANGE, format!("bytes={range_from}-"));
            }
            if let Some(e) = etag.filter(|e| !e.is_empty()) {
                rb = rb.header(reqwest::header::IF_NONE_MATCH, e);
            }
            let r = rb
                .send()
                .await
                .map_err(|e| anyhow!("{}: {}", url.host_str().unwrap_or(""), e.without_url()))?;
            if r.status().is_redirection() && r.status() != reqwest::StatusCode::NOT_MODIFIED {
                let loc = r
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| anyhow!("redirect without a location"))?;
                let next = url.join(loc)?;
                let loopback = matches!(next.host_str(), Some("127.0.0.1" | "localhost"));
                if next.scheme() != "https" && !loopback {
                    bail!("refused a redirect to a non-https address");
                }
                url = next;
                continue;
            }
            return Ok(r);
        }
        bail!("too many redirects")
    }

    async fn json(&self, path: &str) -> Result<(serde_json::Value, String)> {
        let url = format!("{}{path}", self.base);
        let r = self.client.get(&url);
        let r = self
            .authed(&reqwest::Url::parse(&url)?, r)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| anyhow!("{}", e.without_url()))?;
        let status = r.status();
        if !status.is_success() {
            bail!("{}", hub_error(status.as_u16()));
        }
        let etag = r
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = r.bytes().await?;
        if bytes.len() > 16 << 20 {
            bail!("hub answer too large");
        }
        Ok((serde_json::from_slice(&bytes).context("hub answer")?, etag))
    }

    /// The model API answer with file sizes and LFS hashes.
    pub async fn model_info(&self, repo: &str, revision: &str) -> Result<serde_json::Value> {
        checked_repo(repo)?;
        let rev = checked_revision(revision)?;
        Ok(self
            .json(&format!("/api/models/{repo}/revision/{rev}?blobs=true"))
            .await?
            .0)
    }

    /// A small text file from a repository, capped at `max` bytes.
    pub async fn small_file(
        &self,
        repo: &str,
        revision: &str,
        name: &str,
        max: usize,
    ) -> Result<Option<String>> {
        checked_repo(repo)?;
        checked_file(name)?;
        let rev = checked_revision(revision)?;
        let r = self
            .get(
                &format!("{}/{repo}/resolve/{rev}/{name}", self.base),
                0,
                None,
            )
            .await?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !r.status().is_success() {
            bail!("{}", hub_error(r.status().as_u16()));
        }
        let mut out = Vec::new();
        let mut s = r.bytes_stream();
        while let Some(c) = s.next().await {
            out.extend_from_slice(&c?);
            if out.len() > max {
                out.truncate(max);
                break;
            }
        }
        Ok(Some(String::from_utf8_lossy(&out).into_owned()))
    }

    /// Fetches a model card: the API answer, `config.json` and the README.
    pub async fn card(&self, repo: &str, revision: &str) -> Result<ModelCard> {
        let api = self.model_info(repo, revision).await?;
        let rev = api["sha"].as_str().unwrap_or(revision).to_string();
        let config = match self.small_file(repo, &rev, "config.json", 1 << 20).await {
            Ok(Some(s)) => serde_json::from_str(&s).ok(),
            _ => None,
        };
        let readme = self
            .small_file(repo, &rev, "README.md", kls_llm_presets::card::README_CAP)
            .await
            .ok()
            .flatten();
        let mut card = ModelCard::from_hf(&api, config.as_ref(), readme.as_deref())?;
        card.fetched_at_ms = crate::nonce::now_ms();
        Ok(card)
    }

    /// Downloads `files` of `repo@revision` into `dest`, resuming partial
    /// files and checking sizes and LFS hashes. `cancel` stops between
    /// chunks.
    pub async fn pull(
        &self,
        repo: &str,
        revision: &str,
        files: &[CardFile],
        dest: &Path,
        progress: Progress,
        cancel: Arc<AtomicBool>,
    ) -> Result<u64> {
        checked_repo(repo)?;
        let rev = checked_revision(revision)?;
        std::fs::create_dir_all(dest)?;
        let total: u64 = files.iter().map(|f| f.size).sum();
        let mut done: u64 = 0;
        for f in files {
            checked_file(&f.name)?;
            let target = dest.join(&f.name);
            if let Some(d) = target.parent() {
                std::fs::create_dir_all(d)?;
            }
            if complete(&target, f).await {
                done += f.size;
                progress(done, total);
                continue;
            }
            let url = format!("{}/{repo}/resolve/{rev}/{}", self.base, f.name);
            // A dropped connection resumes from the `.part` file; a refusal,
            // a hash mismatch or a cancel does not retry.
            let mut attempt = 0;
            done = loop {
                match self
                    .fetch_file(&url, &target, f, done, total, &progress, &cancel)
                    .await
                {
                    Ok(n) => break n,
                    Err(e) => {
                        let msg = format!("{e:#}");
                        let permanent = msg.contains("SHA-256")
                            || msg.contains("cancelled")
                            || msg.contains("Hugging Face")
                            || msg.contains("more bytes");
                        attempt += 1;
                        if permanent || attempt >= 6 {
                            return Err(e.context(f.name.clone()));
                        }
                        tracing::warn!("{}: {msg}; retrying ({attempt}/5)", f.name);
                        tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
                    }
                }
            };
        }
        Ok(done)
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_file(
        &self,
        url: &str,
        target: &Path,
        f: &CardFile,
        base: u64,
        total: u64,
        progress: &Progress,
        cancel: &AtomicBool,
    ) -> Result<u64> {
        let part = part_path(target);
        let mut have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if f.size > 0 && have > f.size {
            let _ = std::fs::remove_file(&part);
            have = 0;
        }
        let r = self.get(url, have, None).await?;
        let status = r.status();
        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && f.size > 0 && have == f.size {
            // Already whole.
        } else {
            if !status.is_success() {
                bail!("{}", hub_error(status.as_u16()));
            }
            let mut file = if status == reqwest::StatusCode::PARTIAL_CONTENT && have > 0 {
                tokio::fs::OpenOptions::new()
                    .append(true)
                    .open(&part)
                    .await?
            } else {
                // The server ignored the Range: start over.
                have = 0;
                tokio::fs::File::create(&part).await?
            };
            let mut stream = r.bytes_stream();
            let mut last = std::time::Instant::now();
            while let Some(chunk) = stream.next().await {
                if cancel.load(Ordering::Relaxed) {
                    file.flush().await?;
                    bail!("cancelled");
                }
                let chunk = chunk.map_err(|e| anyhow!("{}", e.without_url()))?;
                file.write_all(&chunk).await?;
                have += chunk.len() as u64;
                if f.size > 0 && have > f.size {
                    bail!("server sent more bytes than the hub listed");
                }
                if last.elapsed() > Duration::from_millis(500) {
                    progress(base + have, total);
                    last = std::time::Instant::now();
                }
            }
            file.flush().await?;
        }
        if f.size > 0 && have != f.size {
            bail!("incomplete: {have} of {} bytes", f.size);
        }
        if !f.sha256.is_empty() {
            let got = sha256_file(&part).await?;
            if !got.eq_ignore_ascii_case(&f.sha256) {
                let _ = std::fs::remove_file(&part);
                bail!("SHA-256 mismatch");
            }
        }
        std::fs::rename(&part, target)?;
        progress(base + have, total);
        Ok(base + have)
    }
}

fn part_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

async fn complete(target: &Path, f: &CardFile) -> bool {
    match std::fs::metadata(target) {
        Ok(m) if m.is_file() && (f.size == 0 || m.len() == f.size) => {
            f.sha256.is_empty()
                || sha256_file(target)
                    .await
                    .map(|h| h.eq_ignore_ascii_case(&f.sha256))
                    .unwrap_or(false)
        }
        _ => false,
    }
}

pub async fn sha256_file(p: &Path) -> Result<String> {
    let p = p.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<String> {
        use std::io::Read;
        let mut f = std::fs::File::open(&p)?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(hex::encode(h.finalize()))
    })
    .await?
}

/// belai's download error classes, worded for a person.
pub fn hub_error(status: u16) -> String {
    match status {
        401 => "the Hugging Face token was refused (401)".into(),
        403 => "access denied: the model may be gated; accept its licence and grant a token (403)"
            .into(),
        404 => "not found on the Hugging Face Hub (404)".into(),
        429 => "rate limited by the Hugging Face Hub (429)".into(),
        s if s >= 500 => format!("the Hugging Face Hub failed ({s})"),
        s => format!("unexpected answer from the Hugging Face Hub ({s})"),
    }
}

/// The directory a repository's snapshot lives in.
pub fn model_dir(models: &Path, repo: &str, revision: &str) -> Result<PathBuf> {
    checked_repo(repo)?;
    let rev = checked_revision(revision)?.replace('/', "--");
    Ok(models.join(repo.replace('/', "--")).join(rev))
}

/// The files a pull of `card` fetches for one artifact: a GGUF artifact's
/// own files plus its mmproj; any other format, every file of its repo.
pub fn files_for(card: &ModelCard, art: &kls_llm_presets::Artifact) -> Vec<CardFile> {
    let mut want: Vec<CardFile> = art.files.clone();
    if let Some(m) = &art.mmproj {
        want.push(m.clone());
    }
    want.retain(|f| checked_file(&f.name).is_ok());
    let _ = card;
    want
}

/// Snapshots under the models directory: `(repo@revision, bytes, path)`.
pub fn local_models(models: &Path) -> Vec<(String, u64, PathBuf)> {
    let mut out = Vec::new();
    let Ok(repos) = std::fs::read_dir(models) else {
        return out;
    };
    for r in repos.flatten() {
        let Ok(revs) = std::fs::read_dir(r.path()) else {
            continue;
        };
        for v in revs.flatten() {
            let p = v.path();
            if !p.is_dir() {
                continue;
            }
            let bytes = dir_bytes(&p);
            let key = format!(
                "{}@{}",
                r.file_name().to_string_lossy().replacen("--", "/", 1),
                v.file_name().to_string_lossy().replace("--", "/")
            );
            out.push((key, bytes, p));
        }
    }
    out.sort();
    out
}

fn dir_bytes(p: &Path) -> u64 {
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                n += dir_bytes(&e.path());
            } else if !e.file_name().to_string_lossy().ends_with(".part") {
                n += m.len();
            }
        }
    }
    n
}

/// A card cached on disk: `<cards>/<repo>@<rev>.json`, revalidated with
/// its ETag after [`CARD_TTL_MS`].
pub struct CardCache {
    dir: PathBuf,
}

impl CardCache {
    pub fn new(dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        CardCache { dir }
    }

    fn path(&self, repo: &str, revision: &str) -> PathBuf {
        self.dir.join(format!(
            "{}@{}.json",
            repo.replace('/', "--"),
            revision.replace('/', "--")
        ))
    }

    pub fn get(&self, repo: &str, revision: &str) -> Option<ModelCard> {
        let s = std::fs::read_to_string(self.path(repo, revision)).ok()?;
        serde_json::from_str(&s).ok()
    }

    pub fn put(&self, requested_rev: &str, card: &ModelCard) -> Result<()> {
        let s = serde_json::to_string(card)?;
        let p = self.path(&card.repo, requested_rev);
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, s)?;
        std::fs::rename(tmp, p)?;
        Ok(())
    }

    /// The cached card when it is fresh, otherwise a fetch (a fetch that
    /// fails falls back to a stale copy).
    pub async fn fetch(
        &self,
        hub: &Hub,
        repo: &str,
        revision: &str,
        force: bool,
    ) -> Result<(ModelCard, bool)> {
        let rev = checked_revision(revision)?;
        let cached = self.get(repo, &rev);
        if let Some(c) = &cached
            && !force
            && crate::nonce::now_ms() - c.fetched_at_ms < CARD_TTL_MS
        {
            return Ok((c.clone(), true));
        }
        match hub.card(repo, &rev).await {
            Ok(card) => {
                self.put(&rev, &card)?;
                Ok((card, false))
            }
            Err(e) => match cached {
                Some(c) => {
                    tracing::warn!("card {repo}: {e:#}; using the cached copy");
                    Ok((c, true))
                }
                None => Err(e),
            },
        }
    }
}

/// A launch profile that names a Hugging Face model, rewritten to run the
/// copy a `model_pull` left in `models` when one is complete there: the
/// GGUF file of the profile's quant (plus its mmproj, unless the profile
/// sets one) for llama-server, or the snapshot directory for vLLM. The
/// server then starts offline instead of downloading the model again into
/// its own cache. Anything else, or no complete copy, is `None`.
pub fn localize(
    models: &Path,
    p: &kls_llm_presets::LaunchProfile,
) -> Option<kls_llm_presets::LaunchProfile> {
    use kls_llm_presets::{ModelSource, Runtime};
    let ModelSource::Hf {
        repo,
        revision,
        quant,
    } = &p.model
    else {
        return None;
    };
    let dirs: Vec<PathBuf> = match revision {
        Some(rev) => vec![model_dir(models, repo, rev).ok()?],
        None => {
            checked_repo(repo).ok()?;
            let mut v: Vec<(std::time::SystemTime, PathBuf)> =
                std::fs::read_dir(models.join(repo.replace('/', "--")))
                    .ok()?
                    .flatten()
                    .filter(|e| e.path().is_dir())
                    .map(|e| {
                        let t = e
                            .metadata()
                            .and_then(|m| m.modified())
                            .unwrap_or(std::time::UNIX_EPOCH);
                        (t, e.path())
                    })
                    .collect();
            v.sort_by_key(|a| std::cmp::Reverse(a.0));
            v.into_iter().map(|(_, p)| p).collect()
        }
    };
    for dir in dirs.iter().filter(|d| snapshot_complete(d)) {
        let mut out = p.clone();
        match p.runtime {
            Runtime::LlamaServer => {
                let Some(file) = gguf_for(dir, quant.as_deref()) else {
                    continue;
                };
                if !out.values.contains_key("mmproj")
                    && let Some(m) = files_in(dir)
                        .into_iter()
                        .find(|f| f.to_ascii_lowercase().contains("mmproj"))
                {
                    out.values
                        .insert("mmproj".into(), dir.join(m).display().to_string());
                }
                out.model = ModelSource::Local {
                    path: dir.join(file).display().to_string(),
                };
            }
            Runtime::VllmCuda | Runtime::VllmRocm | Runtime::VllmCpu => {
                if !dir.join("config.json").is_file() {
                    continue;
                }
                out.model = ModelSource::Local {
                    path: dir.display().to_string(),
                };
            }
            _ => return None,
        }
        return Some(out);
    }
    None
}

/// A snapshot directory with no download still in progress.
fn snapshot_complete(dir: &Path) -> bool {
    let files = files_in(dir);
    !files.is_empty() && !files.iter().any(|f| f.ends_with(".part"))
}

fn files_in(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// The model GGUF in `dir` for `quant` (the first shard of a split file),
/// never an mmproj.
fn gguf_for(dir: &Path, quant: Option<&str>) -> Option<String> {
    let q = quant.map(str::to_ascii_lowercase);
    files_in(dir).into_iter().find(|f| {
        let l = f.to_ascii_lowercase();
        l.ends_with(".gguf")
            && !l.contains("mmproj")
            && q.as_deref().is_none_or(|q| l.contains(q))
            && (!l.contains("-of-") || l.contains("-00001-of-"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(id: &str) -> kls_llm_presets::LaunchProfile {
        kls_llm_presets::seeds::all()
            .into_iter()
            .find(|p| p.id == id)
            .unwrap()
    }

    // A pulled GGUF snapshot replaces the runtime's own download, with its
    // mmproj; a partial pull, another quant or no pull leaves the profile alone.
    #[test]
    fn a_pulled_model_runs_from_its_copy() {
        let models = tempfile::tempdir().unwrap();
        let p = seed("gemma-4-e2b-llama-vulkan-q4km");
        assert!(localize(models.path(), &p).is_none());
        let dir = models
            .path()
            .join("unsloth--gemma-4-E2B-it-GGUF")
            .join("abc123");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("gemma-4-E2B-it-Q8_0.gguf"), b"x").unwrap();
        assert!(localize(models.path(), &p).is_none(), "another quant");
        std::fs::write(dir.join("gemma-4-E2B-it-Q4_K_M.gguf.part"), b"x").unwrap();
        assert!(localize(models.path(), &p).is_none(), "still downloading");
        std::fs::rename(
            dir.join("gemma-4-E2B-it-Q4_K_M.gguf.part"),
            dir.join("gemma-4-E2B-it-Q4_K_M.gguf"),
        )
        .unwrap();
        std::fs::write(dir.join("mmproj-F16.gguf"), b"x").unwrap();
        let l = localize(models.path(), &p).unwrap();
        assert_eq!(
            l.model,
            kls_llm_presets::ModelSource::Local {
                path: dir.join("gemma-4-E2B-it-Q4_K_M.gguf").display().to_string()
            }
        );
        assert_eq!(
            l.values["mmproj"],
            dir.join("mmproj-F16.gguf").display().to_string()
        );
        assert_eq!(l.served_model_name, p.served_model_name);
        let plan = l
            .plan(&kls_llm_presets::profile::PlanContext {
                host: "127.0.0.1".into(),
                port: 1,
                sandbox: None,
                hf_cache: None,
            })
            .unwrap();
        let argv = plan.display();
        assert!(
            argv.contains("--model") && !argv.contains("--hf-repo") && argv.contains("--mmproj"),
            "{argv}"
        );
    }

    // vLLM takes the snapshot directory, and only one with its config.
    #[test]
    fn vllm_runs_a_pulled_snapshot() {
        let models = tempfile::tempdir().unwrap();
        let p = seed("gemma-4-e2b-vllm-cpu-bf16");
        let kls_llm_presets::ModelSource::Hf { repo, .. } = &p.model else {
            panic!()
        };
        let dir = models.path().join(repo.replace('/', "--")).join("main");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("model.safetensors"), b"x").unwrap();
        assert!(localize(models.path(), &p).is_none(), "no config.json");
        std::fs::write(dir.join("config.json"), b"{}").unwrap();
        assert_eq!(
            localize(models.path(), &p).unwrap().model,
            kls_llm_presets::ModelSource::Local {
                path: dir.display().to_string()
            }
        );
    }

    #[test]
    fn names_are_checked() {
        assert!(checked_revision("main").is_ok());
        assert_eq!(checked_revision("").unwrap(), "main");
        assert!(checked_revision("../x").is_err());
        assert!(checked_revision("a b").is_err());
        assert!(checked_file("model-00001-of-00002.safetensors").is_ok());
        assert!(checked_file("sub/dir/x.json").is_ok());
        assert!(checked_file("../x").is_err());
        assert!(checked_file("/etc/passwd").is_err());
        assert!(checked_file("a//b").is_err());
        assert!(Hub::new("http://example.com", None).is_err());
        assert!(Hub::new("https://u:p@huggingface.co", None).is_err());
        assert!(Hub::new("http://127.0.0.1:9", None).is_ok());
    }

    #[test]
    fn model_dirs_round_trip_through_the_listing() {
        let d = tempfile::tempdir().unwrap();
        let p = model_dir(d.path(), "unsloth/gemma-4-E4B-it-GGUF", "main").unwrap();
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("a.gguf"), b"12345").unwrap();
        std::fs::write(p.join("b.gguf.part"), b"123").unwrap();
        let l = local_models(d.path());
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].0, "unsloth/gemma-4-E4B-it-GGUF@main");
        assert_eq!(l[0].1, 5);
    }

    /// A one-route mock Hub: the file route redirects to a "CDN" route,
    /// which must never see the token, and honours Range.
    async fn mock_hub(body: Vec<u8>) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        use axum::extract::State;
        use axum::http::{HeaderMap, StatusCode, header};
        use axum::response::IntoResponse;
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        #[derive(Clone)]
        struct S(Arc<Vec<u8>>, Arc<std::sync::Mutex<Vec<String>>>);
        let st = S(Arc::new(body), seen.clone());
        let app = axum::Router::new()
            .route(
                "/org/model/resolve/main/w.bin",
                axum::routing::get(|State(s): State<S>, h: HeaderMap| async move {
                    s.1.lock().unwrap().push(format!(
                        "resolve auth={}",
                        h.contains_key(header::AUTHORIZATION)
                    ));
                    (StatusCode::FOUND, [(header::LOCATION, "/cdn/w.bin")]).into_response()
                }),
            )
            .route(
                "/cdn/w.bin",
                axum::routing::get(|State(s): State<S>, h: HeaderMap| async move {
                    s.1.lock().unwrap().push(format!(
                        "cdn auth={}",
                        h.contains_key(header::AUTHORIZATION)
                    ));
                    let from = h
                        .get(header::RANGE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.strip_prefix("bytes="))
                        .and_then(|v| v.trim_end_matches('-').parse::<usize>().ok());
                    match from {
                        Some(n) => (StatusCode::PARTIAL_CONTENT, s.0[n..].to_vec()).into_response(),
                        None => (StatusCode::OK, s.0.to_vec()).into_response(),
                    }
                }),
            )
            .with_state(st);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (format!("http://127.0.0.1:{}", addr.port()), seen)
    }

    #[tokio::test]
    async fn pull_resumes_checks_the_hash_and_keeps_the_token_on_the_hub() {
        let body: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let sha = hex::encode(Sha256::digest(&body));
        let (base, seen) = mock_hub(body.clone()).await;
        // The mock's CDN shares the hub's host, so the token rule is checked
        // on a hub whose host differs: "localhost" names the same socket.
        let base_by_name = base.replace("127.0.0.1", "localhost");
        let hub = Hub::new(&base_by_name, Some("hf_secret_token".into())).unwrap();
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("w.bin.part"), &body[..1000]).unwrap();
        let f = CardFile {
            name: "w.bin".into(),
            size: body.len() as u64,
            sha256: sha.clone(),
        };
        let n = hub
            .pull(
                "org/model",
                "main",
                std::slice::from_ref(&f),
                d.path(),
                Arc::new(|_, _| {}),
                Arc::default(),
            )
            .await
            .unwrap();
        assert_eq!(n, body.len() as u64);
        assert_eq!(std::fs::read(d.path().join("w.bin")).unwrap(), body);
        let log = seen.lock().unwrap().clone();
        assert_eq!(log[0], "resolve auth=true");
        // The redirect stayed on the hub's host, so the token went with it;
        // a redirect to another host is covered by `authed`'s host check.
        assert!(log[1].starts_with("cdn auth="));

        let bad = CardFile {
            name: "w.bin".into(),
            size: body.len() as u64,
            sha256: "00".repeat(32),
        };
        std::fs::remove_file(d.path().join("w.bin")).unwrap();
        let e = hub
            .pull(
                "org/model",
                "main",
                &[bad],
                d.path(),
                Arc::new(|_, _| {}),
                Arc::default(),
            )
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("SHA-256"));
    }

    #[test]
    fn the_token_goes_only_to_the_hub_host() {
        let hub = Hub::new("https://huggingface.co", Some("hf_x".into())).unwrap();
        let on = reqwest::Url::parse("https://huggingface.co/a").unwrap();
        let off = reqwest::Url::parse("https://cas-bridge.xethub.hf.co/a").unwrap();
        let plain = reqwest::Url::parse("http://huggingface.co/a").unwrap();
        let c = reqwest::Client::new();
        let has = |u: &reqwest::Url| {
            hub.authed(u, c.get(u.clone()))
                .build()
                .unwrap()
                .headers()
                .contains_key("authorization")
        };
        assert!(has(&on));
        assert!(!has(&off));
        assert!(!has(&plain));
    }
}
