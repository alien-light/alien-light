//! Checks that the fake server answers as OpenRGB does, and fails a test that sends anything else.

use std::{
    io::{Read, Write},
    net::{Ipv4Addr, TcpStream},
};

use alien_light_openrgb_fake::{FakeServer, Fault, message, sample_devices};

/// Sends one message to the fake server, and returns everything it sends back.
fn exchange(kind: u32, payload: &[u8]) -> Vec<u8> {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port())).unwrap();
    stream.write_all(&message(0, kind, payload)).unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut answer = Vec::new();
    // A fake server that has failed can reset the connection. Dropping it reports why.
    let _ = stream.read_to_end(&mut answer);
    answer
}

#[test]
fn the_version_reply_comes_with_a_name_and_an_acknowledgement() {
    let expected = [
        message(0, 40, &6_u32.to_le_bytes()),
        message(0, 51, b"Fake\0"),
        message(0, 10, &[40, 0, 0, 0, 0, 0, 0, 0]),
    ]
    .concat();
    assert_eq!(exchange(40, &6_u32.to_le_bytes()), expected);
}

/// Checks that the fake server fails a test that sends this message to the hub.
#[track_caller]
fn check_rejected(kind: u32, payload: &[u8], reason: &str) {
    let sent = std::panic::catch_unwind(|| {
        let server = FakeServer::start(sample_devices(), Fault::None);
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port())).unwrap();
        // Choosing the mode first leaves the colours' own contents as the only thing wrong.
        let mode = message(7, 1100, &[]);
        let sent = [mode, message(7, kind, payload)].concat();
        stream.write_all(&sent).unwrap();
    });
    let error = sent.expect_err(reason);
    let text = error.downcast_ref::<String>().cloned();
    let text = text.or(error.downcast_ref::<&str>().map(ToString::to_string));
    let text = text.unwrap();
    assert!(text.contains(reason), "{text}");
}

#[test]
fn a_message_outside_the_six_fails_the_test() {
    // Rescan, resize a zone, set one zone or LED, set a mode, and save a mode.
    for kind in [140, 1000, 1051, 1052, 1101, 1102] {
        check_rejected(
            kind,
            &[],
            &format!("message {kind}, which isn't one of the six"),
        );
    }
}

#[test]
fn colours_that_openrgb_would_misread_fail_the_test() {
    let colours = |size: u32, count: u16, colours: &[[u8; 4]]| {
        let head = [&size.to_le_bytes()[..], &count.to_le_bytes()].concat();
        [head, colours.concat()].concat()
    };
    let red = [255, 0, 0, 0];
    let mut mixed = [red; 20];
    mixed[19] = [0, 255, 0, 0];
    for (payload, reason) in [
        (Vec::new(), "a size, a count"),
        (colours(82, 20, &[red; 20]), "the size should be"),
        (colours(82, 19, &[red; 19]), "each LED should get"),
        (colours(82, 20, &[red; 19]), "each colour has 4 bytes"),
        (colours(86, 20, &mixed), "the same colour"),
        (
            colours(86, 20, &[[255, 0, 0, 1]; 20]),
            "end with a zero byte",
        ),
    ] {
        check_rejected(1050, &payload, reason);
    }
    check_rejected(1100, &[0], "the choice of a mode has no data");
}

#[test]
#[should_panic(expected = "the per-LED mode should be chosen before")]
fn a_colour_before_the_mode_fails_the_test() {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port())).unwrap();
    stream.write_all(&message(7, 1050, &[0; 10])).unwrap();
}

#[test]
#[should_panic(expected = "a client name other than Alien Light")]
fn a_name_that_says_more_than_alien_light_fails_the_test() {
    exchange(50, b"Alien Light on a-named-pc\0");
}
