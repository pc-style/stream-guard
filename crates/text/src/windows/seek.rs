//! Finds a place in an app's text without knowing how the app counts characters.

/// Far more than needed: each step at least narrows the distance, and most texts take one.
const MAX_STEPS: usize = 40;

/// Moves the end of a text range until the range holds exactly `target`.
///
/// UI Automation leaves it to the app what one character is. Browsers count a family emoji as
/// one, Windows Terminal counts screen cells, and others count UTF-16 units. So this moves by a
/// guess, compares the text and corrects the distance.
///
/// The range starts out empty. `step` moves its end by a number of units, and returns how many it
/// really moved and the text the range holds now. Returns `None` when the text isn't what was
/// expected, or when no unit ends where `target` does.
pub(super) fn seek(target: &str, mut step: impl FnMut(i32) -> Option<(i32, String)>) -> Option<()> {
    if target.is_empty() {
        return Some(());
    }
    let wanted = length(target);
    let mut at = 0;
    let mut next = wanted;
    // Units moved and characters held at the nearest places known to be too short and too long.
    let mut short = (0, 0);
    let mut long: Option<(i64, i64)> = None;

    for turn in 1..=MAX_STEPS {
        let (moved, text) = step(i32::try_from(next - at).ok()?)?;
        at += i64::from(moved);
        if text == target {
            return Some(());
        }
        if moved == 0 {
            return None;
        }
        if text.starts_with(target) {
            long = Some((at, length(&text)));
        } else {
            // The end can sit inside an emoji, and terminals can pad an unfinished line with spaces.
            let text = text
                .trim_end_matches(char::REPLACEMENT_CHARACTER)
                .trim_end();
            if !target.starts_with(text) {
                return None;
            }
            short = (at, length(text));
        }

        let missing = wanted - short.1;
        next = match long {
            // As many units per character as so far.
            None => at + (missing.saturating_mul(at) / short.1.max(1)).max(1),
            Some((far, _)) if far - short.0 <= 1 => {
                // Some apps leave out white space at the end of a range. Then the last place that
                // was too short is right.
                let mut rest = target.chars().skip(usize::try_from(short.1).ok()?);
                if !rest.all(char::is_whitespace) {
                    return None;
                }
                if at != short.0 {
                    step(i32::try_from(short.0 - at).ok()?)?;
                }
                return Some(());
            }
            Some((far, held)) => {
                let gap = far - short.0;
                // Halving every third time keeps uneven text from slowing this down.
                let guess = if turn % 3 == 0 {
                    gap / 2
                } else {
                    missing.saturating_mul(gap) / (held - short.1).max(1)
                };
                short.0 + guess.clamp(1, gap - 1)
            }
        };
    }
    None
}

fn length(text: &str) -> i64 {
    i64::try_from(text.chars().count()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::seek;

    /// An app whose characters are `units`. Returns the text up to where the search ended, and
    /// how many steps it took.
    fn find(units: &[&str], target: &str) -> Option<(String, usize)> {
        let mut at = 0;
        let mut steps = 0;
        seek(target, |by| {
            steps += 1;
            let to = (at as i64 + i64::from(by)).clamp(0, units.len() as i64) as usize;
            let moved = to as i32 - at as i32;
            at = to;
            Some((moved, units[..at].concat()))
        })?;
        Some((units[..at].concat(), steps))
    }

    #[test]
    fn plain_text_takes_one_step() {
        let units: Vec<&str> = "mail ana@example.com".split_inclusive(|_| true).collect();
        assert_eq!(find(&units, "mail "), Some(("mail ".into(), 1)));
        assert_eq!(find(&units, ""), Some((String::new(), 0)));
    }

    #[test]
    fn an_emoji_can_be_one_unit_or_many() {
        // One family is five code points. It is one unit in browsers.
        let family = "👨‍👩‍👧";
        let target = format!("{family}{family} to ");
        let clusters = [
            family, family, " ", "t", "o", " ", "a", "n", "a", family, "!",
        ];
        assert_eq!(find(&clusters, &target).unwrap().0, target);

        // The same text in an app that counts UTF-16 units: two of 8, then 4 for " to ".
        let units: Vec<u16> = format!("{target}ana{family}!").encode_utf16().collect();
        let mut at = 0;
        let found = seek(&target, |by| {
            at += by;
            Some((by, String::from_utf16_lossy(&units[..at as usize])))
        });
        assert_eq!((found, at), (Some(()), 20));
    }

    #[test]
    fn a_terminal_counts_the_cells_after_each_line() {
        // Twenty lines of three letters in an 80-column terminal that leaves out the blanks.
        let mut line = vec!["a", "b", "c\r\n"];
        line.extend([""; 77]);
        let mut units = line.repeat(20);
        units.extend(["k", "e", "y", " ", "x", "y"]);
        let target = "abc\r\n".repeat(20) + "key ";
        let (found, steps) = find(&units, &target).unwrap();
        assert_eq!(found, target);
        assert!(steps <= 12, "took {steps} steps");
    }

    #[test]
    fn white_space_missing_at_the_end_of_a_range_is_accepted() {
        // The app gives "id" for both "id" and "id ", so the end sits right before the "x".
        let texts = ["", "i", "id", "id", "id x", "id xy"];
        let mut at = 0i32;
        let found = seek("id ", |by| {
            at += by;
            Some((by, texts[at as usize].to_string()))
        });
        assert_eq!((found, at), (Some(()), 3));
    }

    #[test]
    fn changed_text_and_split_units_are_not_found() {
        let units: Vec<&str> = "mail bob@example.com".split_inclusive(|_| true).collect();
        assert_eq!(find(&units, "post "), None);
        assert_eq!(find(&units, "mail bob@example.com and more"), None);
        // The target ends inside a unit, and what is left of it is not white space.
        assert_eq!(find(&["a", "bc", "d"], "ab"), None);
    }
}
