//! Tab implementations.

pub mod app_history;
pub mod autoruns;
pub mod connections;
pub mod details;
pub mod drivers;
pub mod hosted_services;
#[cfg(target_os = "windows")]
mod influence_report;
pub mod influences;
pub mod inspector;
pub mod modules;
pub mod performance;
pub mod process_io;
pub mod processes;
pub mod services;
pub mod startup;
pub mod threads;
pub mod users;
pub mod value_columns;
