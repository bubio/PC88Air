//! MCP transport and tool contracts for PC88Air sessions.

mod catalog;
mod debugging;
mod handler;
#[cfg(feature = "loopback")]
pub mod http;
pub mod stdio;
mod tools;

pub use handler::{Handler, SUPPORTED_VERSIONS};
