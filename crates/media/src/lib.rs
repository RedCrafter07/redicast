//! Video pipeline for received Wi-Fi Display streams. The pipeline text is pure
//! and always compiled; the GStreamer player sits behind the `gstreamer` feature.

#![forbid(unsafe_code)]

mod pipeline;
#[cfg(feature = "gstreamer")]
mod player;

pub use pipeline::{FPS_NAME, JITTER_NAME, pipeline_description};
#[cfg(feature = "gstreamer")]
pub use player::{Error, Player};
