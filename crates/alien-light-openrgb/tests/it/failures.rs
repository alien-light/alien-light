//! What the client says when OpenRGB is missing, old, slow, or sends damaged messages.

use std::{
    error::Error as _,
    io::{self, Write},
    net::{Ipv4Addr, TcpListener},
    thread,
    time::{Duration, Instant},
};

use alien_light_openrgb::{Device, Error, ErrorKind, devices};
use alien_light_openrgb_fake::{
    self as fake, FakeServer, Fault, Zone, describe, message, sample_devices,
};
use proptest::prelude::*;

use crate::PATIENT;

const MIB: u32 = 1024 * 1024;

#[track_caller]
fn check(fault: Fault, expected: ErrorKind) {
    let server = FakeServer::start(sample_devices(), fault.clone());
    let error = devices(server.port(), PATIENT).unwrap_err();
    assert_eq!(error.kind(), expected, "{fault:?}: {error}");
}

/// Reads one device whose details are `details`, whatever they hold.
fn read_details(details: &[u8]) -> Result<Vec<Device>, Error> {
    let acknowledged = message(7, 10, &[1, 0, 0, 0, 0, 0, 0, 0]);
    let answer = [message(7, 1, details), acknowledged].concat();
    let mut known = sample_devices();
    known.truncate(1);
    let server = FakeServer::start(known, Fault::Raw(1, answer));
    devices(server.port(), PATIENT)
}

/// Builds the header of a message that claims to have `size` bytes, without sending them.
fn claim(kind: u32, size: u32) -> Vec<u8> {
    let mut header = message(0, kind, &[]);
    header[12..].copy_from_slice(&size.to_le_bytes());
    header
}

/// Corrects the size that the details start with.
fn with_size(mut details: Vec<u8>) -> Vec<u8> {
    let size = u32::try_from(details.len()).unwrap();
    details[..4].copy_from_slice(&size.to_le_bytes());
    details
}

#[test]
fn an_error_says_what_went_wrong_and_keeps_its_cause() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let error = devices(port, PATIENT).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("couldn't connect to port {port}")
    );
    let cause = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
    assert_eq!(cause.kind(), io::ErrorKind::ConnectionRefused);

    let fail = |fault, timeout| {
        let server = FakeServer::start(sample_devices(), fault);
        devices(server.port(), timeout).unwrap_err()
    };
    let error = fail(Fault::Raw(1, Vec::new()), PATIENT);
    assert_eq!(error.to_string(), "the connection to OpenRGB closed early");
    let cause = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
    assert_eq!(cause.kind(), io::ErrorKind::UnexpectedEof);

    let short = Duration::from_millis(100);
    for (fault, timeout, message) in [
        (
            Fault::Version(5),
            PATIENT,
            "OpenRGB speaks version 5 of its protocol, and version 6 is needed",
        ),
        (Fault::Silent(1), short, "OpenRGB took too long to answer"),
        (
            Fault::Raw(0, claim(0, u32::MAX)),
            PATIENT,
            "OpenRGB's reply is damaged: it's too big",
        ),
    ] {
        let error = fail(fault, timeout);
        assert_eq!(error.to_string(), message);
        assert!(error.source().is_none(), "{error}");
    }
}

#[test]
fn a_port_where_nothing_listens_is_not_running() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let error = devices(port, PATIENT).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotRunning);
}

#[test]
fn a_version_before_6_is_too_old() {
    check(Fault::Version(5), ErrorKind::TooOld);
    check(Fault::Version(0), ErrorKind::TooOld);
}

#[test]
fn a_later_version_still_speaks_6() {
    let server = FakeServer::start(sample_devices(), Fault::Version(7));
    assert_eq!(devices(server.port(), PATIENT).unwrap().len(), 2);
}

