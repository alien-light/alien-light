//! What the program says when it can't list the devices.

use std::{
    net::{Ipv4Addr, TcpListener, TcpStream},
    process::Output,
};

use alien_light_openrgb_fake::{Fault, sample_devices};

use crate::{devices, run};

/// Checks that an error goes only to standard error, and starts with `advice`.
#[track_caller]
fn check(output: &Output, code: i32, advice: &str) {
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{errors}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    assert!(errors.starts_with(advice), "{errors}");
}

/// Checks the error for a fault, as text and as JSON.
#[track_caller]
fn check_fault(fault: &Fault, advice: &str) {
    for extra in [&[][..], &["--json"]] {
        let output = run(sample_devices(), fault.clone(), extra);
        check(&output, 1, &format!("Error: {advice}\n"));
    }
}

#[test]
fn not_running_says_to_start_it() {
    // The near end of a connection holds its port, and nothing can listen there.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let held = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let port = held.local_addr().unwrap().port();
    let output = devices(port, &[]).output().unwrap();
    let advice = format!(
        "Error: OpenRGB isn't running, or its server is off. Start OpenRGB, then choose Start \
         Server on its SDK Server tab.\n\nCaused by:\n    0: couldn't connect to port {port}\n"
    );
    check(&output, 1, &advice);
}

#[test]
fn too_old_says_to_update_it() {
    check_fault(
        &Fault::Version(5),
        "This OpenRGB is too old. Update it to 1.0 or later.",
    );
}

#[test]
fn too_slow_says_to_restart_it() {
    // This waits out the program's whole limit, so it runs only once.
    let output = run(sample_devices(), Fault::Silent(1), &[]);
    let advice = "OpenRGB is too slow to answer. Restart it, and check that it's 1.0 or later.";
    check(&output, 1, &format!("Error: {advice}\n"));
}

#[test]
fn gone_part_way_says_to_check_it_is_running() {
    check_fault(
        &Fault::Raw(1, Vec::new()),
        "OpenRGB went away part-way through. Check that it's still running, then try again.",
    );
}

#[test]
fn a_damaged_reply_says_to_check_the_port() {
    check_fault(
        &Fault::Raw(40, b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec()),
        "The reply is damaged. Check that the port is OpenRGB's, restart OpenRGB, then try again.",
    );
}

#[test]
fn a_wrong_port_is_a_usage_error() {
    for port in ["0", "65536", "devices"] {
        let output = devices(port, &[]).output().unwrap();
        check(
            &output,
            2,
            &format!("error: invalid value '{port}' for '--port <PORT>'"),
        );
    }
}
