//! The `rack` commands, one module per group; `main.rs` parses the command line and dispatches here.

pub(crate) mod agents;
pub(crate) mod attachments;
pub(crate) mod binary;
pub(crate) mod delivery;
pub(crate) mod inbox;
pub(crate) mod install;
pub(crate) mod jobs;
pub(crate) mod links;
pub(crate) mod local;
pub(crate) mod send;