#[test]
fn silence_after_any_request_is_a_timeout() {
    for kind in [40, 0, 1] {
        let server = FakeServer::start(sample_devices(), Fault::Silent(kind));
        let started = Instant::now();
        let error = devices(server.port(), Duration::from_millis(200)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Timeout, "message {kind}: {error}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }
}

#[test]
fn a_reply_that_trickles_in_is_a_timeout() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // Each byte arrives well inside the limit, but the whole reply never does.
        for byte in message(0, 40, &[0; 500]) {
            if stream.write_all(&[byte]).is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
    });
    let started = Instant::now();
    let error = devices(port, Duration::from_millis(300)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Timeout, "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    server.join().unwrap();
}

#[test]
fn closing_part_way_is_a_disconnection() {
    let details = message(7, 1, &describe(&sample_devices()[0]));
    for kept in [0, 1, 16, 17, details.len() - 1] {
        check(
            Fault::Raw(1, details[..kept].to_vec()),
            ErrorKind::Disconnected,
        );
    }
}

#[test]
fn another_program_on_the_port_is_damaged() {
    check(
        Fault::Raw(40, b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec()),
        ErrorKind::Damaged,
    );
}

#[test]
fn a_size_or_count_that_is_too_big_is_damaged() {
    // It fits the limit, but not with its header and the messages before it.
    check(Fault::Raw(0, claim(0, 8 * MIB - 32)), ErrorKind::Damaged);

    // The second has every ID it claims, so only the limit on devices stops it.
    let ids: Vec<u8> = (0..1025_u32).flat_map(u32::to_le_bytes).collect();
    let too_many = [&1025_u32.to_le_bytes()[..], &ids].concat();
    for list in [&u32::MAX.to_le_bytes()[..], &too_many] {
        let answer = [message(0, 0, list), message(0, 10, &[0; 8])].concat();
        check(Fault::Raw(0, answer), ErrorKind::Damaged);
    }
}

#[test]
fn valid_replies_that_add_up_to_too_much_are_damaged() {
    // Each reply is just over 1 MiB. The fake server builds one at a time, and the client reads
    // past the map that fills it, so neither side holds much.
    let big = fake::Device {
        zones: vec![Zone {
            matrix: Some((512, 512)),
            ..Zone::default()
        }],
        ..fake::Device::default()
    };
    let list = |count| {
        let server = FakeServer::start(vec![big.clone(); count], Fault::None);
        devices(server.port(), PATIENT)
    };
    assert_eq!(list(7).unwrap().len(), 7);
    assert_eq!(list(8).unwrap_err().kind(), ErrorKind::Damaged);
}

#[test]
fn a_skipped_message_counts_towards_the_total() {
    // Either message fits the limit of 8 MiB, but not both. The second never arrives, so the
    // client can only be going by the size it claims.
    let logged = message(0, 304, &[0; 64 * 1024]);
    let answer = [logged, claim(304, 8 * MIB - 32 * 1024)].concat();
    check(Fault::Raw(1, answer), ErrorKind::Damaged);
}

#[test]
fn many_replies_that_are_each_in_time_can_still_take_too_long() {
    // The replies take 2.5 seconds in all, and the client waits for 10 times its limit.
    let known = vec![fake::Device::default(); 100];
    let server = FakeServer::start(known, Fault::Slow(Duration::from_millis(25)));
    let error = devices(server.port(), Duration::from_millis(100)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Timeout, "{error}");
}

#[test]
fn details_with_the_wrong_length_are_damaged() {
    let details = describe(&sample_devices()[0]);
    assert_eq!(read_details(&details).unwrap().len(), 1);

    let longer = [details.as_slice(), &[0]].concat();
    let mut wrong_size = details.clone();
    wrong_size[0] ^= 1;
    for wrong in [longer.clone(), with_size(longer), wrong_size] {
        assert_eq!(read_details(&wrong).unwrap_err().kind(), ErrorKind::Damaged);
    }
}

proptest! {
    #[test]
    fn details_cut_off_anywhere_are_damaged(cut in any::<prop::sample::Index>()) {
        let details = describe(&sample_devices()[0]);
        let cut = 4 + cut.index(details.len() - 4);
        let details = with_size(details[..cut].to_vec());
        prop_assert_eq!(read_details(&details).unwrap_err().kind(), ErrorKind::Damaged);
    }

    #[test]
    fn details_with_changed_bytes_give_a_device_or_an_error(
        changes in prop::collection::vec(any::<(prop::sample::Index, u8)>(), 1..4),
    ) {
        let mut details = describe(&sample_devices()[0]);
        for (place, byte) in changes {
            let place = place.index(details.len());
            details[place] = byte;
        }
        match read_details(&details) {
            Ok(found) => prop_assert_eq!(found.len(), 1),
            Err(error) => prop_assert_eq!(error.kind(), ErrorKind::Damaged),
        }
    }

    #[test]
    fn random_details_give_a_device_or_an_error(
        noise in prop::collection::vec(any::<u8>(), 4..400),
    ) {
        match read_details(&with_size(noise)) {
            Ok(found) => prop_assert_eq!(found.len(), 1),
            Err(error) => prop_assert_eq!(error.kind(), ErrorKind::Damaged),
        }
    }

    #[test]
    fn a_damaged_stream_is_an_error(
        kind in prop::sample::select(vec![40_u32, 0, 1]),
        place in 0_usize..16,
        byte in any::<u8>(),
        noise in prop::collection::vec(any::<u8>(), 0..64),
    ) {
        // A header with one byte changed, then noise. The rest of the replies never come.
        let mut answer = message(0, kind, &noise);
        answer[place] = byte;
        let server = FakeServer::start(sample_devices(), Fault::Raw(kind, answer));
        let error = devices(server.port(), PATIENT).unwrap_err();
        prop_assert!(
            matches!(
                error.kind(),
                ErrorKind::Damaged | ErrorKind::Disconnected | ErrorKind::TooOld
            ),
            "{error}"
        );
    }
}
