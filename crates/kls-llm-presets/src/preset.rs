//! Runtime presets: what each local server can do and which fields it takes.

use serde::{Deserialize, Serialize};

/// The server program a launch profile runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Runtime {
    /// llama.cpp's `llama-server` (any backend it was built with: Vulkan,
    /// CUDA, ROCm/HIP, Metal, CPU).
    LlamaServer,
    /// `vllm serve` on NVIDIA CUDA.
    VllmCuda,
    /// `vllm serve` on AMD ROCm.
    VllmRocm,
    /// `vllm serve` on the CPU backend.
    VllmCpu,
    /// `ollama serve`.
    Ollama,
    /// LiteLLM proxy (`litellm --config`).
    Litellm,
    /// LM Studio's headless server (`lms server start`).
    Lmstudio,
    /// Any other OpenAI-compatible server: every field is open and nothing
    /// is verified.
    Custom,
}

impl Runtime {
    pub const ALL: [Runtime; 8] = [
        Runtime::LlamaServer,
        Runtime::VllmCuda,
        Runtime::VllmRocm,
        Runtime::VllmCpu,
        Runtime::Ollama,
        Runtime::Litellm,
        Runtime::Lmstudio,
        Runtime::Custom,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Runtime::LlamaServer => "llama-server",
            Runtime::VllmCuda => "vllm-cuda",
            Runtime::VllmRocm => "vllm-rocm",
            Runtime::VllmCpu => "vllm-cpu",
            Runtime::Ollama => "ollama",
            Runtime::Litellm => "litellm",
            Runtime::Lmstudio => "lmstudio",
            Runtime::Custom => "custom",
        }
    }

    pub fn parse(s: &str) -> Option<Runtime> {
        let s = s.trim().to_ascii_lowercase();
        let s = match s.as_str() {
            "llama.cpp" | "llamacpp" | "llama-cpp" => "llama-server",
            "vllm" => "vllm-cuda",
            "lm-studio" | "lms" => "lmstudio",
            "openai-compatible" => "custom",
            other => other,
        };
        Runtime::ALL.into_iter().find(|r| r.id() == s)
    }

    pub fn is_vllm(self) -> bool {
        matches!(
            self,
            Runtime::VllmCuda | Runtime::VllmRocm | Runtime::VllmCpu
        )
    }

    pub fn preset(self) -> &'static Preset {
        PRESETS
            .iter()
            .find(|p| p.runtime == self)
            .expect("every runtime has a preset")
    }
}

/// A capability shown as a tag beside the runtime when the user picks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    /// Serves several requests at once (continuous batching or slots).
    ConcurrentSessions,
    /// Reuses the KV cache of a shared prompt prefix.
    PrefixCache,
    /// Loads quantised weights (AWQ, GPTQ, GGUF quants, FP8).
    Quantization,
    /// OpenAI tool calls.
    ToolCalls,
    /// Image input.
    Vision,
    /// `/v1/embeddings`.
    Embeddings,
    /// SSE streaming.
    Streaming,
    /// Serves more than one model from one process.
    MultiModel,
    /// The broker can start and stop it.
    ManagedLaunch,
    /// The runtime can fetch weights itself.
    ModelPull,
    /// GPU acceleration.
    Gpu,
    /// Runs without a GPU.
    CpuOnly,
}

impl Feature {
    pub fn label(self) -> &'static str {
        match self {
            Feature::ConcurrentSessions => "concurrent sessions",
            Feature::PrefixCache => "prefix cache",
            Feature::Quantization => "quantization",
            Feature::ToolCalls => "tool calls",
            Feature::Vision => "vision",
            Feature::Embeddings => "embeddings",
            Feature::Streaming => "streaming",
            Feature::MultiModel => "multi-model",
            Feature::ManagedLaunch => "managed launch",
            Feature::ModelPull => "model pull",
            Feature::Gpu => "gpu",
            Feature::CpuOnly => "cpu",
        }
    }
}

/// How a field's value is checked.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FieldKind {
    Text,
    Path,
    Int { min: i64, max: i64 },
    Float { min: f64, max: f64 },
    Bool,
    Enum { options: &'static [&'static str] },
}

