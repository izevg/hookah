//! Use cases: one per agent event `hookah` reacts to.

pub mod baseline;
pub mod check_edit;
pub mod check_session;
pub mod request;
pub mod slop;
pub mod status;
mod stop;
pub mod update;

pub use baseline::{ComputeBaseline, StartSession};
pub use check_edit::CheckEdit;
pub use check_session::CheckSession;
pub use request::{CheckRun, EditRequest, Outcome, StartRequest, StopRequest};
pub use slop::{AuditSlop, FileAudit, SlopAudit, SlopRequest, SlopSelection};
pub use status::{ProjectStatus, ReadStatus};
pub use update::{
    Mode as UpdateMode, Report as UpdateReport, RunUpdate, ScheduleUpdate, UpdateEnv,
};
