//! Text that the operator may be shown and the journal must not hold
//! (docs/06-session-journal.md, "Text from outside the journal").
//!
//! Whoever puts such text into a message marks it with [`live_only`]. The mark
//! stays with the message through every `format!` around it, and the journal's
//! writer takes the marked parts out of each record ([`for_journal`]). What is
//! shown to the operator keeps them ([`for_operator`]).
//!
//! The marks are the control characters STX and ETX. Formatting a marked
//! string with `{:?}` would escape them and so defeat the mark: format the
//! outside text first and mark the result.

use std::fmt;

const OPEN: char = '\u{2}';
const CLOSE: char = '\u{3}';

/// What the journal holds where marked text was.
const LEFT_OUT: &str = "(left out of the journal)";

/// Marks `text` as not for the journal: text received from another program or
/// a driver, or a name or path from this computer.
pub fn live_only(text: impl fmt::Display) -> String {
    // Marks in the text itself, its own or an inner message's, would end this
    // one early.
    let text = for_operator(&text.to_string());
    if text.is_empty() {
        text
    } else {
        format!("{OPEN}{text}{CLOSE}")
    }
}

/// The message as the operator is shown it: whole, without the marks.
pub fn for_operator(message: &str) -> String {
    message.replace([OPEN, CLOSE], "")
}

/// The message as the journal holds it: each marked part is replaced. A mark
/// that is never closed leaves out everything after it.
pub fn for_journal(message: &str) -> String {
    let mut kept = String::with_capacity(message.len());
    let mut depth = 0_usize;
    for character in message.chars() {
        match character {
            OPEN => {
                if depth == 0 {
                    kept.push_str(LEFT_OUT);
                }
                depth += 1;
            }
            CLOSE => depth = depth.saturating_sub(1),
            other if depth == 0 => kept.push(other),
            _ => {}
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marked_text_is_shown_and_not_recorded() {
        let message = format!("PHD2 refused guide: {}; stopped", live_only("serial 1234"));
        assert_eq!(
            for_operator(&message),
            "PHD2 refused guide: serial 1234; stopped"
        );
        assert_eq!(
            for_journal(&message),
            "PHD2 refused guide: (left out of the journal); stopped"
        );
        assert_eq!(for_journal("our own words"), "our own words");
        assert_eq!(live_only(""), "");
    }

    #[test]
    fn a_mark_inside_marked_text_does_not_end_it() {
        for outside in [live_only("inner"), "a\u{3}b".to_owned()] {
            let message = live_only(format!("before {outside} after"));
            assert_eq!(for_journal(&message), LEFT_OUT, "{message:?}");
        }
    }

    #[test]
    fn a_calibration_records_read_error_is_not_recorded() {
        let offer = crate::RecalibrationOffer::RecordUnreadable {
            why: "invalid type: string \"EXAMPLE\"".to_owned(),
        };
        let recorded = for_journal(&offer.to_string());
        assert!(!recorded.contains("EXAMPLE"), "{recorded}");
    }

    #[test]
    fn a_mark_cut_off_leaves_out_the_rest() {
        let message = live_only("secret");
        let cut = &message[..message.len() - 1];
        assert_eq!(for_journal(cut), LEFT_OUT);
    }
}
