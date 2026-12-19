//! The Workcell config model, its validation and the generator.
//!
//! [`load`] reads a `workcell.yaml` strictly (unknown fields and repeated keys are errors).
//!
//! Agents are harness-neutral: an agent holds only its permission ceiling. Everything tied to a
//! harness (command, arguments, passed-through environment names) sits in the `harnesses`
//! section, one entry per harness side by side. The top-level `harness` selects the one in use;
//! [`generate`] uses it and [`generate_for`] takes another (the command-line override). Every
//! agent runs on the selected harness. Every `harnesses` entry is validated, selected or not.
//!
//! The generated tree is the engine config (`engine.json`, the engine's own
//! [`workcell_engine::EngineConfig`]) and the permissions file of the selected harness only.
//! [`write_tree`] puts that tree on disk. Secrets are parsed and checked but appear in no
//! generated file.
//!
//! See docs/adr/0004-generic-config-and-generator.md for the generic config and generator,
//! docs/adr/0013-harness-permission-policy.md for the permission ceiling and the ask-everything
//! harness settings, and docs/adr/0016-workcell-config-and-generator.md for this config and its
//! output tree.

mod error;
mod generate;
mod model;
mod validate;

pub use error::{ConfigError, GenerateError, ModelProxyUrlError, WriteError};
pub use generate::{
    CLAUDE_ASK_ALL_JSON, CLAUDE_SETTINGS_PATH, ENGINE_JSON_PATH, GeneratedFile,
    OPENCODE_ASK_ALL_JSON, OPENCODE_CONFIG_PATH, generate, generate_for, write_tree,
};
pub use model::{
    Agent, HarnessKey, HarnessSettings, ModelProxy, SandboxKind, SandboxSettings, SecretSource,
    WorkcellConfig, harness_name, parse_harness,
};
pub use validate::{CONFIG_VERSION, load};
