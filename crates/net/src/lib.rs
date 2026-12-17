//! Network helpers of the host: Tailscale access and status, direct (LAN / VPN) mode,
//! the desktop peer list, Wake-on-LAN and the settings file.
//!
//! Everything is blocking; callers run these functions on their own threads.

#![deny(unsafe_op_in_unsafe_fn)]

pub mod desktops;
pub mod direct;
pub mod error;
pub mod ffi;
pub mod http;
pub mod recovery;
pub mod settings;
pub mod support;
pub mod tailnet;
pub mod wol;

pub use desktops::{PeerHost, PeerIsViewing, SERVICE_ID};
pub use direct::{LanAccess, LanEndpoint};
pub use error::{decode_object, Error, PlatformError, TailnetFault, RECONNECTING_MESSAGE};
pub use http::{CurlClient, HttpClient, LoopbackReply, LoopbackRequest};
pub use recovery::{CancelToken, Cancelled, RecoveryTiming, TailnetMender};
pub use support::stable_sorted;
pub use tailnet::{CheckedStatus, Link, Node, TailnetAccess};
pub use wol::{LanSegment, WakeContext, WakeOutcome, WakeRecord};
