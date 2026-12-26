//! Codex, through `codex app-server`. See `docs/codex.md`.

pub mod protocol;
mod server;
mod session;

pub use server::{Codex, SessionConfig};
pub use session::{find_prompt, spawn};
