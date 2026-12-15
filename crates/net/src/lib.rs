//! Network helpers of the host: Tailscale access and status, direct (LAN / VPN) mode,
//! the desktop peer list, Wake-on-LAN and the settings file.
//!
//! Everything is blocking; callers run these functions on their own threads.

#![deny(unsafe_op_in_unsafe_fn)]

pub mod direct_network;
pub mod error;
pub mod ffi;
pub mod http;
pub mod peer_discovery;
pub mod recovery;
pub mod settings;
pub mod support;
pub mod ts_access;
pub mod wake_on_lan;

pub use direct_network::{DirectNetworkConfig, DirectNetworkInterface};
pub use error::{decode_object, AccessError, Error, PlatformError, RECONNECTING_MESSAGE};
pub use http::{CurlClient, HttpClient, HttpRequest, HttpResponse};
pub use peer_discovery::{DesktopPeer, ReverseControlActive, SERVICE_ID};
pub use recovery::{CancelToken, Cancelled, RecoveryTiming, TailnetRecoveryController};
pub use support::insertion_sorted;
pub use ts_access::{Link, Node, TsAccess, ValidatedStatus};
pub use wake_on_lan::{CachedPeerWol, LanInterface, WakeContext, WakeResult};
