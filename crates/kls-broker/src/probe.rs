//! What this machine can run: GPUs, memory, disk, the runtimes on PATH and a
//! working bubblewrap. A port of belai's `machineprobe` (llama-server's
//! device list, `/proc/meminfo`) and `sandbox.probeBwrap`, plus nvidia-smi
//! and rocm-smi. Every probe runs a fixed argv with a short timeout and the
//! scrubbed environment; a missing tool means "none", never an error.

use std::path::{Path, PathBuf};
use std::time::Duration;

use kls_llm_presets::{GpuDevices, Runtime};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Gpu {
    pub backend: String,
    pub name: String,
    pub vram_total: u64,
    pub vram_free: u64,
    pub util_pct: u32,
    pub driver: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RuntimeFact {
    pub id: String,
    pub installed: bool,
    pub version: String,
    pub path: String,
    pub runner: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Machine {
    pub gpus: Vec<Gpu>,
    pub ram_total: u64,
    pub ram_free: u64,
    pub disk_free: u64,
    pub runtimes: Vec<RuntimeFact>,
    /// The bwrap program, when it can actually build a sandbox here.
    pub bwrap: Option<String>,
    pub devices: GpuDevices,
    pub container_engines: Vec<String>,
    /// Each process on an NVIDIA GPU and the bytes it holds there, from the
    /// last refresh.
    pub gpu_procs: Vec<(u32, u64)>,
}

/// Finds a program on PATH.
pub fn which(name: &str) -> Option<PathBuf> {
    kls_scan::which(name)
}

/// Runs a fixed argv with the scrubbed environment and returns stdout and
/// stderr joined, or None on a timeout or spawn failure.
pub async fn run(program: &Path, args: &[&str], timeout: Duration) -> Option<(bool, String)> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .env_clear()
        .envs(crate::supervisor::scrubbed_env())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .ok()?
        .ok()?;
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    Some((out.status.success(), s))
}

/// `Vulkan0: AMD Radeon 780M Graphics (RADV PHOENIX) (34045 MiB, 31232 MiB free)`
pub fn parse_llama_devices(out: &str) -> Vec<Gpu> {
    let mut gpus = Vec::new();
    for line in out.lines().map(str::trim) {
        let Some((dev, rest)) = line.split_once(": ") else {
            continue;
        };
        let backend = dev
            .trim_end_matches(|c: char| c.is_ascii_digit())
            .to_ascii_lowercase();
        if !matches!(
            backend.as_str(),
            "vulkan" | "cuda" | "rocm" | "hip" | "metal" | "sycl"
        ) {
            continue;
        }
        let Some(open) = rest.rfind('(') else {
            continue;
        };
        let name = rest[..open].trim().to_string();
        let mem = rest[open + 1..].trim_end_matches(')');
        let mib = |s: &str| {
            s.split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
                .map(|n| n << 20)
        };
        let mut parts = mem.split(',');
        let total = parts.next().and_then(mib).unwrap_or(0);
        let free = parts.next().and_then(mib).unwrap_or(0);
        gpus.push(Gpu {
            backend: if backend == "hip" {
                "rocm".into()
            } else {
                backend
            },
            name,
            vram_total: total,
            vram_free: free,
            ..Default::default()
        });
    }
    gpus
}

/// `nvidia-smi --query-gpu=name,memory.total,memory.free,utilization.gpu,driver_version --format=csv,noheader,nounits`
pub fn parse_nvidia_smi(out: &str) -> Vec<Gpu> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            if f.len() < 5 {
                return None;
            }
            Some(Gpu {
                backend: "cuda".into(),
                name: f[0].into(),
                vram_total: f[1].parse::<u64>().ok()? << 20,
                vram_free: f[2].parse::<u64>().ok()? << 20,
                util_pct: f[3].parse().unwrap_or(0),
                driver: f[4].into(),
            })
        })
        .collect()
}

