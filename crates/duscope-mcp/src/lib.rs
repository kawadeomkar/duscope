//! The stdio JSON-RPC layer and tool registry behind `duscope mcp`.
//!
//! This crate is an implementation detail of the `duscope` binary and promises
//! no API stability at any version.

#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod discover;
pub mod jsonrpc;
mod legacy;
pub mod progress;
pub mod roots;
pub mod server;
pub mod tools;
pub mod transport;
pub mod worker;
