//! Standalone script debugger (ARCHITECTURE 6.6, docs/debugger-parity.md): speaks the game's
//! script-debugger wire protocol and exposes it over DAP and a terminal REPL.
//!
//! Behaviour mirrors Mojang's minecraft-debugger adapter (MIT), reimplemented: `wire` (framing),
//! `protocol` (messages), `session` (connection, handshake, requests), `breakpoints`, `dap`
//! (DAP server), `repl` (terminal front end), `config` (attach configuration).

pub mod breakpoints;
pub mod clock;
pub mod config;
pub mod dap;
pub mod diagnostics;
#[cfg(any(test, feature = "mock"))]
pub mod mock;
pub mod profiler;
pub mod protocol;
pub mod reload;
pub mod repl;
pub mod replay;
pub mod session;
pub mod sourcemap;
pub mod stats;
pub mod wire;
