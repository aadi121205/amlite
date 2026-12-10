//! amlite — lightweight Apple Music client for Linux.
//!
//! This library crate holds the non-UI building blocks; the GTK binary
//! (`src/main.rs`) wires them together. See `docs/ARCHITECTURE.md`.

pub mod config;
pub mod discord;
pub mod history;
pub mod lastfm;
pub mod lyrics;
pub mod model;
pub mod mpris;
pub mod recommender;
pub mod traylyric;
