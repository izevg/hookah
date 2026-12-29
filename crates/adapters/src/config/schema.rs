//! `.hookah.toml` schema.
//!
//! Optional per-project settings: typed `[cpp]` configuration (re-exported from [`super::cpp`]),
//! explicit tool commands per check kind, disabled checks, time budgets, report limits, and
//! ignore globs.

pub use super::cpp::{
    CppConfig, CppLintTool, CppSection, CppSetting, CppTestMapping, CppTestRunner, CppTestSection,
    CppTypecheckTool,
};
