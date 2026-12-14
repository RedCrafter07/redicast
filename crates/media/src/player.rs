//! Runs the pipeline from `pipeline_description` with GStreamer. Building it
//! needs the GStreamer development libraries; running it needs the plugins
//! named in the pipeline (`v4l2h264dec` and `kmssink` on the Pi).

use std::net::Ipv4Addr;

use gst::prelude::*;
use gstreamer as gst;

use crate::pipeline::{FPS_NAME, JITTER_NAME, pipeline_description};

/// Errors from building or driving the pipeline. Never carries stream data.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("GStreamer could not be initialised")]
    Init(#[source] gst::glib::Error),
    #[error("the pipeline description did not parse")]
    Parse(#[source] gst::glib::Error),
    #[error("the pipeline description did not make a pipeline")]
    NotAPipeline,
    #[error("pipeline element `{0}` is missing")]
    MissingElement(&'static str),
    #[error("pipeline element property `{0}` cannot be read")]
    Property(&'static str),
    /// Carries the first bus error's text and debug string, which name the
    /// element that failed.
    #[error("the pipeline did not change state: {0}")]
    StateChange(String),
}

/// Sets `pipeline` to `state`. On failure, the first ERROR on the bus says why:
/// GStreamer posts it before the call returns. Its text and debug string name
/// the element. Neither holds stream data.
fn change_state(pipeline: &gst::Pipeline, state: gst::State) -> Result<(), Error> {
    pipeline.set_state(state).map(|_| ()).map_err(|err| {
        let bus_error = pipeline
            .bus()
            .and_then(|bus| bus.pop_filtered(&[gst::MessageType::Error]))
            .and_then(|message| match message.view() {
                gst::MessageView::Error(error) => Some(match error.debug() {
                    Some(debug) => format!("{} ({debug})", error.error()),
                    None => error.error().to_string(),
                }),
                _ => None,
            });
        Error::StateChange(bus_error.unwrap_or_else(|| err.to_string()))
    })
}

/// One receiving pipeline. Dropping it sets the pipeline to NULL.
pub struct Player {
    pipeline: gst::Pipeline,
    fps: gst::Element,
    jitter: gst::Element,
}

impl Player {
    /// Builds the pipeline and sets it to READY. `udpsrc` binds its port in
    /// that step: a probe on GStreamer 1.26.2 (the Pi's Trixie version) showed
    /// the port taken after READY, and READY failing when it was already held.
    /// Nothing plays until [`Player::start`].
    pub fn new(bind: Ipv4Addr, port: u16) -> Result<Self, Error> {
        gst::init().map_err(Error::Init)?;
        let element =
            gst::parse::launch(&pipeline_description(bind, port)).map_err(Error::Parse)?;
        let pipeline = element
            .downcast::<gst::Pipeline>()
            .map_err(|_| Error::NotAPipeline)?;
        let fps = pipeline
            .by_name(FPS_NAME)
            .ok_or(Error::MissingElement(FPS_NAME))?;
        let jitter = pipeline
            .by_name(JITTER_NAME)
            .ok_or(Error::MissingElement(JITTER_NAME))?;
        // Check the counters now, so the getters below cannot fail later.
        frames(&fps).ok_or(Error::Property("frames-rendered"))?;
        lost_packets(&jitter).ok_or(Error::Property("stats.num-lost"))?;

        let player = Self {
            pipeline,
            fps,
            jitter,
        };
        // If this fails, `player` is dropped after the bus was read, and sets the
        // pipeline to NULL.
        change_state(&player.pipeline, gst::State::Ready)?;
        Ok(player)
    }

    /// Starts playback (PLAYING).
    pub fn start(&self) -> Result<(), Error> {
        self.set_state(gst::State::Playing)
    }

    /// Pauses playback (PAUSED). The UDP port stays bound.
    pub fn pause(&self) -> Result<(), Error> {
        self.set_state(gst::State::Paused)
    }

    /// Stops playback (NULL). The UDP port is released.
    pub fn stop(&self) -> Result<(), Error> {
        self.set_state(gst::State::Null)
    }

    /// Returns the first error on the bus without blocking. Messages before
    /// it are discarded; the rest wait for the next call, so call this often.
    pub fn poll_error(&self) -> Option<String> {
        let bus = self.pipeline.bus()?;
        while let Some(message) = bus.pop() {
            if let gst::MessageView::Error(err) = message.view() {
                return Some(err.error().to_string());
            }
        }
        None
    }

    /// Frames the sink has rendered so far.
    pub fn frames_rendered(&self) -> u64 {
        // Checked in `new`; the fallback is only for a property that vanished.
        frames(&self.fps).unwrap_or(0)
    }

    /// Packets the RTP jitter buffer has given up on.
    pub fn packets_lost(&self) -> u64 {
        // Checked in `new`; the fallback is only for a property that vanished.
        lost_packets(&self.jitter).unwrap_or(0)
    }

    fn set_state(&self, state: gst::State) -> Result<(), Error> {
        change_state(&self.pipeline, state)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Nothing useful to do with a failure while dropping.
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Reads fpsdisplaysink's `frames-rendered`. It is a `guint` (probed), so it
/// is widened to `u64`. `None` if the property is missing or another type.
/// Checks first, because `property_value` panics on a missing name.
fn frames(fps: &gst::Element) -> Option<u64> {
    fps.find_property("frames-rendered")?;
    fps.property_value("frames-rendered")
        .get::<u32>()
        .ok()
        .map(u64::from)
}

/// Reads `num-lost` from the `stats` structure of `rtpjitterbuffer`.
fn lost_packets(jitter: &gst::Element) -> Option<u64> {
    jitter.find_property("stats")?;
    let stats = jitter
        .property_value("stats")
        .get::<gst::Structure>()
        .ok()?;
    stats.get::<u64>("num-lost").ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 192.0.2.1 is TEST-NET-1 and sits on no interface, so `udpsrc` cannot bind
    /// it in READY. The error must name the element, so the log shows which one.
    #[test]
    fn a_failed_state_change_names_the_element_that_failed() {
        gst::init().unwrap();
        let pipeline = gst::parse::launch("udpsrc address=192.0.2.1 port=0 ! fakesink")
            .unwrap()
            .downcast::<gst::Pipeline>()
            .unwrap();

        let err = change_state(&pipeline, gst::State::Ready).expect_err("READY must fail");
        let _ = pipeline.set_state(gst::State::Null);

        let text = err.to_string();
        assert!(
            text.starts_with("the pipeline did not change state: "),
            "{text}"
        );
        assert!(text.contains("udpsrc"), "{text}");
    }
}
