//! Formats and the network, shared by the client and the mailbox: see docs/specification.md, §7.
//! There is nothing here that can decrypt a conversation: that lives in msgr-core.

pub mod crypto;
mod error;
pub mod hpke;
pub mod link;
#[cfg(any(test, feature = "testnet"))]
pub mod local;
pub mod mailbox;
pub mod net;
pub mod pass;
mod sockets;
pub mod store;
pub mod text;
pub mod tor;
pub mod web;
pub mod wire;

pub use error::{Error, Result};
