//! Ablage core: shared by the server program (`ablage-server`) and the desktop client (`ablage`).

pub mod ai;
pub mod backup;
pub mod chat;
pub mod cli;
pub mod engine;
pub mod mail;
pub mod mcp;
pub mod model;
pub mod reminders;
pub mod remote;
pub mod pwa;
pub mod server;
pub mod sso;
mod storage;
pub mod zip;