/// Where a field's value goes on the command line.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "type", content = "name", rename_all = "snake_case")]
pub enum FieldTarget {
    /// `--flag value`, or just `--flag` for a true [`FieldKind::Bool`].
    Flag(&'static str),
    /// An environment variable on the server process.
    Env(&'static str),
    /// Consumed by the plan builder itself (the model, the served name).
    Internal,
}

/// One field a runtime unlocks in the provider wizard.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: FieldKind,
    pub target: FieldTarget,
    /// The feature this field belongs to, shown as a tag beside it.
    pub feature: Option<Feature>,
    pub help: &'static str,
}

/// What Keleustes and the broker know about one runtime.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Preset {
    pub runtime: Runtime,
    pub label: &'static str,
    /// The program looked up on PATH.
    pub binary: &'static str,
    pub default_port: u16,
    /// Readiness probe: 200 is ready, 503 is still loading.
    pub health_path: &'static str,
    pub models_path: &'static str,
    pub features: &'static [Feature],
    pub fields: &'static [FieldSpec],
    /// The field that bounds concurrent requests, used to size the broker's
    /// semaphore.
    pub concurrency_field: Option<&'static str>,
    /// Flags `extra_args` may carry beyond the fields (vLLM and llama-server
    /// both have hundreds; a closed list keeps a profile from passing one that
    /// opens a file or a network listener).
    pub extra_flags: &'static [&'static str],
    /// False for `custom`: features may not work and nothing is checked.
    pub verified: bool,
}

impl Preset {
    pub fn field(&self, key: &str) -> Option<&'static FieldSpec> {
        self.fields.iter().find(|f| f.key == key)
    }
}

const fn f(
    key: &'static str,
    label: &'static str,
    kind: FieldKind,
    target: FieldTarget,
    feature: Option<Feature>,
    help: &'static str,
) -> FieldSpec {
    FieldSpec {
        key,
        label,
        kind,
        target,
        feature,
        help,
    }
}

use Feature as F;
use FieldKind as K;
use FieldTarget as T;

const CTX_MAX: i64 = 1 << 21;

const LLAMA_FIELDS: &[FieldSpec] = &[
    f(
        "ctx_size",
        "Context size",
        K::Int {
            min: 0,
            max: CTX_MAX,
        },
        T::Flag("--ctx-size"),
        None,
        "Tokens of context; 0 reads the model's own.",
    ),
    f(
        "n_gpu_layers",
        "GPU layers",
        K::Int { min: 0, max: 999 },
        T::Flag("--n-gpu-layers"),
        Some(F::Gpu),
        "Layers offloaded to the GPU; 99 offloads all.",
    ),
    f(
        "flash_attn",
        "Flash attention",
        K::Enum {
            options: &["auto", "on", "off"],
        },
        T::Flag("--flash-attn"),
        Some(F::Gpu),
        "",
    ),
    f(
        "parallel",
        "Parallel slots",
        K::Int { min: 1, max: 256 },
        T::Flag("--parallel"),
        Some(F::ConcurrentSessions),
        "Requests served at once; the context is split between them.",
    ),
    f(
        "cache_type_k",
        "KV cache type (K)",
        K::Enum {
            options: &[
                "f16", "bf16", "q8_0", "q4_0", "q4_1", "q5_0", "q5_1", "iq4_nl",
            ],
        },
        T::Flag("--cache-type-k"),
        Some(F::Quantization),
        "",
    ),
    f(
        "cache_type_v",
        "KV cache type (V)",
        K::Enum {
            options: &[
                "f16", "bf16", "q8_0", "q4_0", "q4_1", "q5_0", "q5_1", "iq4_nl",
            ],
        },
        T::Flag("--cache-type-v"),
        Some(F::Quantization),
        "",
    ),
    f(
        "cache_reuse",
        "Cache reuse chunk",
        K::Int { min: 0, max: 65536 },
        T::Flag("--cache-reuse"),
        Some(F::PrefixCache),
        "Minimum chunk reused from the KV cache by shifting.",
    ),
    f(
        "batch_size",
        "Batch size",
        K::Int {
            min: 1,
            max: 1 << 20,
        },
        T::Flag("--batch-size"),
        None,
        "",
    ),
    f(
        "ubatch_size",
        "Micro-batch size",
        K::Int {
            min: 1,
            max: 1 << 20,
        },
        T::Flag("--ubatch-size"),
        None,
        "",
    ),
    f(
        "threads",
        "Threads",
        K::Int { min: 1, max: 1024 },
        T::Flag("--threads"),
        Some(F::CpuOnly),
        "",
    ),
    f(
        "jinja",
        "Chat template (jinja)",
        K::Bool,
        T::Flag("--jinja"),
        Some(F::ToolCalls),
        "Use the model's own chat template; needed for tool calls.",
    ),
    f(
        "mmproj",
        "Multimodal projector",
        K::Path,
        T::Flag("--mmproj"),
        Some(F::Vision),
        "",
    ),
    f(
        "mlock",
        "Lock in RAM",
        K::Bool,
        T::Flag("--mlock"),
        None,
        "",
    ),
    f(
        "no_mmap",
        "No mmap",
        K::Bool,
        T::Flag("--no-mmap"),
        None,
        "",
    ),
    f(
        "served_model_name",
        "Served model name",
        K::Text,
        T::Internal,
        None,
        "The name clients ask for (llama-server --alias).",
    ),
];

