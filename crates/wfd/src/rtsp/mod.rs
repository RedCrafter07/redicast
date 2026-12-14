//! RTSP as a Wi-Fi Display sink uses it: the parser for the source's messages
//! and the writer for the sink's replies.

pub mod framer;
pub mod message;
pub mod method;
pub mod parse;

pub use framer::Framer;
pub use message::{Headers, Message, MessageError, Request, Response, SessionId, Uri, WriteError};
pub use method::{InvalidToken, Method, MethodToken, UnknownMethod};
pub use parse::{ParseError, Parsed, parse};

// Limits on wire data. The writer and the parser both check against these, so
// nothing is allocated before its size is known to be within bounds.

/// Longest line, without its CRLF.
pub const MAX_LINE: usize = 1024;
/// Longest start line and headers, including the blank line that ends them.
pub const MAX_HEAD: usize = 8 * 1024;
/// Most headers in one message, besides CSeq and Content-Length (the writer adds
/// those two itself).
pub const MAX_HEADERS: usize = 32;
/// Longest body.
pub const MAX_BODY: usize = 16 * 1024;
/// Longest whole message: head plus body.
pub const MAX_MESSAGE: usize = MAX_HEAD + MAX_BODY;
/// Stray CRLF pairs a peer may send between two messages. RFC 2326 §4 takes the
/// robustness rule of RFC 7230 §3.5, which lets a recipient skip empty lines
/// before a request line. More than this is an error.
pub const MAX_STRAY_PAIRS: usize = 4;
/// Longest request URI.
pub const MAX_URI: usize = 256;
/// Most WFD parameters in one GET_PARAMETER or SET_PARAMETER body.
pub const MAX_PARAMS: usize = 64;
/// Longest `Session` id.
pub const MAX_SESSION_ID: usize = 64;
/// Longest reason phrase.
pub const MAX_REASON: usize = 64;
