//! agent-hub: a local daemon that runs coding agents side by side. See `docs/design.md`.

pub mod acp;
pub mod actor;
pub mod agent;
pub mod api;
pub mod child;
pub mod claude;
pub mod client;
pub mod codex;
pub mod delegation;
pub mod hub;
pub mod mcp;
pub mod model;
pub mod output;
pub mod process;
pub mod providers;
pub mod sessions;
pub mod store;
pub mod usage;
pub mod worktree;
