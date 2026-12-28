//! A small client that lists the devices OpenRGB has found.
//!
//! It speaks version 6 of OpenRGB's network protocol, which OpenRGB 1.0 and later speak. It only
//! reads. It can ask for the protocol version, the device list, and one device's details, and it
//! gives the name `Alien Light`. It connects to this computer and nowhere else.
//!
//! Everything OpenRGB sends is untrusted, so each length, count, and index is checked before it's
//! used. The text keeps any control character it came with, so clean it before you print it.
#![warn(
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::mem_forget,
    clippy::panic,
    clippy::unwrap_used
)]

mod connection;
mod device;
mod error;
mod fields;

use std::time::Duration;

use connection::Connection;
pub use device::{Device, Zone};
pub use error::{Error, ErrorKind};

/// Lists the devices that OpenRGB has found on this computer, in the order it gives them.
///
/// `timeout` limits how long it waits to connect, and then for each reply. The whole listing takes
/// at most about 10 times as long. A device that's removed while the list is read is left out.
///
/// # Errors
///
/// Returns an error if OpenRGB isn't running at `port`, is older than 1.0, takes too long, closes
/// the connection, sends more than 8 MiB, or sends something that breaks its protocol.
/// [`Error::kind`] says which.
pub fn devices(port: u16, timeout: Duration) -> Result<Vec<Device>, Error> {
    let mut connection = Connection::open(port, timeout)?;
    let mut devices = Vec::new();
    for id in connection.device_ids()? {
        if let Some(details) = connection.device_details(id)? {
            devices.push(Device::read(id, &details)?);
        }
    }
    Ok(devices)
}
