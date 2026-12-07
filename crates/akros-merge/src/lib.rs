#![forbid(unsafe_code)]

mod api;
mod engine;
mod metadata;
mod policy;
mod release;

pub use api::{Gh, GitHub};
pub use engine::{Engine, Evaluation, State};
pub use metadata::{BotCommit, Dependency, verified_updates};
pub use policy::{Change, Tier, classify};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
