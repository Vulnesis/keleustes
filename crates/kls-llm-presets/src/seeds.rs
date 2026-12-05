//! Built-in launch profiles.
//!
//! Gemma 4 E4B and E2B (instruction tuned) are the reference models. The
//! preferred profile is llama-server on Vulkan with the `Q4_K_M` GGUF at a
//! 128K context; vLLM on ROCm (AWQ, falling back to BF16) and vLLM on the
//! CPU (BF16) serve the same card under the same served name, so switching
//! profiles never changes what clients ask for.
//!
//! Repository ids were read from the Hugging Face API, not guessed:
//! `ggml-org` publishes no `Q4_K_M` for these models, so the GGUF comes from
//! `unsloth`; the AWQ build is `cyankiwi`'s INT4 compressed-tensors export,
//! which vLLM detects from its config without a `--quantization` flag.

use std::collections::BTreeMap;

use crate::preset::Runtime;
use crate::profile::{LaunchProfile, ModelSource, Runner, SandboxMode};

/// Context length every seeded profile serves (128K).
pub const SEED_CONTEXT: u32 = 131_072;

/// One reference model and where each of its artifacts lives.
#[derive(Clone, Copy, Debug)]
pub struct SeedModel {
    /// The model card key (`google/gemma-4-E4B-it`).
    pub card: &'static str,
    pub served_model_name: &'static str,
    pub gguf_repo: &'static str,
    pub gguf_quant: &'static str,
    pub awq_repo: &'static str,
    pub bf16_repo: &'static str,
}

pub const GEMMA4_E4B: SeedModel = SeedModel {
    card: "google/gemma-4-E4B-it",
    served_model_name: "gemma-4-e4b",
    gguf_repo: "unsloth/gemma-4-E4B-it-GGUF",
    gguf_quant: "Q4_K_M",
    awq_repo: "cyankiwi/gemma-4-E4B-it-AWQ-INT4",
    bf16_repo: "google/gemma-4-E4B-it",
};

pub const GEMMA4_E2B: SeedModel = SeedModel {
    card: "google/gemma-4-E2B-it",
    served_model_name: "gemma-4-e2b",
    gguf_repo: "unsloth/gemma-4-E2B-it-GGUF",
    gguf_quant: "Q4_K_M",
    awq_repo: "cyankiwi/gemma-4-E2B-it-AWQ-INT4",
    bf16_repo: "google/gemma-4-E2B-it",
};

pub const SEED_MODELS: [SeedModel; 2] = [GEMMA4_E4B, GEMMA4_E2B];

