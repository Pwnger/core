//! The client core: identity, invitations, handshake, ratchet. The specification is docs/specification.md.
//! There has been no external audit.

// The nested networking futures go deeper than the usual limit: a future compiler will treat this as an error.
#![recursion_limit = "256"]

pub mod attachments;
pub mod audience;
pub mod backup;
pub mod blocked;
pub mod cards;
pub mod channels;
pub mod client;
pub mod content;
pub mod db;
pub mod echoes;
pub mod envelope;
mod errand;
pub mod fading;
pub mod files;
pub mod groups;
pub mod handshake;
pub mod identity;
mod inbox;
pub mod invite;
mod keyring;
pub mod lan;
pub mod media;
pub mod meeting;
#[cfg(all(test, target_os = "linux"))]
mod memory;
pub mod model;
pub mod nearby;
mod network;
pub mod offline;
mod outbox;
mod places;
pub mod ratchet;
pub mod reactions;
mod service;
pub mod sets;
pub mod shelf;
pub mod stickers;
pub mod stories;
pub mod styled;
#[cfg(test)]
mod testkit;
pub mod tongues;

pub use msgr_net as net;
pub use msgr_net::{Error, Result};
