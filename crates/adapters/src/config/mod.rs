//! Project configuration: `.hookah.toml`, `.hookah.local.toml`, and the user config.
//!
//! [`env`] resolves per-project tool environments, model filters, slop settings, policies, and
//! C/C++ settings; [`cpp`] defines the typed `[cpp]` configuration schema and validation helpers.

pub mod cpp;
pub mod env;
pub mod overlay;
pub mod schema;