fn vals(kv: &[(&str, &str)]) -> BTreeMap<String, String> {
    kv.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn base(
    m: &SeedModel,
    id: &str,
    name: &str,
    runtime: Runtime,
    model: ModelSource,
) -> LaunchProfile {
    LaunchProfile {
        id: format!("{}-{id}", m.served_model_name),
        name: name.into(),
        card: Some(m.card.into()),
        runtime,
        runner: Runner::Native,
        model,
        values: BTreeMap::new(),
        extra_args: vec![],
        env: BTreeMap::new(),
        sandbox: SandboxMode::Off,
        preferred: false,
        served_model_name: m.served_model_name.into(),
        labels: vec![],
    }
}

/// The seeded profiles for one model, preferred first.
pub fn profiles(m: &SeedModel) -> Vec<LaunchProfile> {
    let ctx = SEED_CONTEXT.to_string();
    let hf = |repo: &str, quant: Option<&str>| ModelSource::Hf {
        repo: repo.into(),
        revision: None,
        quant: quant.map(String::from),
    };

    let mut llama = base(
        m,
        "llama-vulkan-q4km",
        "llama-server (Vulkan, Q4_K_M, 128K)",
        Runtime::LlamaServer,
        hf(m.gguf_repo, Some(m.gguf_quant)),
    );
    llama.values = vals(&[
        ("ctx_size", &ctx),
        ("n_gpu_layers", "99"),
        ("flash_attn", "auto"),
        ("jinja", "true"),
    ]);
    llama.preferred = true;
    llama.labels = vec!["recommended".into()];

    let mut awq = base(
        m,
        "vllm-rocm-awq",
        "vLLM ROCm (AWQ INT4)",
        Runtime::VllmRocm,
        hf(m.awq_repo, None),
    );
    awq.values = vals(&[
        ("max_model_len", &ctx),
        ("max_num_seqs", "8"),
        ("enable_prefix_caching", "true"),
        ("hsa_override_gfx_version", "11.0.0"),
    ]);
    awq.labels = vec!["experimental on this GPU".into()];

    let mut bf16 = base(
        m,
        "vllm-rocm-bf16",
        "vLLM ROCm (BF16)",
        Runtime::VllmRocm,
        hf(m.bf16_repo, None),
    );
    bf16.values = vals(&[
        ("dtype", "bfloat16"),
        ("max_model_len", &ctx),
        ("max_num_seqs", "8"),
        ("enable_prefix_caching", "true"),
        ("hsa_override_gfx_version", "11.0.0"),
    ]);
    bf16.labels = vec!["experimental on this GPU".into(), "fallback".into()];

    let mut cpu = base(
        m,
        "vllm-cpu-bf16",
        "vLLM CPU (BF16)",
        Runtime::VllmCpu,
        hf(m.bf16_repo, None),
    );
    cpu.values = vals(&[
        ("dtype", "bfloat16"),
        ("max_model_len", &ctx),
        ("max_num_seqs", "4"),
        ("cpu_kvcache_space", "16"),
        // vLLM 0.29 reserves this share of all RAM on the CPU backend (the
        // default 0.92 refuses to start on a machine already using 8%).
        ("gpu_memory_utilization", "0.5"),
    ]);
    cpu.labels = vec!["slow at 128K".into(), "testing".into()];

    vec![llama, awq, bf16, cpu]
}

/// Every seeded profile.
pub fn all() -> Vec<LaunchProfile> {
    SEED_MODELS.iter().flat_map(profiles).collect()
}

/// Sizes `VLLM_CPU_KVCACHE_SPACE` (GiB) from total RAM: a quarter of it,
/// between 4 and 64.
pub fn cpu_kvcache_gib(ram_bytes: u64) -> u64 {
    (ram_bytes / 4 / (1 << 30)).clamp(4, 64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::PlanContext;

    #[test]
    fn every_seed_validates_and_shares_one_served_name_per_card() {
        for m in SEED_MODELS {
            let ps = profiles(&m);
            assert_eq!(ps.iter().filter(|p| p.preferred).count(), 1);
            assert!(ps[0].preferred && ps[0].runtime == Runtime::LlamaServer);
            for p in &ps {
                p.validate().unwrap_or_else(|e| panic!("{}: {e}", p.id));
                assert_eq!(p.served_model_name, m.served_model_name);
                assert_eq!(p.card.as_deref(), Some(m.card));
            }
        }
        let ids: Vec<_> = all().into_iter().map(|p| p.id).collect();
        let mut d = ids.clone();
        d.sort();
        d.dedup();
        assert_eq!(ids.len(), d.len());
    }

    #[test]
    fn llama_vulkan_golden() {
        let p = &profiles(&GEMMA4_E4B)[0];
        let plan = p.plan(&PlanContext::loopback(18080)).unwrap();
        assert_eq!(
            plan.display(),
            "llama-server --hf-repo unsloth/gemma-4-E4B-it-GGUF:Q4_K_M --alias gemma-4-e4b --ctx-size 131072 \
             --flash-attn auto --jinja --n-gpu-layers 99 --host 127.0.0.1 --port 18080"
        );
        assert_eq!(plan.health_path, "/health");
    }

    #[test]
    fn vllm_rocm_awq_golden() {
        let p = profiles(&GEMMA4_E4B)
            .into_iter()
            .find(|p| p.id == "gemma-4-e4b-vllm-rocm-awq")
            .unwrap();
        let plan = p.plan(&PlanContext::loopback(8000)).unwrap();
        assert_eq!(
            plan.display(),
            "HSA_OVERRIDE_GFX_VERSION=11.0.0 vllm serve cyankiwi/gemma-4-E4B-it-AWQ-INT4 --served-model-name gemma-4-e4b \
             --enable-prefix-caching --max-model-len 131072 --max-num-seqs 8 --host 127.0.0.1 --port 8000"
        );
        assert_eq!(plan.concurrency, Some(8));
    }

    #[test]
    fn vllm_cpu_golden() {
        let p = profiles(&GEMMA4_E2B)
            .into_iter()
            .find(|p| p.id == "gemma-4-e2b-vllm-cpu-bf16")
            .unwrap();
        let plan = p.plan(&PlanContext::loopback(8000)).unwrap();
        assert_eq!(
            plan.display(),
            "VLLM_CPU_KVCACHE_SPACE=16 VLLM_TARGET_DEVICE=cpu vllm serve google/gemma-4-E2B-it --served-model-name gemma-4-e2b \
             --dtype bfloat16 --gpu-memory-utilization 0.5 --max-model-len 131072 --max-num-seqs 4 --host 127.0.0.1 --port 8000"
        );
    }

    #[test]
    fn kv_cache_is_sized_from_ram() {
        assert_eq!(cpu_kvcache_gib(60 << 30), 15);
        assert_eq!(cpu_kvcache_gib(4 << 30), 4);
        assert_eq!(cpu_kvcache_gib(1 << 40), 64);
    }
}
