//! Wi-Fi Display (Miracast) sink protocol logic. Pure code, no OS calls.

#![forbid(unsafe_code)]

pub mod connection;
pub mod negotiate;
pub mod params;
pub mod rtsp;
pub mod session;
pub mod spec;