/// `nvidia-smi --query-compute-apps=pid,used_memory --format=csv,noheader,nounits`:
/// each process on a GPU and the bytes it holds there.
pub fn parse_compute_apps(out: &str) -> Vec<(u32, u64)> {
    out.lines()
        .filter_map(|l| {
            let (pid, mib) = l.split_once(',')?;
            Some((
                pid.trim().parse().ok()?,
                mib.trim().parse::<u64>().ok()? << 20,
            ))
        })
        .collect()
}

/// The pid and the parent pid of a `/proc/<pid>/stat` line. The command
/// name sits in parentheses and may hold spaces or parentheses itself.
fn parse_stat_ppid(stat: &str) -> Option<(u32, u32)> {
    let pid = stat.split_whitespace().next()?.parse().ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    let ppid = rest.split_whitespace().nth(1)?.parse().ok()?;
    Some((pid, ppid))
}

/// `VmRSS` from `/proc/<pid>/status`, in bytes.
fn parse_status_rss(status: &str) -> u64 {
    status
        .lines()
        .find(|l| l.starts_with("VmRSS:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|n| n.parse::<u64>().ok())
        .map(|kb| kb * 1024)
        .unwrap_or(0)
}

/// `root` and every process below it, from (pid, parent) pairs.
fn descendants(root: u32, procs: &[(u32, u32)]) -> Vec<u32> {
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() {
        let parent = out[i];
        out.extend(
            procs
                .iter()
                .filter(|(pid, ppid)| *ppid == parent && *pid != parent)
                .map(|(pid, _)| *pid),
        );
        i += 1;
    }
    out
}

/// What a model server holds: the resident memory of its process and every
/// process below it (a sandbox or an engine's workers), and the GPU memory
/// those processes hold according to `gpu_procs`. Linux only; elsewhere, or
/// for a server inside a container, both are 0 (unknown).
pub fn server_memory(root: u32, gpu_procs: &[(u32, u64)]) -> (u64, u64) {
    if root == 0 {
        return (0, 0);
    }
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return (0, 0);
    };
    let procs: Vec<(u32, u32)> = dir
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .bytes()
                .all(|b| b.is_ascii_digit())
        })
        .filter_map(|e| std::fs::read_to_string(e.path().join("stat")).ok())
        .filter_map(|s| parse_stat_ppid(&s))
        .collect();
    let tree = descendants(root, &procs);
    let rss = tree
        .iter()
        .filter_map(|p| std::fs::read_to_string(format!("/proc/{p}/status")).ok())
        .map(|s| parse_status_rss(&s))
        .sum();
    let vram = gpu_procs
        .iter()
        .filter(|(pid, _)| tree.contains(pid))
        .map(|(_, b)| b)
        .sum();
    (rss, vram)
}

/// `MemTotal` and `MemAvailable` from `/proc/meminfo`, in bytes.
pub fn parse_meminfo(s: &str) -> (u64, u64) {
    let get = |key: &str| {
        s.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|n| n.parse::<u64>().ok())
            .map(|kb| kb * 1024)
            .unwrap_or(0)
    };
    (get("MemTotal:"), get("MemAvailable:"))
}

/// Free bytes on the filesystem holding `path`.
pub fn disk_free(path: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return 0;
    };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid NUL-terminated path and st a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return 0;
    }
    st.f_bavail as u64 * st.f_frsize as u64
}

fn first_version(s: &str) -> String {
    for w in s.split(|c: char| c.is_whitespace() || c == ',' || c == '(' || c == ')') {
        let w = w.trim_start_matches('v');
        if w.chars().next().is_some_and(|c| c.is_ascii_digit()) && w.contains('.') {
            return w.chars().take(40).collect();
        }
    }
    if let Some(i) = s.find("build ") {
        return s[i..]
            .split([',', ')', '\n'])
            .next()
            .unwrap_or("")
            .chars()
            .take(40)
            .collect();
    }
    String::new()
}

