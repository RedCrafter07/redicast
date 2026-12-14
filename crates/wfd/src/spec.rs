//! Wi-Fi Display Technical Specification v2.1; values marked [verify] come from
//! miraclecast and must be confirmed against a real capture.
//!
//! Only names and values live here. The code that uses them cites the M
//! message (M1 to M16) it belongs to.

/// Default RTSP control port. The source listens on it and the sink connects.
pub const RTSP_PORT: u16 = 7236;

/// Value of the `Require:` header that a WFD peer sends.
pub const REQUIRE_TOKEN: &str = "org.wfa.wfd1.0";

// WFD parameter names, as used in GET_PARAMETER and SET_PARAMETER bodies.

pub const WFD_VIDEO_FORMATS: &str = "wfd_video_formats";
pub const WFD_AUDIO_CODECS: &str = "wfd_audio_codecs";
pub const WFD_CLIENT_RTP_PORTS: &str = "wfd_client_rtp_ports";
/// The spec spells this name with an upper-case `URL`.
pub const WFD_PRESENTATION_URL: &str = "wfd_presentation_URL";
pub const WFD_TRIGGER_METHOD: &str = "wfd_trigger_method";
pub const WFD_CONTENT_PROTECTION: &str = "wfd_content_protection";
pub const WFD_UIBC_CAPABILITY: &str = "wfd_uibc_capability";
pub const WFD_IDR_REQUEST_CAPABILITY: &str = "wfd_idr_request_capability";
pub const WFD_IDR_REQUEST: &str = "wfd_idr_request";
pub const WFD_CONNECTOR_TYPE: &str = "wfd_connector_type";
pub const WFD_DISPLAY_EDID: &str = "wfd_display_edid";
pub const WFD_COUPLED_SINK: &str = "wfd_coupled_sink";
pub const WFD_STANDBY_RESUME_CAPABILITY: &str = "wfd_standby_resume_capability";
pub const WFD_3D_VIDEO_FORMATS: &str = "wfd_3d_video_formats";
pub const WFD_I2C: &str = "wfd_i2c";
pub const WFD_ROUTE: &str = "wfd_route";

// Microsoft extension parameters. Source-specific, so every value is [verify].

/// [verify]
pub const MICROSOFT_CURSOR: &str = "microsoft_cursor";
/// [verify]
pub const MICROSOFT_RTCP_CAPABILITY: &str = "microsoft_rtcp_capability";
/// [verify]
pub const MICROSOFT_LATENCY_MANAGEMENT_CAPABILITY: &str = "microsoft_latency_management_capability";
/// [verify]
pub const MICROSOFT_FORMAT_CHANGE_CAPABILITY: &str = "microsoft_format_change_capability";
/// [verify]
pub const MICROSOFT_DIAGNOSTICS_CAPABILITY: &str = "microsoft_diagnostics_capability";
/// [verify]
pub const MICROSOFT_MAX_BITRATE: &str = "microsoft_max_bitrate";

// Intel's vendor extensions, which a Windows source also asks for in M3.
pub const INTEL_FRIENDLY_NAME: &str = "intel_friendly_name";
pub const INTEL_SINK_MANUFACTURER_NAME: &str = "intel_sink_manufacturer_name";
pub const INTEL_SINK_MODEL_NAME: &str = "intel_sink_model_name";
pub const INTEL_SINK_VERSION: &str = "intel_sink_version";
/// Matched against the lower-cased name; on the wire it ends in `URL`.
pub const INTEL_SINK_DEVICE_URL: &str = "intel_sink_device_url";

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn parameter_names_are_unique_and_well_formed() {
        let names = [
            WFD_VIDEO_FORMATS,
            WFD_AUDIO_CODECS,
            WFD_CLIENT_RTP_PORTS,
            WFD_PRESENTATION_URL,
            WFD_TRIGGER_METHOD,
            WFD_CONTENT_PROTECTION,
            WFD_UIBC_CAPABILITY,
            WFD_IDR_REQUEST_CAPABILITY,
            WFD_IDR_REQUEST,
            WFD_CONNECTOR_TYPE,
            WFD_DISPLAY_EDID,
            WFD_COUPLED_SINK,
            WFD_STANDBY_RESUME_CAPABILITY,
            WFD_3D_VIDEO_FORMATS,
            WFD_I2C,
            WFD_ROUTE,
            MICROSOFT_CURSOR,
            MICROSOFT_RTCP_CAPABILITY,
            MICROSOFT_LATENCY_MANAGEMENT_CAPABILITY,
            MICROSOFT_FORMAT_CHANGE_CAPABILITY,
            MICROSOFT_DIAGNOSTICS_CAPABILITY,
            MICROSOFT_MAX_BITRATE,
        ];

        let mut seen = HashSet::new();
        for name in names {
            assert!(!name.is_empty());
            // Only the spec's own spelling of wfd_presentation_URL may have an upper-case letter.
            assert!(
                name == WFD_PRESENTATION_URL || !name.bytes().any(|b| b.is_ascii_uppercase()),
                "{name}"
            );
            assert!(seen.insert(name), "duplicate name {name}");
        }
    }
}
