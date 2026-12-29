//! Runs the client against a fake OpenRGB server.

mod changing;
mod failures;
mod listing;

use std::time::Duration;

/// Long enough that a busy machine doesn't reach it.
const PATIENT: Duration = Duration::from_secs(10);