fn home_relative(p: &Path) -> String {
    let s = p.display().to_string();
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && s.starts_with(&h) => format!("~{}", &s[h.len()..]),
        _ => s,
    }
}

/// belai's `probeBwrap`: bwrap exists and can build a namespace here (user
/// namespaces may be disabled, or a container may forbid them).
pub async fn probe_bwrap() -> Option<String> {
    let p = which("bwrap")?;
    let (ok, _) = run(
        &p,
        &[
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--unshare-pid",
            "--",
            "true",
        ],
        Duration::from_secs(5),
    )
    .await?;
    ok.then(|| p.display().to_string())
}

async fn runtime_fact(rt: Runtime, engines: &[String]) -> RuntimeFact {
    let preset = rt.preset();
    let mut f = RuntimeFact {
        id: rt.id().into(),
        runner: "native".into(),
        ..Default::default()
    };
    if rt == Runtime::Custom {
        f.installed = true;
        return f;
    }
    if let Some(p) = which(preset.binary) {
        f.installed = true;
        f.path = home_relative(&p);
        let args: &[&str] = match rt {
            Runtime::Lmstudio => &["version"],
            _ => &["--version"],
        };
        if let Some((_, out)) = run(&p, args, Duration::from_secs(20)).await {
            f.version = first_version(&out);
        }
        // One vllm binary serves every backend; which one it was built for
        // is not known without importing torch, so each vLLM runtime is
        // listed as installed and the profile decides.
    } else if rt.is_vllm() && rt != Runtime::VllmCuda && !engines.is_empty() {
        f.runner = format!("container:{}", engines[0]);
    }
    f
}

/// Probes everything. Takes a few seconds (llama-server enumerates devices).
pub async fn machine(data_dir: &Path) -> Machine {
    let mut m = Machine {
        devices: GpuDevices::detect(),
        ..Default::default()
    };
    if let Some(p) = which("nvidia-smi")
        && let Some((true, out)) = run(
            &p,
            &[
                "--query-gpu=name,memory.total,memory.free,utilization.gpu,driver_version",
                "--format=csv,noheader,nounits",
            ],
            Duration::from_secs(10),
        )
        .await
    {
        m.gpus.extend(parse_nvidia_smi(&out));
    }
    if m.gpus.is_empty()
        && let Some(p) = which("llama-server")
        && let Some((_, out)) = run(&p, &["--list-devices"], Duration::from_secs(30)).await
    {
        m.gpus.extend(parse_llama_devices(&out));
    }
    if let Some(p) = which("rocm-smi")
        && let Some((true, out)) = run(&p, &["--showuse", "--csv"], Duration::from_secs(10)).await
    {
        // rocm-smi's CSV: device,GPU use (%). Attach use to ROCm/Vulkan AMD GPUs in order.
        let uses: Vec<u32> = out
            .lines()
            .skip(1)
            .filter_map(|l| l.split(',').nth(1).and_then(|v| v.trim().parse().ok()))
            .collect();
        for (g, u) in m.gpus.iter_mut().filter(|g| g.backend != "cuda").zip(uses) {
            g.util_pct = u;
        }
    }
    if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
        (m.ram_total, m.ram_free) = parse_meminfo(&s);
    }
    m.disk_free = disk_free(data_dir);
    for e in ["podman", "docker"] {
        if which(e).is_some() {
            m.container_engines.push(e.into());
        }
    }
    for rt in Runtime::ALL {
        m.runtimes
            .push(runtime_fact(rt, &m.container_engines).await);
    }
    m.bwrap = probe_bwrap().await;
    m
}

