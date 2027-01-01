//! What the client sends to change a device, and what it notices while it waits.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use alien_light_openrgb::{Client, Device, ErrorKind};
use alien_light_openrgb_fake::{self as fake, FakeServer, Fault, message, sample_devices};

use crate::PATIENT;

const GAP: Duration = Duration::from_millis(200);
const RED: [u8; 3] = [255, 1, 2];
const BLUE: [u8; 3] = [3, 4, 255];

fn connect(server: &FakeServer) -> (Client, Vec<Device>) {
    let mut client = Client::connect(server.port(), PATIENT).unwrap();
    let devices = client.devices().unwrap();
    (client, devices)
}

/// Reads one device that has these modes, each with what it colours.
fn takes_led_colours(modes: &[(&str, u32)]) -> bool {
    let known = fake::Device {
        modes: modes.iter().map(|(name, _)| name.to_string()).collect(),
        colour_modes: modes.iter().map(|(_, colours)| *colours).collect(),
        ..fake::Device::default()
    };
    let server = FakeServer::start(vec![known], Fault::None);
    connect(&server).1[0].takes_led_colours
}

#[test]
fn only_the_mode_openrgb_would_pick_counts() {
    for modes in [
        &[("Direct", 1)][..],
        &[("Custom", 1)],
        &[("Rainbow", 0), ("Static", 1), ("Direct", 1)],
        // OpenRGB passes over a Direct mode that takes no colours.
        &[("Direct", 0), ("Custom", 1)],
        &[("Direct", 3), ("Direct", 1), ("Custom", 2)],
    ] {
        assert!(takes_led_colours(modes), "{modes:?}");
    }
    for modes in [
        &[][..],
        &[("Static", 1)],
        &[("Rainbow", 1)],
        &[("direct", 1), ("Direct ", 1)],
        &[("Direct", 0)],
        &[("Direct", 2)],
        // OpenRGB picks the first, though the next is per LED.
        &[("Direct", 2), ("Direct", 1)],
        &[("Custom", 1), ("Direct", 2)],
        &[("Direct", 0), ("Custom", 2), ("Static", 1)],
    ] {
        assert!(!takes_led_colours(modes), "{modes:?}");
    }
}

#[test]
fn changes_to_one_device_are_never_too_close() {
    let mut known = sample_devices();
    known[1] = fake::Device {
        id: 9,
        ..known[0].clone()
    };
    let server = FakeServer::start(known, Fault::None);
    let (mut client, devices) = connect(&server);
    let started = Instant::now();
    for device in &devices {
        client.choose_led_mode(device).unwrap();
    }
    // Nothing here waits, so the client has to.
    for colour in [RED, BLUE, RED] {
        for device in &devices {
            client.set_colour(device, colour).unwrap();
        }
    }
    // Each device waits for itself alone, so two take no longer than one.
    assert!(started.elapsed() < GAP * 5, "{:?}", started.elapsed());

    let changes = server.changes();
    for id in [7, 9] {
        let own: Vec<_> = changes.iter().filter(|each| each.device == id).collect();
        let colours: Vec<_> = own.iter().map(|change| change.colour()).collect();
        assert_eq!(colours, [None, Some(RED), Some(BLUE), Some(RED)]);
        for pair in own.windows(2) {
            let gap = pair[1].at - pair[0].at;
            assert!(gap >= GAP, "{gap:?}");
        }
    }
}

#[test]
fn every_led_of_a_big_device_gets_the_colour() {
    // A hub with a full set of fans has 320, and the protocol can count no more than the last.
    for leds in [320, u16::MAX] {
        let mut known = sample_devices();
        known[0].leds = leds;
        let server = FakeServer::start(known, Fault::None);
        let (mut client, devices) = connect(&server);
        client.choose_led_mode(&devices[0]).unwrap();
        client.set_colour(&devices[0], RED).unwrap();
        let changes = server.changes();
        let got: Vec<_> = changes
            .iter()
            .map(|each| (each.colour(), each.colours.as_ref().map(Vec::len)))
            .collect();
        assert_eq!(got, [(None, None), (Some(RED), Some(leds.into()))]);
    }
}

#[test]
fn each_led_gets_its_own_colour() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let (mut client, devices) = connect(&server);
    client.choose_led_mode(&devices[0]).unwrap();
    let colours: Vec<_> = (0..20).map(|led| [led, 100 + led, 200 + led]).collect();
    client.set_led_colours(&devices[0], &colours).unwrap();
    assert_eq!(server.changes()[1].colours, Some(colours));
}

