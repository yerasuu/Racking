//! The Racking HTTP client as a library, so `racking-mcp` reuses it instead of
//! keeping a second copy; the `rack` binary is built on the same module.

pub mod ask;
pub mod client;
pub mod config;
pub mod guide;
pub mod history;
pub mod layout;
pub mod needs;
pub mod out;
pub mod platform;
pub mod policy;
pub mod receipts;
pub mod release;
pub mod root;
pub mod tar;
pub mod text;
pub mod upload;
