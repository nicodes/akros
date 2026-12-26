#![forbid(unsafe_code)]

mod api;
mod engine;
mod metadata;
mod policy;
mod release;
mod status;

pub use api::{Gh, GitHub};
pub use engine::{Engine, Evaluation, Pause, State};
pub use metadata::{BotCommit, Dependency, verified_updates};
pub use policy::{Change, Tier, classify};
pub use status::{
    Attention, PullDetail, PullObservation, PullSelection, Status, pull_detail, status,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
