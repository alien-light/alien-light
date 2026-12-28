//! Runs the client against a stand-in OpenRGB server.

mod failures;
mod listing;

use std::time::Duration;

/// Long enough that a busy machine doesn't reach it.
const PATIENT: Duration = Duration::from_secs(10);
