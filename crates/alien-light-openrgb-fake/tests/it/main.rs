//! Checks that the fake server answers as OpenRGB does, and fails a test that sends anything else.

use std::{
    io::{Read, Write},
    net::{Ipv4Addr, TcpStream},
    time::Instant,
};

use alien_light_openrgb_fake::{Change, FakeServer, Fault, message, sample_devices};

/// Sends one message to the fake server, and returns everything it sends back.
fn exchange(kind: u32, payload: &[u8]) -> Vec<u8> {
    send(&message(0, kind, payload))
}

/// Sends these bytes to the fake server, and returns everything it sends back.
fn send(bytes: &[u8]) -> Vec<u8> {
    let server = FakeServer::start(sample_devices(), Fault::None);
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port())).unwrap();
    stream.write_all(bytes).unwrap();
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
    // Choosing the mode first leaves the colours' own contents as the only thing wrong.
    let bytes = [message(7, 1100, &[]), message(7, kind, payload)].concat();
    let sent = std::panic::catch_unwind(|| send(&bytes));
    let error = sent.expect_err(reason);
    let text = error.downcast_ref::<String>().cloned();
    let text = text.or(error.downcast_ref::<&str>().map(ToString::to_string));
    let text = text.unwrap();
    assert!(text.contains(reason), "{text}");
}

#[test]
fn a_message_outside_the_seven_fails_the_test() {
    // Resize a zone, set one zone or LED, set a mode, and save a mode.
    for kind in [1000, 1051, 1052, 1101, 1102] {
        check_rejected(
            kind,
            &[],
            &format!("message {kind}, which isn't one of the seven"),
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
    // Only the last LED's colour is wrong.
    let mut stray = [red; 20];
    stray[19] = [255, 0, 0, 1];
    for (payload, reason) in [
        (Vec::new(), "a size, a count"),
        (colours(82, 20, &[red; 20]), "the size should be"),
        (colours(82, 19, &[red; 19]), "each LED should get"),
        (colours(82, 20, &[red; 19]), "each colour has 4 bytes"),
        (colours(86, 20, &stray), "end with a zero byte"),
    ] {
        check_rejected(1050, &payload, reason);
    }
    check_rejected(1100, &[0], "the choice of a mode has no data");
    check_rejected(140, &[0], "the request for a rescan has no data");
}

#[test]
fn a_rescan_empties_the_list_before_its_answer_and_gives_each_device_a_new_id() {
    let changed = message(0, 100, &[]);
    let expected = [
        changed.clone(),
        message(0, 10, &[140, 0, 0, 0, 0, 0, 0, 0]),
        changed.repeat(2),
    ];
    assert_eq!(exchange(140, &[]), expected.concat());

    // The highest ID was 12.
    let both = [message(0, 140, &[]), message(0, 0, &[])].concat();
    let list = message(0, 0, &[2, 0, 0, 0, 13, 0, 0, 0, 14, 0, 0, 0]);
    let answer = send(&both);
    let listed = answer.windows(list.len()).any(|part| part == list);
    assert!(listed, "{answer:?}");
}

#[test]
#[should_panic(expected = "every LED should get the same colour")]
fn mixed_colours_are_not_one_colour() {
    let change = Change {
        device: 7,
        colours: Some(vec![[255, 0, 0], [255, 0, 0], [0, 255, 0]]),
        at: Instant::now(),
    };
    let _ = change.colour();
}

#[test]
#[should_panic(expected = "the per-LED mode should be chosen before")]
fn a_colour_before_the_mode_fails_the_test() {
    send(&message(7, 1050, &[0; 10]));
}

#[test]
#[should_panic(expected = "a client name other than Alien Light")]
fn a_name_that_says_more_than_alien_light_fails_the_test() {
    exchange(50, b"Alien Light on a-named-pc\0");
}