const VLLM_FIELDS: &[FieldSpec] = &[
    f(
        "revision",
        "Revision",
        K::Text,
        T::Flag("--revision"),
        None,
        "",
    ),
    f(
        "quantization",
        "Quantization",
        K::Enum {
            options: &[
                "awq",
                "awq_marlin",
                "gptq",
                "gptq_marlin",
                "fp8",
                "bitsandbytes",
                "gguf",
                "compressed-tensors",
            ],
        },
        T::Flag("--quantization"),
        Some(F::Quantization),
        "",
    ),
    f(
        "dtype",
        "Dtype",
        K::Enum {
            options: &["auto", "half", "float16", "bfloat16", "float32"],
        },
        T::Flag("--dtype"),
        None,
        "",
    ),
    f(
        "gpu_memory_utilization",
        "GPU memory utilization",
        K::Float {
            min: 0.05,
            max: 0.99,
        },
        T::Flag("--gpu-memory-utilization"),
        Some(F::Gpu),
        "",
    ),
    f(
        "max_model_len",
        "Max model length",
        K::Int {
            min: 256,
            max: CTX_MAX,
        },
        T::Flag("--max-model-len"),
        None,
        "",
    ),
    f(
        "max_num_seqs",
        "Max concurrent sequences",
        K::Int { min: 1, max: 4096 },
        T::Flag("--max-num-seqs"),
        Some(F::ConcurrentSessions),
        "",
    ),
    f(
        "enable_prefix_caching",
        "Prefix caching",
        K::Bool,
        T::Flag("--enable-prefix-caching"),
        Some(F::PrefixCache),
        "",
    ),
    f(
        "tensor_parallel_size",
        "Tensor parallel size",
        K::Int { min: 1, max: 64 },
        T::Flag("--tensor-parallel-size"),
        Some(F::Gpu),
        "",
    ),
    f(
        "kv_cache_dtype",
        "KV cache dtype",
        K::Enum {
            options: &["auto", "fp8", "fp8_e4m3", "fp8_e5m2"],
        },
        T::Flag("--kv-cache-dtype"),
        Some(F::Quantization),
        "",
    ),
    f(
        "enforce_eager",
        "Eager mode",
        K::Bool,
        T::Flag("--enforce-eager"),
        None,
        "Skip CUDA/HIP graph capture: slower, less memory, faster start.",
    ),
    f(
        "enable_auto_tool_choice",
        "Auto tool choice",
        K::Bool,
        T::Flag("--enable-auto-tool-choice"),
        Some(F::ToolCalls),
        "",
    ),
    f(
        "tool_call_parser",
        "Tool call parser",
        K::Text,
        T::Flag("--tool-call-parser"),
        Some(F::ToolCalls),
        "",
    ),
    f(
        "trust_remote_code",
        "Trust remote code",
        K::Bool,
        T::Flag("--trust-remote-code"),
        None,
        "Runs Python from the model repository. Off unless you trust it.",
    ),
    f(
        "served_model_name",
        "Served model name",
        K::Text,
        T::Internal,
        None,
        "",
    ),
];

