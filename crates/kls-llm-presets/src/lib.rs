//! Local model server presets shared by Keleustes and `kls-broker`.
//!
//! The same table drives three things that must agree byte for byte:
//! the provider wizard (which fields a runtime unlocks, which features it
//! has), the command preview the UI shows, and the argv the broker runs.
//! Keleustes never builds a command line by string concatenation; both
//! sides call [`profile::LaunchProfile::plan`].
//!
//! - [`preset`]: one [`preset::Preset`] per runtime (vLLM on CUDA, ROCm or
//!   CPU, llama-server, ollama, LiteLLM, LM Studio, custom), with feature
//!   tags and the [`preset::FieldSpec`]s it accepts.
//! - [`profile`]: a saved way to serve one model card on one runtime, and
//!   the validated [`profile::LaunchPlan`] built from it.
//! - [`card`]: model cards read from the Hugging Face API, with artifacts
//!   per format (GGUF quants, AWQ, BF16).
//! - [`sandbox`]: the optional bubblewrap wrapper, ported from belai's
//!   `internal/sandbox.BwrapArgs`, with GPU device binds.
//! - [`file`]: a profile as a library file.
//! - [`seeds`]: the built-in launch profiles (Gemma 4 E4B and E2B on
//!   llama-server Vulkan, vLLM ROCm and vLLM CPU).

pub mod card;
pub mod file;
pub mod preset;
pub mod profile;
pub mod sandbox;
pub mod seeds;

pub use card::{Artifact, ArtifactFormat, CardMeta, ModelCard};
pub use preset::{Feature, FieldKind, FieldSpec, FieldTarget, Preset, Runtime};
pub use profile::{LaunchPlan, LaunchProfile, ModelSource, Runner, SandboxMode};
pub use sandbox::{BwrapSpec, GpuDevices};
