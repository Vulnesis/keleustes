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
}

/// Finds a program on PATH.
pub fn which(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') {
        let p = PathBuf::from(name);
        return p.is_file().then_some(p);
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join(name))
            .find(|p| {
                use std::os::unix::fs::PermissionsExt;
                p.metadata()
                    .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false)
            })
    })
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