const VLLM_ROCM_FIELDS: &[FieldSpec] = &[f(
    "hsa_override_gfx_version",
    "HSA_OVERRIDE_GFX_VERSION",
    K::Text,
    T::Env("HSA_OVERRIDE_GFX_VERSION"),
    Some(F::Gpu),
    "For GPUs ROCm does not list, such as gfx1103 (11.0.0).",
)];

const VLLM_CPU_FIELDS: &[FieldSpec] = &[
    f(
        "cpu_kvcache_space",
        "CPU KV cache (GiB)",
        K::Int { min: 1, max: 4096 },
        T::Env("VLLM_CPU_KVCACHE_SPACE"),
        Some(F::CpuOnly),
        "",
    ),
    f(
        "cpu_omp_threads_bind",
        "OMP thread binding",
        K::Text,
        T::Env("VLLM_CPU_OMP_THREADS_BIND"),
        Some(F::CpuOnly),
        "auto, all, or a core list such as 0-15.",
    ),
];

const OLLAMA_FIELDS: &[FieldSpec] = &[
    f(
        "num_parallel",
        "Parallel requests",
        K::Int { min: 1, max: 256 },
        T::Env("OLLAMA_NUM_PARALLEL"),
        Some(F::ConcurrentSessions),
        "",
    ),
    f(
        "context_length",
        "Context length",
        K::Int {
            min: 256,
            max: CTX_MAX,
        },
        T::Env("OLLAMA_CONTEXT_LENGTH"),
        None,
        "",
    ),
    f(
        "max_loaded_models",
        "Max loaded models",
        K::Int { min: 1, max: 64 },
        T::Env("OLLAMA_MAX_LOADED_MODELS"),
        Some(F::MultiModel),
        "",
    ),
    f(
        "keep_alive",
        "Keep alive",
        K::Text,
        T::Env("OLLAMA_KEEP_ALIVE"),
        None,
        "How long a model stays loaded, such as 5m or -1.",
    ),
    f(
        "flash_attention",
        "Flash attention",
        K::Bool,
        T::Env("OLLAMA_FLASH_ATTENTION"),
        Some(F::Gpu),
        "",
    ),
    f(
        "kv_cache_type",
        "KV cache type",
        K::Enum {
            options: &["f16", "q8_0", "q4_0"],
        },
        T::Env("OLLAMA_KV_CACHE_TYPE"),
        Some(F::Quantization),
        "",
    ),
    f(
        "served_model_name",
        "Model tag",
        K::Text,
        T::Internal,
        None,
        "",
    ),
];

const LITELLM_FIELDS: &[FieldSpec] = &[
    f(
        "config",
        "Config file",
        K::Path,
        T::Flag("--config"),
        Some(F::MultiModel),
        "LiteLLM proxy config (model_list).",
    ),
    f(
        "num_workers",
        "Workers",
        K::Int { min: 1, max: 256 },
        T::Flag("--num_workers"),
        Some(F::ConcurrentSessions),
        "",
    ),
    f(
        "served_model_name",
        "Model name",
        K::Text,
        T::Internal,
        None,
        "",
    ),
];

const LMSTUDIO_FIELDS: &[FieldSpec] = &[
    f(
        "context_length",
        "Context length",
        K::Int {
            min: 256,
            max: CTX_MAX,
        },
        T::Internal,
        None,
        "Passed to lms load.",
    ),
    f(
        "gpu",
        "GPU offload",
        K::Enum {
            options: &["max", "off", "0.25", "0.5", "0.75"],
        },
        T::Internal,
        Some(F::Gpu),
        "",
    ),
    f(
        "served_model_name",
        "Model identifier",
        K::Text,
        T::Internal,
        None,
        "",
    ),
];

const CUSTOM_FIELDS: &[FieldSpec] = &[
    f(
        "binary",
        "Program",
        K::Text,
        T::Internal,
        None,
        "The server program, looked up on PATH.",
    ),
    f(
        "args",
        "Arguments",
        K::Text,
        T::Internal,
        None,
        "The full argument list. {host}, {port} and {model} are filled in.",
    ),
    f("health_path", "Health path", K::Text, T::Internal, None, ""),
    f(
        "served_model_name",
        "Served model name",
        K::Text,
        T::Internal,
        None,
        "",
    ),
];

