//! Makes text from outside safe to print to a terminal.

/// Replaces each risky character, and says so when there's nothing to read.
pub(crate) fn clean(text: &str) -> String {
    if text.trim().is_empty() {
        return "(blank)".to_owned();
    }
    text.replace(is_risky, "\u{fffd}")
}

/// Does what [`clean`] does, but keeps the line breaks, and drops blank lines.
pub(crate) fn clean_lines(text: &str) -> String {
    let lines = text.lines().filter(|line| !line.trim().is_empty());
    lines.map(clean).collect::<Vec<_>>().join("\n")
}

/// Escapes the risky characters in JSON that `serde_json` wrote, so it still means the same.
///
/// `serde_json` escapes only the control characters below U+0020. So each line break left is part
/// of the layout, and any other risky character is inside a string.
pub(crate) fn escape_json(json: &str) -> String {
    let mut escaped = String::with_capacity(json.len());
    for character in json.chars() {
        if character != '\n' && is_risky(character) {
            escaped.push_str(&format!("\\u{:04x}", u32::from(character)));
        } else {
            escaped.push(character);
        }
    }
    escaped
}

/// Whether a terminal could act on `character`, or it could break or reorder the text around it.
///
/// Every one is below U+10000, so four digits are enough to escape it.
fn is_risky(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            // The line and paragraph separators, then Unicode's Bidi_Control characters.
            '\u{2028}' | '\u{2029}'
                | '\u{61c}' | '\u{200e}' | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

#[cfg(test)]
mod tests {
    use super::{clean, escape_json};

    #[test]
    fn every_control_and_reordering_character_is_caught() {
        let risky = ('\0'..='\u{1f}')
            .chain('\u{7f}'..='\u{9f}')
            .chain('\u{2028}'..='\u{202e}')
            .chain('\u{2066}'..='\u{2069}')
            .chain(['\u{61c}', '\u{200e}', '\u{200f}']);
        for character in risky {
            assert_eq!(clean(&format!("a{character}")), "a\u{fffd}");
            let text = character.to_string();
            let json = escape_json(&serde_json::to_string(&text).unwrap());
            assert!(
                json.is_ascii() && !json.contains(char::is_control),
                "{json:?}"
            );
            assert_eq!(serde_json::from_str::<String>(&json).unwrap(), text);
        }
    }

    #[test]
    fn ordinary_text_in_any_language_is_unchanged() {
        for text in ["Fan Hub", "Lüfter №1", "ファン", "مروحة", "\u{1f47d} \\ \""] {
            assert_eq!(clean(text), text);
            assert_eq!(escape_json(text), text);
        }
    }

    #[test]
    fn a_blank_name_says_so() {
        assert_eq!(clean(" "), "(blank)");
    }
}
