//! The Crewwire HTTP client as a library, so `crewwire-mcp` reuses it instead of
//! keeping a second copy; the `crew` binary is built on the same module.

pub mod ask;
pub mod client;
pub mod config;
pub mod guide;
pub mod history;
pub mod layout;
pub mod legacy;
pub mod migrate;
pub mod needs;
pub mod out;
pub mod platform;
pub mod policy;
pub mod receipts;
pub mod release;
pub mod renamed;
pub mod root;
pub mod tar;
pub mod text;
pub mod upload;
