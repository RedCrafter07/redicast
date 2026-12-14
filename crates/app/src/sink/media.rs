//! What the sink driver needs from the video pipeline. The driver is generic
//! over this trait so its tests run without GStreamer; `redicast_media::Player`
//! is the real one, with the `gstreamer` feature.

/// One receiving pipeline. The driver builds it before the RTSP connection,
/// starts and pauses it from session events, and drops it to release its port.
pub trait Media {
    /// Starts playback.
    fn start(&mut self) -> anyhow::Result<()>;
    /// Pauses playback. The port stays bound.
    fn pause(&mut self) -> anyhow::Result<()>;
    /// Stops playback and releases the port. The driver drops the value next.
    fn stop(&mut self) -> anyhow::Result<()>;
    /// The first error the pipeline reported since the last call, if any.
    fn poll_error(&self) -> Option<String>;
    /// Frames the sink has rendered so far.
    fn frames_rendered(&self) -> u64;
    /// Packets the jitter buffer has given up on.
    fn packets_lost(&self) -> u64;
}

#[cfg(feature = "gstreamer")]
impl Media for redicast_media::Player {
    fn start(&mut self) -> anyhow::Result<()> {
        Ok(redicast_media::Player::start(self)?)
    }

    fn pause(&mut self) -> anyhow::Result<()> {
        Ok(redicast_media::Player::pause(self)?)
    }

    fn stop(&mut self) -> anyhow::Result<()> {
        Ok(redicast_media::Player::stop(self)?)
    }

    fn poll_error(&self) -> Option<String> {
        redicast_media::Player::poll_error(self)
    }

    fn frames_rendered(&self) -> u64 {
        redicast_media::Player::frames_rendered(self)
    }

    fn packets_lost(&self) -> u64 {
        redicast_media::Player::packets_lost(self)
    }
}
