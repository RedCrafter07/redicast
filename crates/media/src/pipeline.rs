//! The GStreamer pipeline for one H.264 stream in MPEG-TS, carried in RTP over
//! UDP to the port the sink announced (WFD `wfd_client_rtp_ports`, PLAN.md
//! Phase 4, Pi trial).

use std::net::Ipv4Addr;

/// Name of the RTP jitter buffer; the player reads its loss counter.
pub const JITTER_NAME: &str = "jitter";
/// Name of the FPS sink; the player reads its rendered-frame counter.
pub const FPS_NAME: &str = "fps";

/// Builds the `gst-launch` description for a stream received on `bind:port`.
///
/// `udpsrc` takes the address and port the sink announced. `sync=false` and a
/// 40 ms jitter buffer keep latency low.
///
/// `capssetter` relabels Windows' `constrained-high` profile as `high`:
/// `v4l2h264dec` on GStreamer 1.18 refused it (`not-negotiated`). Whether
/// GStreamer 1.26 still refuses it is open (PLAN.md, L1c).
pub fn pipeline_description(bind: Ipv4Addr, port: u16) -> String {
    format!(
        "udpsrc address={bind} port={port} buffer-size=1048576 \
         caps=\"application/x-rtp,media=video,clock-rate=90000,encoding-name=MP2T,payload=33\" \
         ! rtpjitterbuffer name={JITTER_NAME} latency=40 ! rtpmp2tdepay ! tsdemux ! h264parse \
         ! capssetter caps=\"video/x-h264,profile=(string)high\" ! v4l2h264dec \
         ! fpsdisplaysink name={FPS_NAME} video-sink=kmssink text-overlay=false sync=false"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn description_for_the_pi_trial_stream() {
        let got = pipeline_description(Ipv4Addr::new(192, 168, 173, 1), 1028);
        assert_eq!(
            got,
            "udpsrc address=192.168.173.1 port=1028 buffer-size=1048576 \
             caps=\"application/x-rtp,media=video,clock-rate=90000,encoding-name=MP2T,payload=33\" \
             ! rtpjitterbuffer name=jitter latency=40 ! rtpmp2tdepay ! tsdemux ! h264parse \
             ! capssetter caps=\"video/x-h264,profile=(string)high\" ! v4l2h264dec \
             ! fpsdisplaysink name=fps video-sink=kmssink text-overlay=false sync=false"
        );
    }

    #[test]
    fn only_bind_address_and_port_change() {
        let a = pipeline_description(Ipv4Addr::UNSPECIFIED, 65535);
        let b = pipeline_description(Ipv4Addr::new(10, 0, 0, 2), 1028);
        assert!(a.starts_with("udpsrc address=0.0.0.0 port=65535 buffer-size="));
        assert!(b.starts_with("udpsrc address=10.0.0.2 port=1028 buffer-size="));
        assert_eq!(
            a.replacen("0.0.0.0 port=65535", "ADDR", 1),
            b.replacen("10.0.0.2 port=1028", "ADDR", 1)
        );
    }
}
