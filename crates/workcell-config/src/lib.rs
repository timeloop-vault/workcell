//! The Workcell config model, its validation and the generator.
//!
//! [`load`] reads a `workcell.yaml` strictly (unknown fields and repeated keys are errors).
//! [`generate`] turns the result into a fixed output tree: the engine config
//! (`engine.json`, the engine's own [`workcell_engine::EngineConfig`]) and the permissions file
//! of each harness in use. [`write_tree`] puts that tree on disk. Secrets are parsed and checked
//! but appear in no generated file.
//!
//! See docs/adr/0004-generic-config-and-generator.md for the generic config and generator,
//! docs/adr/0013-harness-permission-policy.md for the permission ceiling and the ask-everything
//! harness settings, and docs/adr/0016-workcell-config-and-generator.md for this config and its
//! output tree.

mod error;
mod generate;
mod model;
mod validate;

pub use error::{ConfigError, GenerateError, WriteError};
pub use generate::{
    CLAUDE_ASK_ALL_JSON, CLAUDE_SETTINGS_PATH, ENGINE_JSON_PATH, GeneratedFile,
    OPENCODE_ASK_ALL_JSON, OPENCODE_CONFIG_PATH, generate, write_tree,
};
pub use model::{Agent, SecretSource, WorkcellConfig};
pub use validate::{CONFIG_VERSION, load};
