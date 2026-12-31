//! Core logic for moving an AI coding workspace between computers.
//!
//! This crate never prints, prompts, or exits the process. It returns typed
//! reports and errors so that any front end can use it.
#![deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

pub mod agent;
pub mod apply;
pub mod bundle;
pub mod download;
pub mod entry_path;
pub mod envfiles;
pub mod error;
mod fsutil;
pub mod git;
mod hash;
mod journal;
mod jsonl;
pub mod library;
pub mod manifest;
pub mod pack;
pub mod passphrase;
pub mod paths;
pub mod project;
pub mod python;
pub mod remote;
mod restore;
mod rewrite;
pub mod runtime;
pub mod scan;

mod select;
pub mod setup;
pub mod share;
pub mod state;
pub mod tools;
pub mod undo;
pub mod unpack;
pub mod warning;

pub use error::{Error, Result};

/// The product and command name. Change it here (and the `[[bin]]` name in
/// `crates/cli/Cargo.toml`) to rename the tool.
pub const APP_NAME: &str = "carryon";
/// Extension of the encrypted bundle files, without the dot.
pub const BUNDLE_EXTENSION: &str = APP_NAME;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
