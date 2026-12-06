pub mod phone_remote;
pub mod speech_model;
pub mod tv_pairing;
pub mod tv_remote;
pub mod tv_remote_handoff;
pub mod tv_remote_tls;

pub const WEB: &str = include_str!("../../src/remote/web.html");
pub const JS: &str = include_str!("../../src/remote/web.js");
pub const CSS: &str = include_str!("../../src/remote/web.css");

#[cfg(test)]
mod tv_pairing_tests;
#[cfg(test)]
mod tv_remote_tests;
