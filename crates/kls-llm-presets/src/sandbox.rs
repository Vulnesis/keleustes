//! The optional bubblewrap sandbox for a model server.
//!
//! Ported from belai's `internal/sandbox.BwrapArgs`: the whole filesystem is
//! visible read-only, `/dev`, `/proc` and `/tmp` are fresh, and only the
//! cache directories the server writes are bound writable. Unlike belai's
//! command sandbox the server keeps the network (it must listen), and GPU
//! device nodes are bound in so Vulkan, ROCm and CUDA still work. Secret
//! directories (the user's SSH and GPG keys, Keleustes's and the broker's
//! own state) are hidden: directories behind empty tmpfs mounts, files
//! behind /dev/null.

use serde::{Deserialize, Serialize};

use crate::preset::Runtime;

/// GPU device nodes found on the host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuDevices {
    /// `/dev/dri` (Vulkan, ROCm, Intel).
    pub dri: bool,
    /// `/dev/kfd` (ROCm compute).
    pub kfd: bool,
    /// `/dev/nvidia*` nodes (CUDA).
    pub nvidia: Vec<String>,
}

impl GpuDevices {
    /// Reads which device nodes exist under `/dev`.
    pub fn detect() -> Self {
        let exists = |p: &str| std::path::Path::new(p).exists();
        let mut nvidia: Vec<String> = std::fs::read_dir("/dev")
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| n.starts_with("nvidia"))
                    .map(|n| format!("/dev/{n}"))
                    .collect()
            })
            .unwrap_or_default();
        nvidia.sort();
        GpuDevices {
            dri: exists("/dev/dri"),
            kfd: exists("/dev/kfd"),
            nvidia,
        }
    }
}

/// What the sandbox binds. Built by the broker from its own directories and
/// the probe; never from a profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BwrapSpec {
    /// The bwrap program (found and probed by the broker).
    pub bwrap: String,
    /// Paths re-exposed read-only (the model directory).
    pub read_only: Vec<String>,
    /// Paths bound writable (the server's cache and scratch directories).
    pub writable: Vec<String>,
    /// Paths hidden: a directory behind an empty tmpfs, a file behind /dev/null.
    pub hidden: Vec<String>,
    pub gpu: GpuDevices,
    pub chdir: Option<String>,
}

impl BwrapSpec {
    /// The bwrap arguments up to and including `--`; the server program and
    /// its arguments follow.
    pub fn args(&self, runtime: Runtime) -> Vec<String> {
        let mut a: Vec<String> = [
            "--die-with-parent",
            "--new-session",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
        ]
        .map(String::from)
        .to_vec();
        a.extend(
            [
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
                "/tmp",
            ]
            .map(String::from),
        );
        // Device nodes go in after the fresh /dev. Only the ones the runtime
        // can use are bound.
        let wants_dri = !matches!(runtime, Runtime::VllmCpu);
        if wants_dri && self.gpu.dri {
            a.extend(["--dev-bind", "/dev/dri", "/dev/dri"].map(String::from));
        }
        if matches!(
            runtime,
            Runtime::VllmRocm | Runtime::LlamaServer | Runtime::Ollama | Runtime::Custom
        ) && self.gpu.kfd
        {
            a.extend(["--dev-bind", "/dev/kfd", "/dev/kfd"].map(String::from));
        }
        if !matches!(runtime, Runtime::VllmCpu | Runtime::VllmRocm) {
            for n in &self.gpu.nvidia {
                a.extend(["--dev-bind".into(), n.clone(), n.clone()]);
            }
        }
        for p in uniq(&self.read_only) {
            a.extend(["--ro-bind-try".into(), p.clone(), p]);
        }
        for p in uniq(&self.writable) {
            a.extend(["--bind-try".into(), p.clone(), p]);
        }
        // A directory is covered by an empty tmpfs; a file (`.netrc`) by
        // /dev/null, since bwrap cannot mount a tmpfs on a file.
        for p in uniq(&self.hidden) {
            match std::fs::metadata(&p) {
                Ok(m) if m.is_dir() => a.extend(["--tmpfs".into(), p]),
                Ok(_) => a.extend(["--ro-bind".into(), "/dev/null".into(), p]),
                Err(_) => {}
            }
        }
        if let Some(d) = &self.chdir {
            a.extend(["--chdir".into(), d.clone()]);
        }
        a.push("--".into());
        a
    }
}