const LLAMA_EXTRA: &[&str] = &[
    "--temp",
    "--top-p",
    "--top-k",
    "--min-p",
    "--repeat-penalty",
    "--seed",
    "--rope-scaling",
    "--rope-freq-base",
    "--rope-freq-scale",
    "--yarn-orig-ctx",
    "--defrag-thold",
    "--n-predict",
    "--keep",
    "--split-mode",
    "--tensor-split",
    "--main-gpu",
    "--device",
    "--override-tensor",
    "--cont-batching",
    "--no-cont-batching",
    "--reasoning-format",
    "--reasoning-budget",
    "--chat-template",
    "--swa-full",
    "--kv-unified",
    "--no-kv-offload",
    "--cpu-moe",
    "--n-cpu-moe",
];

const VLLM_EXTRA: &[&str] = &[
    "--max-num-batched-tokens",
    "--enable-chunked-prefill",
    "--no-enable-chunked-prefill",
    "--block-size",
    "--swap-space",
    "--cpu-offload-gb",
    "--pipeline-parallel-size",
    "--seed",
    "--tokenizer-mode",
    "--generation-config",
    "--reasoning-parser",
    "--chat-template-content-format",
    "--limit-mm-per-prompt",
    "--max-logprobs",
    "--disable-log-requests",
    "--enable-chunked-prefill",
    "--compilation-config",
    "--async-scheduling",
    "--max-seq-len-to-capture",
];

pub static PRESETS: &[Preset] = &[
    Preset {
        runtime: Runtime::LlamaServer,
        label: "llama.cpp (llama-server)",
        binary: "llama-server",
        default_port: 18080,
        health_path: "/health",
        models_path: "/v1/models",
        features: &[
            F::ConcurrentSessions,
            F::PrefixCache,
            F::Quantization,
            F::ToolCalls,
            F::Vision,
            F::Embeddings,
            F::Streaming,
            F::ManagedLaunch,
            F::ModelPull,
            F::Gpu,
            F::CpuOnly,
        ],
        fields: LLAMA_FIELDS,
        concurrency_field: Some("parallel"),
        extra_flags: LLAMA_EXTRA,
        verified: true,
    },
    Preset {
        runtime: Runtime::VllmCuda,
        label: "vLLM (CUDA)",
        binary: "vllm",
        default_port: 8000,
        health_path: "/health",
        models_path: "/v1/models",
        features: &[
            F::ConcurrentSessions,
            F::PrefixCache,
            F::Quantization,
            F::ToolCalls,
            F::Vision,
            F::Embeddings,
            F::Streaming,
            F::ManagedLaunch,
            F::ModelPull,
            F::Gpu,
        ],
        fields: VLLM_FIELDS,
        concurrency_field: Some("max_num_seqs"),
        extra_flags: VLLM_EXTRA,
        verified: true,
    },
    Preset {
        runtime: Runtime::VllmRocm,
        label: "vLLM (ROCm)",
        binary: "vllm",
        default_port: 8000,
        health_path: "/health",
        models_path: "/v1/models",
        features: &[
            F::ConcurrentSessions,
            F::PrefixCache,
            F::Quantization,
            F::ToolCalls,
            F::Vision,
            F::Embeddings,
            F::Streaming,
            F::ManagedLaunch,
            F::ModelPull,
            F::Gpu,
        ],
        fields: VLLM_ROCM_ALL,
        concurrency_field: Some("max_num_seqs"),
        extra_flags: VLLM_EXTRA,
        verified: true,
    },
    Preset {
        runtime: Runtime::VllmCpu,
        label: "vLLM (CPU)",
        binary: "vllm",
        default_port: 8000,
        health_path: "/health",
        models_path: "/v1/models",
        features: &[
            F::ConcurrentSessions,
            F::PrefixCache,
            F::ToolCalls,
            F::Embeddings,
            F::Streaming,
            F::ManagedLaunch,
            F::ModelPull,
            F::CpuOnly,
        ],
        fields: VLLM_CPU_ALL,
        concurrency_field: Some("max_num_seqs"),
        extra_flags: VLLM_EXTRA,
        verified: true,
    },
    Preset {
        runtime: Runtime::Ollama,
        label: "Ollama",
        binary: "ollama",
        default_port: 11434,
        health_path: "/",
        models_path: "/v1/models",
        features: &[
            F::ConcurrentSessions,
            F::Quantization,
            F::ToolCalls,
            F::Vision,
            F::Embeddings,
            F::Streaming,
            F::MultiModel,
            F::ManagedLaunch,
            F::ModelPull,
            F::Gpu,
            F::CpuOnly,
        ],
        fields: OLLAMA_FIELDS,
        concurrency_field: Some("num_parallel"),
        extra_flags: &[],
        verified: true,
    },
    Preset {
        runtime: Runtime::Litellm,
        label: "LiteLLM proxy",
        binary: "litellm",
        default_port: 4000,
        health_path: "/health/liveliness",
        models_path: "/v1/models",
        features: &[
            F::ConcurrentSessions,
            F::ToolCalls,
            F::Vision,
            F::Embeddings,
            F::Streaming,
            F::MultiModel,
            F::ManagedLaunch,
        ],
        fields: LITELLM_FIELDS,
        concurrency_field: None,
        extra_flags: &["--detailed_debug", "--num_requests"],
        verified: true,
    },
    Preset {
        runtime: Runtime::Lmstudio,
        label: "LM Studio",
        binary: "lms",
        default_port: 1234,
        health_path: "/v1/models",
        models_path: "/v1/models",
        features: &[
            F::ToolCalls,
            F::Vision,
            F::Embeddings,
            F::Streaming,
            F::MultiModel,
            F::ManagedLaunch,
            F::ModelPull,
            F::Gpu,
            F::CpuOnly,
        ],
        fields: LMSTUDIO_FIELDS,
        concurrency_field: None,
        extra_flags: &[],
        verified: true,
    },
    Preset {
        runtime: Runtime::Custom,
        label: "Other OpenAI-compatible server",
        binary: "",
        default_port: 8080,
        health_path: "/v1/models",
        models_path: "/v1/models",
        features: &[F::Streaming],
        fields: CUSTOM_FIELDS,
        concurrency_field: None,
        extra_flags: &[],
        verified: false,
    },
];

