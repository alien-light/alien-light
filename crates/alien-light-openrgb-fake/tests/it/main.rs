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

#[test]
#[should_panic(expected = "message 1050, which isn't one of the four")]
fn a_message_that_changes_a_light_fails_the_test() {
    exchange(1050, &[]);
}

#[test]
#[should_panic(expected = "message 140, which isn't one of the four")]
fn a_request_to_look_for_devices_fails_the_test() {
    exchange(140, &[]);
}

#[test]
#[should_panic(expected = "a client name other than Alien Light")]
fn a_name_that_says_more_than_alien_light_fails_the_test() {
    exchange(50, b"Alien Light on a-named-pc\0");
}
