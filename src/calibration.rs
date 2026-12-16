//! Host-local observations for shadow planning only. Admission remains fixed.
use serde::{Deserialize, Serialize};

mod model;
pub(crate) use model::fixed_bytes;
pub use model::{Estimate, History};

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
pub enum Profile {
    Cargo,
    Rustc,
    Docker,
    Tsc,
    Vite,
    Vitest,
    Build,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
pub enum Mode {
    Cold,
    Incremental,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Observation {
    pub profile: Profile,
    pub mode: Mode,
    pub peak_bytes: u64,
    pub duration_ms: u64,
}