#[test]
fn a_wrong_number_of_colours_sends_nothing() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let (mut client, devices) = connect(&server);
    client.choose_led_mode(&devices[0]).unwrap();
    for count in [0, 19, 21, usize::from(u16::MAX) + 21] {
        let result = client.set_led_colours(&devices[0], &vec![RED; count]);
        let error = result.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::WrongCount);
        let text = format!("the device has 20 LEDs, but {count} colours were given");
        assert_eq!(error.to_string(), text);
    }
    assert_eq!(server.changes().len(), 1);
}

#[test]
fn a_status_other_than_success_is_an_error() {
    for (status, kind, text) in [
        (4, ErrorKind::DeviceGone, "the device is gone from OpenRGB"),
        (
            5,
            ErrorKind::Refused,
            "OpenRGB refused a change, with status 5",
        ),
        (
            1,
            ErrorKind::Refused,
            "OpenRGB refused a change, with status 1",
        ),
    ] {
        for refused in [1100, 1050] {
            let server = FakeServer::start(
                sample_devices(),
                Fault::Refused {
                    device: 7,
                    kind: refused,
                    status,
                },
            );
            let (mut client, devices) = connect(&server);
            let result = client.choose_led_mode(&devices[0]);
            let result = result.and_then(|()| client.set_colour(&devices[0], RED));
            let error = result.unwrap_err();
            assert_eq!((error.kind(), error.to_string()), (kind, text.to_owned()));
        }
    }
}

#[test]
fn waiting_notices_a_changed_list_once() {
    // The fake server says the list changed before each list too, and that isn't news.
    let server = FakeServer::start(sample_devices(), Fault::None);
    let (mut client, _) = connect(&server);
    client.wait(Duration::from_millis(100)).unwrap();

    server.set_devices(sample_devices());
    let error = client.wait(Duration::from_millis(100)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ListChanged);
    assert_eq!(error.to_string(), "OpenRGB's list of devices changed");
    client.wait(Duration::from_millis(100)).unwrap();
}

#[test]
fn nothing_is_sent_once_the_list_changes_until_it_is_read_again() {
    // The news comes with the answer to the hub's mode. So the hub's colour finds it during the
    // gap, and the other device's mode, which has no gap to wait out, finds it too.
    let mut known = sample_devices();
    known[1] = fake::Device {
        id: 9,
        ..known[0].clone()
    };
    let changed = Fault::Unasked(1100, message(0, 100, &[]));
    for other_first in [false, true] {
        let server = FakeServer::start(known.clone(), changed.clone());
        let (mut client, devices) = connect(&server);
        client.choose_led_mode(&devices[0]).unwrap();
        for step in 0..3 {
            let result = if other_first == (step == 0) {
                client.choose_led_mode(&devices[1])
            } else {
                client.set_colour(&devices[0], RED)
            };
            assert_eq!(result.unwrap_err().kind(), ErrorKind::ListChanged);
        }
        // Being told about it doesn't make the old list good again.
        client.wait(Duration::ZERO).unwrap_err();
        client.set_colour(&devices[0], RED).unwrap_err();
        assert_eq!(server.changes().len(), 1);

        let devices = client.devices().unwrap();
        client.set_colour(&devices[0], RED).unwrap();
        assert_eq!(server.changes().len(), 2);
    }
}

#[test]
fn the_gap_holds_across_a_new_list_and_a_new_connection() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let (mut client, devices) = connect(&server);
    client.choose_led_mode(&devices[0]).unwrap();
    // After a restart, the same device has another ID.
    let mut known = sample_devices();
    known[0].id = 8;
    server.go_away();
    server.come_back(known);
    client.reconnect(PATIENT).unwrap();
    let error = client.choose_led_mode(&devices[0]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ListChanged);
    let devices = client.devices().unwrap();
    client.choose_led_mode(&devices[0]).unwrap();

    server.set_devices(sample_devices());
    let devices = client.devices().unwrap();
    client.choose_led_mode(&devices[0]).unwrap();

    let changes = server.changes();
    let ids: Vec<_> = changes.iter().map(|change| change.device).collect();
    assert_eq!(ids, [7, 8, 7]);
    for pair in changes.windows(2) {
        let gap = pair[1].at - pair[0].at;
        assert!(gap >= GAP, "{gap:?}");
    }
}

#[test]
fn the_gap_starts_when_a_slow_openrgb_answers() {
    let slow = Duration::from_millis(100);
    let server = FakeServer::start(sample_devices(), Fault::Slow(slow));
    let (mut client, devices) = connect(&server);
    client.choose_led_mode(&devices[0]).unwrap();
    client.set_colour(&devices[0], RED).unwrap();
    // Each change is noted as it arrives, before the wait for its answer.
    let changes = server.changes();
    let gap = changes[1].at - changes[0].at;
    assert!(gap >= GAP + slow, "{gap:?}");
}

