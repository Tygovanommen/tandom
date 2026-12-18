//! Logic for the Tandom app. No GUI code in this crate.

pub mod agent;
pub mod api;
pub mod config;
pub mod env;
pub mod forge;
pub mod git;
pub mod gitops;
pub mod gitlog;
pub mod model;
pub mod notify;
pub mod claude;
pub mod commit_message;
pub mod codex;
pub mod copy;
pub mod diff;
pub mod files;
mod fsutil;
pub mod log;
pub mod history;
pub mod links;
pub mod dev_server;
pub mod browser_shim;
pub mod weblinks;
pub mod workspace_ops;
pub mod ops;
mod proc;
pub mod state;
pub mod sound;
pub mod markdown;
pub mod terminal;
pub mod update;
pub mod search;
pub mod setup;
#[cfg(test)]
mod test_support;
mod text;
pub mod skills;
