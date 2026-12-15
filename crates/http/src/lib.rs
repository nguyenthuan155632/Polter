//! Purpose-built HTTP/1.1 server for the host's web viewer and API.
//!
//! Plain HTTP over `std::net`, one thread per connection. Requests are parsed strictly
//! (RFC 9112 subset: `HTTP/1.1` only, one Host, Content-Length xor chunked), bodies are
//! pulled by the handler as a stream, responses carry `content-length` and keep the
//! connection alive unless the body was left unread, failed, or the client asked to close.
//! File bodies are streamed in 64 KiB pieces through the shared [`TransferPacer`].
#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

mod connection;
pub mod pacer;
pub mod parse;
mod response;
mod router;
mod server;

pub use connection::{
    BodyError, Handler, Request, FILE_CHUNK_BYTES, LINGER_MAX_DRAIN, LINGER_TIMEOUT,
    MAX_CHUNK_LINE_BYTES, MAX_HEADER_BYTES, MAX_TRAILER_BYTES, RECEIVE_BYTES,
};
pub use pacer::TransferPacer;
pub use response::{format_header, push_json_string, reason_phrase, FileBody, Response};
pub use router::Router;
pub use server::{Server, ServerError, DEFAULT_TIMEOUT};
