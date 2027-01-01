//! What the program prints about itself, without OpenRGB.

use crate::{alien_light, ended, printed};

#[test]
fn skill_prints_the_manual_and_no_arguments_shows_the_help() {
    let text = printed(ended(alien_light().arg("--skill")));
    assert_eq!(text, include_str!("../../SKILL.md"));

    let output = ended(&mut alien_light());
    assert_eq!(output.status.code(), Some(2));
    let help = String::from_utf8(output.stderr).unwrap();
    for part in [
        "Usage: ",
        "  devices  ",
        "  load ",
        "  run ",
        "  autostart ",
        "  identify ",
        "  check ",
        "--skill",
    ] {
        assert!(help.contains(part), "{part}: {help}");
    }
}
