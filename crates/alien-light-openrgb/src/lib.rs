//! A small client that lists the devices OpenRGB has found, and sets their colours.
//!
//! It speaks version 6 of OpenRGB's network protocol, which OpenRGB 1.0 and later speak. It can
//! send seven messages. Four only read, or say who's asking: the protocol version, the device list,
//! one device's details, and the name `Alien Light`. Two change a device: one chooses its mode for
//! a colour on each LED, and the other sets the colours. The last asks OpenRGB to detect its devices
//! again, which can reset them. It connects to this computer and nowhere else.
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

use std::{
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use connection::Connection;
pub use device::{Device, Zone};
pub use error::{Error, ErrorKind};

/// A connection to the OpenRGB on this computer.
///
/// Each change waits until 200 ms after OpenRGB answered the last one to the same device,
/// whoever asks for it, and that holds across [`Client::devices`] and [`Client::reconnect`]. Once
/// OpenRGB says its list of devices changed, no change is sent until [`Client::devices`] has read
/// the list again. While nothing changes, call [`Client::wait`] instead of sleeping.
pub struct Client(Connection);

impl Client {
    /// Connects to OpenRGB at `port`, and changes nothing.
    ///
    /// `timeout` limits how long it waits to connect, and then for each reply. A whole listing
    /// takes at most about 10 times as long.
    ///
    /// # Errors
    ///
    /// Returns an error if OpenRGB isn't running at `port`, is older than 1.0, takes too long,
    /// closes the connection, or sends something that breaks its protocol. [`Error::kind`] says
    /// which.
    pub fn connect(port: u16, timeout: Duration) -> Result<Self, Error> {
        Connection::open(port, timeout, timeout, None).map(Self)
    }

    /// Closes the connection and opens a new one at the same port, whatever state the old one is in.
    /// Read the devices again after it, because a new OpenRGB can give an old ID to another device.
    ///
    /// `connecting` limits how long it waits to connect. The limit for each reply stays as it was.
    ///
    /// # Errors
    ///
    /// Returns an error for the same reasons as [`Client::connect`]. Until a later call works,
    /// everything else fails with [`ErrorKind::Disconnected`].
    pub fn reconnect(&mut self, connecting: Duration) -> Result<(), Error> {
        self.0.reopen(connecting)
    }

    /// Sets the limit for each reply from now on. Setting `stop` to true from another thread ends
    /// a wait early, as [`ErrorKind::Timeout`].
    pub fn set_timeout(&mut self, timeout: Duration, stop: Option<Arc<AtomicBool>>) {
        self.0.set_timeout(timeout, stop);
    }

    /// Lists the devices that OpenRGB has found, in the order it gives them. A device that's
    /// removed while the list is read is left out.
    ///
    /// # Errors
    ///
    /// Returns an error if OpenRGB takes too long, closes the connection, sends more than 8 MiB,
    /// or sends something that breaks its protocol.
    pub fn devices(&mut self) -> Result<Vec<Device>, Error> {
        self.0.renew();
        let mut devices = Vec::new();
        for id in self.0.device_ids()? {
            if let Some(details) = self.0.device_details(id)? {
                devices.push(Device::read(id, &details)?);
            }
        }
        Ok(devices)
    }

    /// Puts a device in the mode that OpenRGB picks for a colour on each LED. Check
    /// [`Device::takes_led_colours`] first.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::ListChanged`], and sends nothing, if OpenRGB's list of devices has
    /// changed since [`Client::devices`] read it. Otherwise, returns an error if OpenRGB refuses or
    /// loses the change, takes too long, closes the connection, or sends something that breaks its
    /// protocol.
    pub fn choose_led_mode(&mut self, device: &Device) -> Result<(), Error> {
        self.0.choose_led_mode(device.id)
    }

    /// Sets every LED on a device to one colour, given as red, green, and blue. Choose its mode
    /// with [`Client::choose_led_mode`] first.
    ///
    /// # Errors
    ///
    /// Returns an error for the same reasons as [`Client::choose_led_mode`].
    pub fn set_colour(&mut self, device: &Device, colour: [u8; 3]) -> Result<(), Error> {
        self.set_led_colours(device, &vec![colour; device.led_count.into()])
    }

    /// Sets each LED on a device to its own colour, given as red, green, and blue in the order of
    /// the device's LEDs. Choose its mode with [`Client::choose_led_mode`] first.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::WrongCount`], and sends nothing, if there isn't one colour for each LED.
    /// Otherwise, returns an error for the same reasons as [`Client::choose_led_mode`].
    pub fn set_led_colours(&mut self, device: &Device, colours: &[[u8; 3]]) -> Result<(), Error> {
        if colours.len() != usize::from(device.led_count) {
            return Err(error::Repr::WrongCount {
                leds: device.led_count,
                colours: colours.len(),
            }
            .into());
        }
        self.0.set_colours(device.id, colours)
    }

    /// Asks OpenRGB to detect its devices again, as Rescan Devices does in its window. This waits
    /// until 200 ms after the last change to any device, but not for OpenRGB's answer. If `stop` is
    /// true by then, it sends nothing, which isn't an error.
    ///
    /// If this doesn't move [`Client::last_change`], nothing was sent, whatever it returns. Once
    /// it's sent, no change is until [`Client::devices`] has read the list again, even if OpenRGB
    /// refuses. The list changes many times while OpenRGB detects devices, so give it time to
    /// settle with [`Client::wait`] first.
    ///
    /// # Errors
    ///
    /// Returns an error if OpenRGB closes the connection or sends something that breaks its
    /// protocol.
    pub fn rescan(&mut self, stop: &AtomicBool) -> Result<(), Error> {
        self.0.rescan(stop)
    }

    /// Returns when the last change that was sent to any device was answered, or failed, or when
    /// the last rescan was sent. A change that fails without moving this was never sent.
    #[must_use]
    pub fn last_change(&self) -> Option<Instant> {
        self.0.last_change()
    }

    /// Waits for at least `time`, and reads what OpenRGB sends in that time.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::ListChanged`] once for each time it notices that OpenRGB's list of
    /// devices has changed since [`Client::devices`] read it, so a caller can wait for the list to
    /// settle. Otherwise, returns an error if OpenRGB closes the connection or sends something that
    /// breaks its protocol.
    pub fn wait(&mut self, time: Duration) -> Result<(), Error> {
        self.0.read_for(time)?;
        if self.0.take_list_change() {
            return Err(error::Repr::ListChanged.into());
        }
        Ok(())
    }
}

/// Lists the devices that OpenRGB has found on this computer, then disconnects.
///
/// # Errors
///
/// Returns an error for the same reasons as [`Client::connect`] and [`Client::devices`].
pub fn devices(port: u16, timeout: Duration) -> Result<Vec<Device>, Error> {
    Client::connect(port, timeout)?.devices()
}