fn uniq(v: &[String]) -> Vec<String> {
    let mut out: Vec<String> = v
        .iter()
        .map(|s| s.trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{LaunchProfile, ModelSource, PlanContext, Runner, SandboxMode};

    fn spec() -> BwrapSpec {
        BwrapSpec {
            bwrap: "/usr/bin/bwrap".into(),
            read_only: vec!["/srv/models/gemma/".into()],
            writable: vec!["/srv/cache".into(), "/srv/cache".into()],
            hidden: vec![
                "/nonexistent-secret-dir".into(),
                "/etc/hostname".into(),
                "/etc".into(),
            ],
            gpu: GpuDevices {
                dri: true,
                kfd: true,
                nvidia: vec!["/dev/nvidia0".into()],
            },
            chdir: Some("/srv/cache".into()),
        }
    }

    #[test]
    fn vulkan_llama_server_gets_dri_and_a_read_only_model_dir() {
        let a = spec().args(Runtime::LlamaServer).join(" ");
        assert!(a.starts_with("--die-with-parent --new-session --unshare-pid --unshare-ipc --unshare-uts --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp"), "{a}");
        assert!(a.contains("--dev-bind /dev/dri /dev/dri"));
        assert!(a.contains("--ro-bind-try /srv/models/gemma /srv/models/gemma"));
        assert_eq!(a.matches("--bind-try /srv/cache /srv/cache").count(), 1);
        assert!(
            !a.contains("--unshare-net"),
            "the server must keep the network to listen"
        );
        assert!(
            !a.contains("nonexistent-secret-dir"),
            "missing hidden paths are skipped"
        );
        assert!(
            a.contains("--ro-bind /dev/null /etc/hostname"),
            "a hidden file is masked with /dev/null"
        );
        assert!(
            a.contains("--tmpfs /etc "),
            "a hidden directory gets a tmpfs"
        );
        assert!(a.ends_with("--chdir /srv/cache --"));
    }

    #[test]
    fn cpu_gets_no_gpu_nodes_and_rocm_no_nvidia() {
        let cpu = spec().args(Runtime::VllmCpu).join(" ");
        assert!(!cpu.contains("/dev/dri") && !cpu.contains("/dev/kfd") && !cpu.contains("nvidia"));
        let rocm = spec().args(Runtime::VllmRocm).join(" ");
        assert!(rocm.contains("/dev/kfd") && rocm.contains("/dev/dri") && !rocm.contains("nvidia"));
    }

    #[test]
    fn a_sandboxed_plan_wraps_the_server_and_refuses_without_bwrap() {
        let p = LaunchProfile {
            id: "g".into(),
            name: "g".into(),
            card: None,
            runtime: Runtime::LlamaServer,
            runner: Runner::Native,
            model: ModelSource::Local {
                path: "/srv/models/gemma/model.gguf".into(),
            },
            values: Default::default(),
            extra_args: vec![],
            env: Default::default(),
            sandbox: SandboxMode::Bwrap,
            preferred: true,
            served_model_name: "gemma".into(),
            labels: vec![],
        };
        assert!(p.plan(&PlanContext::loopback(18080)).is_err());
        let plan = p
            .plan(&PlanContext {
                host: "127.0.0.1".into(),
                port: 18080,
                sandbox: Some(spec()),
                hf_cache: None,
            })
            .unwrap();
        assert!(plan.sandboxed);
        assert_eq!(plan.program, "/usr/bin/bwrap");
        let i = plan.args.iter().position(|a| a == "--").unwrap();
        assert_eq!(plan.args[i + 1], "llama-server");
    }
}
