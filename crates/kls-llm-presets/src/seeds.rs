//! Built-in launch profiles: the repository's `library/launch-profiles/`.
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

use std::sync::LazyLock;

use crate::file;
use crate::profile::LaunchProfile;

static ALL: LazyLock<Vec<LaunchProfile>> = LazyLock::new(|| {
    kls_builtin::dir(file::DIR)
        .map(|(path, text)| {
            let name = path.rsplit('/').next().unwrap_or(path);
            let id = name.strip_suffix(".yaml").unwrap_or(name);
            file::parse(id, text).unwrap_or_else(|e| panic!("library/{path}: {e:#}"))
        })
        .collect()
});

/// Every built-in profile, in id order.
pub fn all() -> Vec<LaunchProfile> {
    ALL.clone()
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

    fn seed(id: &str) -> LaunchProfile {
        all().into_iter().find(|p| p.id == id).unwrap()
    }

    #[test]
    fn every_card_has_one_preferred_profile_and_one_served_name() {
        let all = all();
        assert!(!all.is_empty());
        for p in &all {
            assert!(p.card.is_some(), "{}", p.id);
            let card: Vec<_> = all.iter().filter(|x| x.card == p.card).collect();
            assert_eq!(card.iter().filter(|x| x.preferred).count(), 1, "{}", p.id);
            for x in card {
                assert_eq!(x.served_model_name, p.served_model_name);
            }
        }
    }

    #[test]
    fn llama_vulkan_golden() {
        let p = seed("gemma-4-e4b-llama-vulkan-q4km");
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
        let p = seed("gemma-4-e4b-vllm-rocm-awq");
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
        let p = seed("gemma-4-e2b-vllm-cpu-bf16");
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
