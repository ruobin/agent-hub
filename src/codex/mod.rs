//! Codex, through `codex app-server`. See `docs/codex.md`.

pub mod protocol;
mod session;

pub use session::{SessionConfig, find_prompt, spawn};