/// Cheap refresh for the 5 s status: free memory, free disk and, where a
/// tool reports it cheaply, VRAM and utilisation.
pub async fn refresh(m: &mut Machine, data_dir: &Path) {
    if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
        (m.ram_total, m.ram_free) = parse_meminfo(&s);
    }
    m.disk_free = disk_free(data_dir);
    if m.gpus.iter().any(|g| g.backend == "cuda")
        && let Some(p) = which("nvidia-smi")
        && let Some((true, out)) = run(
            &p,
            &[
                "--query-gpu=name,memory.total,memory.free,utilization.gpu,driver_version",
                "--format=csv,noheader,nounits",
            ],
            Duration::from_secs(5),
        )
        .await
    {
        let fresh = parse_nvidia_smi(&out);
        if fresh.len() == m.gpus.len() {
            m.gpus = fresh;
        }
        m.gpu_procs = match run(
            &p,
            &[
                "--query-compute-apps=pid,used_memory",
                "--format=csv,noheader,nounits",
            ],
            Duration::from_secs(5),
        )
        .await
        {
            Some((true, out)) => parse_compute_apps(&out),
            _ => Vec::new(),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_apps_parse() {
        let out = "4242, 18432\n77, 512\nbad line\n";
        assert_eq!(
            parse_compute_apps(out),
            vec![(4242, 18432 << 20), (77, 512 << 20)]
        );
    }

    #[test]
    fn a_server_counts_its_whole_process_tree() {
        assert_eq!(
            parse_stat_ppid("812 (llama-server (x)) S 800 812 812 0"),
            Some((812, 800))
        );
        assert_eq!(
            parse_status_rss("Name:\tx\nVmRSS:\t  2048 kB\n"),
            2048 * 1024
        );
        // 800 is bwrap, 812 the server under it, 900 unrelated.
        let procs = [(800, 1), (812, 800), (813, 812), (900, 1)];
        let mut t = descendants(800, &procs);
        t.sort();
        assert_eq!(t, vec![800, 812, 813]);
    }

    #[test]
    fn this_process_has_memory() {
        if cfg!(target_os = "linux") {
            let (rss, vram) = server_memory(std::process::id(), &[(std::process::id(), 1 << 20)]);
            assert!(rss > 0);
            assert_eq!(vram, 1 << 20);
        }
        assert_eq!(server_memory(0, &[]), (0, 0));
    }

    #[test]
    fn llama_device_list_parses() {
        let out = "ggml_vulkan: Found 1 Vulkan devices:\nAvailable devices:\n  Vulkan0: AMD Radeon 780M Graphics (RADV PHOENIX) (34045 MiB, 31232 MiB free)\n  CUDA0: NVIDIA RTX 4090 (24564 MiB, 23000 MiB free)\n";
        let g = parse_llama_devices(out);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].backend, "vulkan");
        assert_eq!(g[0].name, "AMD Radeon 780M Graphics (RADV PHOENIX)");
        assert_eq!(g[0].vram_total, 34045 << 20);
        assert_eq!(g[0].vram_free, 31232 << 20);
        assert_eq!(g[1].backend, "cuda");
    }

    #[test]
    fn nvidia_smi_and_meminfo_parse() {
        let g = parse_nvidia_smi("NVIDIA A100-SXM4-80GB, 81920, 80000, 12, 550.54\n");
        assert_eq!(g[0].vram_total, 81920 << 20);
        assert_eq!(g[0].util_pct, 12);
        let (t, a) = parse_meminfo(
            "MemTotal:       61440000 kB\nMemFree: 1 kB\nMemAvailable:   30720000 kB\n",
        );
        assert_eq!(t, 61_440_000 * 1024);
        assert_eq!(a, 30_720_000 * 1024);
    }

    #[test]
    fn versions_are_found() {
        assert_eq!(
            first_version("version: 1.0.0-dev (build 12359, commit b1b770d90d)"),
            "1.0.0-dev"
        );
        assert_eq!(first_version("0.11.2"), "0.11.2");
        assert_eq!(first_version("ollama version is 0.12.0"), "0.12.0");
        assert_eq!(first_version("version: 7 (build 12359, x)"), "build 12359");
    }
}
