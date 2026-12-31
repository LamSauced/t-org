//! Calendar sync connectors (protocol clients; no storage).

// Lets test helpers refer to `torg_sync::...` whether compiled in this crate or
// included into an integration test.
extern crate self as torg_sync;

pub mod caldav;
pub mod google;
pub mod graph;
#[cfg(feature = "test-support")]
pub mod mock_google;
#[cfg(feature = "test-support")]
pub mod mock_microsoft;
pub mod oauth;
#[cfg(feature = "test-support")]
pub mod radicale;
pub mod xml;
