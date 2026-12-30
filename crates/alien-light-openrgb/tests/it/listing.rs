//! What the client reads when OpenRGB behaves.

use alien_light_openrgb::{Device, devices};
use alien_light_openrgb_fake::{
    self as fake, FakeServer, Fault, describe, message, sample_devices,
};

use crate::PATIENT;

fn list(known: Vec<fake::Device>, fault: Fault) -> Vec<Device> {
    let server = FakeServer::start(known, fault);
    devices(server.port(), PATIENT).unwrap()
}

#[test]
fn reads_each_device_with_its_modes_and_zones() {
    let found = list(sample_devices(), Fault::None);
    let [hub, lamp] = found.as_slice() else {
        panic!("expected two devices: {found:?}");
    };

    assert_eq!(hub.id, 7);
    assert_eq!(hub.name, "Fan Hub");
    assert_eq!(hub.vendor, "Example Fans");
    assert_eq!(hub.description, "A hub for four fans");
    assert_eq!(hub.location, "HID: /dev/hidraw9");
    assert_eq!(hub.modes, ["Direct", "Rainbow", "Off"]);
    assert_eq!(hub.active_mode, Some(1));
    let zones: Vec<_> = hub
        .zones
        .iter()
        .map(|zone| (zone.name.as_str(), zone.led_count))
        .collect();
    assert_eq!(
        zones,
        [("Inner ring", 8), ("Outer ring", 12), ("Spare header", 0)]
    );
    assert_eq!(hub.led_count, 20);

    assert_eq!(lamp.id, 12);
    assert_eq!(lamp.name, "Desk Lamp");
    assert_eq!(lamp.location, "I2C: /dev/i2c-9");
    assert_eq!(lamp.modes, [""; 0]);
    assert_eq!(lamp.zones, []);
    assert_eq!(lamp.led_count, 0);
}

#[test]
fn an_active_mode_that_does_not_exist_is_none() {
    for active_mode in [-1, 3, i32::MAX] {
        let mut known = sample_devices();
        known[0].active_mode = active_mode;
        let found = list(known, Fault::None);
        assert_eq!(found[0].active_mode, None, "{active_mode}");
        assert_eq!(found[1].active_mode, None, "it has no modes");
    }
}

#[test]
fn the_serial_number_and_firmware_version_are_not_kept() {
    let found = format!("{:?}", list(sample_devices(), Fault::None));
    // OpenRGB sends the location straight after them, so a mix-up would show here.
    assert!(found.contains("HID: /dev/hidraw9"), "{found}");
    for hidden in ["SERIAL", "Firmware"] {
        assert!(!found.contains(hidden), "{hidden} is in {found}");
    }
}

#[test]
fn a_map_too_big_for_its_size_field_is_read_past() {
    // 128 by 128 cells take 65,544 bytes, and the size field holds 16 bits.
    let mut known = sample_devices();
    known[0].zones[1].matrix = Some((128, 128));
    assert_eq!(list(known, Fault::None)[0].zones.len(), 3);
}

#[test]
fn no_devices_is_an_empty_list() {
    assert_eq!(list(Vec::new(), Fault::None), []);
}

#[test]
fn an_answer_about_another_device_is_passed_over() {
    let [hub, lamp] = sample_devices().try_into().unwrap();
    let acknowledged = message(7, 10, &[1, 0, 0, 0, 0, 0, 0, 0]);
    let details = [
        message(7, 1, &describe(&hub)),
        message(12, 1, &describe(&lamp)),
    ];
    let answer = [details.concat(), acknowledged].concat();
    let found = list(vec![hub], Fault::Raw(1, answer));
    assert_eq!(found[0].name, "Fan Hub");
}

#[test]
fn a_name_ends_at_its_first_zero_byte() {
    let mut known = sample_devices();
    known[0].name = "Fan\0Hub".to_owned();
    assert_eq!(list(known, Fault::None)[0].name, "Fan");
}

#[test]
fn a_device_that_vanishes_after_the_list_is_left_out() {
    let found = list(sample_devices(), Fault::Vanished(7));
    assert_eq!(
        found.iter().map(|device| device.id).collect::<Vec<_>>(),
        [12]
    );
}