#[test]
fn the_gap_holds_on_both_sides_of_a_rescan() {
    // The IDs may be old after a rescan, even if OpenRGB never does it.
    for fault in [Fault::None, Fault::Ignored(140)] {
        let server = FakeServer::start(sample_devices(), fault);
        let (mut client, devices) = connect(&server);
        client.choose_led_mode(&devices[0]).unwrap();
        client.rescan(&AtomicBool::new(false)).unwrap();
        let error = client.set_colour(&devices[0], RED).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ListChanged);
        // The answer to the rescan comes before the list, and isn't taken for the list's.
        let devices = client.devices().unwrap();
        client.choose_led_mode(&devices[0]).unwrap();

        let (changes, rescans) = (server.changes(), server.rescans());
        assert_eq!((changes.len(), rescans.len()), (2, 1));
        for gap in [rescans[0] - changes[0].at, changes[1].at - rescans[0]] {
            assert!(gap >= GAP, "{gap:?}");
        }
    }
}

#[test]
fn a_rescan_stopped_during_the_gap_is_never_sent() {
    // It would do nothing about a rescan but note it, so only that note could give one away.
    let server = FakeServer::start(sample_devices(), Fault::Ignored(140));
    let (mut client, devices) = connect(&server);
    client.choose_led_mode(&devices[0]).unwrap();
    let (before, stop) = (client.last_change(), AtomicBool::new(false));
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(GAP / 10);
            stop.store(true, Ordering::SeqCst);
        });
        client.rescan(&stop).unwrap();
    });
    assert_eq!(client.last_change(), before);
    // The list is still good, and the server deals with this after anything sent before it.
    client.set_colour(&devices[0], RED).unwrap();
    assert!(server.rescans().is_empty(), "{:?}", server.rescans());
}

#[test]
fn a_change_after_a_long_quiet_time_gets_its_whole_time_limit() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let (mut client, devices) = connect(&server);
    // A whole listing has 10 times the limit for a reply, and that mustn't run out in between.
    client.set_timeout(GAP, None);
    client.wait(GAP * 11).unwrap();
    // Without an answer, a slow PC can't fail this, because it can only take longer.
    server.set_fault(Fault::Silent(1100));
    let started = Instant::now();
    let changed = client.choose_led_mode(&devices[0]);
    let took = started.elapsed();
    assert_eq!(changed.unwrap_err().kind(), ErrorKind::Timeout);
    assert!(took >= GAP, "{took:?}");
}

#[test]
fn a_change_lost_to_a_changed_list_says_so() {
    // OpenRGB drops the changes it hasn't dealt with when the list changes.
    let server = FakeServer::start(sample_devices(), Fault::Dropped(1050));
    let mut client = Client::connect(server.port(), Duration::from_millis(300)).unwrap();
    let devices = client.devices().unwrap();
    client.choose_led_mode(&devices[0]).unwrap();
    let error = client.set_colour(&devices[0], RED).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ListChanged);
}

#[test]
fn waiting_notices_a_closed_connection() {
    let acknowledged = message(7, 10, &[1100_u32.to_le_bytes(), [0; 4]].concat());
    let server = FakeServer::start(sample_devices(), Fault::Raw(1100, acknowledged));
    let (mut client, devices) = connect(&server);
    client.choose_led_mode(&devices[0]).unwrap();
    let error = client.wait(PATIENT).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Disconnected);
}

#[test]
fn unasked_messages_can_add_up_to_any_size() {
    let news = message(7, 1150, &vec![0; 3 * 1024 * 1024]).repeat(3);
    let server = FakeServer::start(sample_devices(), Fault::Unasked(1100, news));
    let (mut client, devices) = connect(&server);
    client.choose_led_mode(&devices[0]).unwrap();
    // The first wait can end before all 9 MiB have arrived. The next change reads the rest.
    client.wait(Duration::from_millis(100)).unwrap();
    client.set_colour(&devices[0], RED).unwrap();

    // One that's too big on its own is still an error, going by the size it claims.
    let mut claim = message(7, 1150, &[]);
    claim[12..].copy_from_slice(&(8 * 1024 * 1024_u32 + 1).to_le_bytes());
    let server = FakeServer::start(sample_devices(), Fault::Unasked(1100, claim));
    let (mut client, devices) = connect(&server);
    client.choose_led_mode(&devices[0]).unwrap();
    let error = client.wait(PATIENT).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Damaged);
}
