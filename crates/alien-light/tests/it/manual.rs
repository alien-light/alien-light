//! What the program prints about itself, without OpenRGB.

use crate::{alien_light, printed};

#[test]
fn skill_prints_the_manual_and_no_arguments_shows_the_help() {
    let text = printed(alien_light().arg("--skill").output().unwrap());
    assert_eq!(text, include_str!("../../SKILL.md"));

    let output = alien_light().output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let help = String::from_utf8(output.stderr).unwrap();
    for part in [
        "Usage: ",
        "  devices  ",
        "  load ",
        "  run ",
        "  identify ",
        "  check ",
        "--skill",
    ] {
        assert!(help.contains(part), "{part}: {help}");
    }
}