// The ROCm and CPU presets take every vLLM field plus their own env fields.
// Rust has no const slice concatenation, so these are spelled out once.
const VLLM_ROCM_ALL: &[FieldSpec] =
    &concat_fields::<{ VLLM_FIELDS.len() + VLLM_ROCM_FIELDS.len() }>(VLLM_FIELDS, VLLM_ROCM_FIELDS);
const VLLM_CPU_ALL: &[FieldSpec] =
    &concat_fields::<{ VLLM_FIELDS.len() + VLLM_CPU_FIELDS.len() }>(VLLM_FIELDS, VLLM_CPU_FIELDS);

const fn concat_fields<const N: usize>(a: &[FieldSpec], b: &[FieldSpec]) -> [FieldSpec; N] {
    const BLANK: FieldSpec = f("", "", K::Text, T::Internal, None, "");
    let mut out = [BLANK; N];
    let mut i = 0;
    while i < a.len() {
        out[i] = copy_field(&a[i]);
        i += 1;
    }
    let mut j = 0;
    while j < b.len() {
        out[i + j] = copy_field(&b[j]);
        j += 1;
    }
    out
}

const fn copy_field(x: &FieldSpec) -> FieldSpec {
    FieldSpec {
        key: x.key,
        label: x.label,
        kind: match &x.kind {
            K::Text => K::Text,
            K::Path => K::Path,
            K::Int { min, max } => K::Int {
                min: *min,
                max: *max,
            },
            K::Float { min, max } => K::Float {
                min: *min,
                max: *max,
            },
            K::Bool => K::Bool,
            K::Enum { options } => K::Enum { options },
        },
        target: x.target,
        feature: x.feature,
        help: x.help,
    }
}

