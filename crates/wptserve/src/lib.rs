//! A loopback subset of wptserve ([`server`]) and native replacements for
//! a few of its Python handlers ([`handlers`]). Shared by the testharness
//! runner (`crates/wpt`) and the engine's reftest runner, which cannot
//! depend on the former.

pub mod handlers;
pub mod server;