/// Checks one field value against its kind; returns the canonical text.
pub fn check_value(spec: &FieldSpec, raw: &str) -> Result<String, String> {
    let v = raw.trim();
    if v.chars().any(|c| c.is_control()) {
        return Err(format!("{}: control characters are not allowed", spec.key));
    }
    match &spec.kind {
        K::Text => {
            if v.len() > 256 {
                return Err(format!("{}: longer than 256 characters", spec.key));
            }
            Ok(v.to_string())
        }
        K::Path => {
            if v.is_empty() || v.len() > 1024 || v.starts_with('-') {
                return Err(format!("{}: not a usable path", spec.key));
            }
            Ok(v.to_string())
        }
        K::Int { min, max } => {
            let n: i64 = v
                .parse()
                .map_err(|_| format!("{}: not a whole number", spec.key))?;
            if n < *min || n > *max {
                return Err(format!("{}: {n} is outside {min}..={max}", spec.key));
            }
            Ok(n.to_string())
        }
        K::Float { min, max } => {
            let n: f64 = v
                .parse()
                .map_err(|_| format!("{}: not a number", spec.key))?;
            if !n.is_finite() || n < *min || n > *max {
                return Err(format!("{}: {n} is outside {min}..={max}", spec.key));
            }
            Ok(v.to_string())
        }
        K::Bool => match v {
            "true" | "1" | "on" | "yes" => Ok("true".into()),
            "false" | "0" | "off" | "no" | "" => Ok("false".into()),
            _ => Err(format!("{}: not true or false", spec.key)),
        },
        K::Enum { options } => {
            if options.contains(&v) {
                Ok(v.to_string())
            } else {
                Err(format!(
                    "{}: {v} is not one of {}",
                    spec.key,
                    options.join(", ")
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_runtime_has_one_preset_and_round_trips() {
        for r in Runtime::ALL {
            assert_eq!(r.preset().runtime, r);
            assert_eq!(Runtime::parse(r.id()), Some(r));
        }
        assert_eq!(Runtime::parse("llama.cpp"), Some(Runtime::LlamaServer));
        assert_eq!(Runtime::parse("vllm"), Some(Runtime::VllmCuda));
        assert_eq!(Runtime::parse("nope"), None);
    }

    #[test]
    fn only_custom_is_unverified() {
        for p in PRESETS {
            assert_eq!(p.verified, p.runtime != Runtime::Custom, "{:?}", p.runtime);
        }
    }

    #[test]
    fn rocm_and_cpu_carry_every_vllm_field() {
        for r in [Runtime::VllmRocm, Runtime::VllmCpu] {
            for f in VLLM_FIELDS {
                assert!(r.preset().field(f.key).is_some(), "{r:?} lacks {}", f.key);
            }
        }
        assert!(
            Runtime::VllmRocm
                .preset()
                .field("hsa_override_gfx_version")
                .is_some()
        );
        assert!(
            Runtime::VllmCpu
                .preset()
                .field("cpu_kvcache_space")
                .is_some()
        );
        assert!(
            Runtime::VllmCuda
                .preset()
                .field("cpu_kvcache_space")
                .is_none()
        );
    }

    #[test]
    fn field_keys_are_unique_per_preset() {
        for p in PRESETS {
            let mut keys: Vec<_> = p.fields.iter().map(|f| f.key).collect();
            keys.sort();
            let n = keys.len();
            keys.dedup();
            assert_eq!(n, keys.len(), "{:?}", p.runtime);
        }
    }

    #[test]
    fn values_are_checked_by_kind() {
        let p = Runtime::VllmCuda.preset();
        assert_eq!(
            check_value(p.field("max_model_len").unwrap(), "131072").unwrap(),
            "131072"
        );
        assert!(check_value(p.field("max_model_len").unwrap(), "12").is_err());
        assert!(check_value(p.field("gpu_memory_utilization").unwrap(), "1.5").is_err());
        assert!(check_value(p.field("quantization").unwrap(), "awq").is_ok());
        assert!(check_value(p.field("quantization").unwrap(), "evil").is_err());
        assert_eq!(
            check_value(p.field("enable_prefix_caching").unwrap(), "on").unwrap(),
            "true"
        );
        let l = Runtime::LlamaServer.preset();
        assert!(check_value(l.field("mmproj").unwrap(), "--rpc").is_err());
        assert!(check_value(l.field("ctx_size").unwrap(), "1\n2").is_err());
    }
}
