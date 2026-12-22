//! The user's own phrases, matched without regard to case, accents, or the characters that apps
//! swap for each other, such as straight and curly quotes.

use std::ops::Range;

use unicode_normalization::char::{
    canonical_combining_class, compose, decompose_compatible, is_combining_mark,
};

use super::{Found, Kind};

/// The phrases as [`fold`] writes them, without the empty ones.
pub(super) struct Phrases(Vec<String>);

impl Phrases {
    pub(super) fn new(phrases: &[String]) -> Self {
        let folded = phrases.iter().map(|p| fold(p).0.trim().to_owned());
        Self(folded.filter(|p| !p.is_empty()).collect())
    }

    /// Every place a phrase appears, including inside longer words. Finds can overlap: "aba" is
    /// in "ababa" twice, and covering only the first would leave the end of the second visible.
    pub(super) fn find(&self, text: &str) -> Vec<Found> {
        if self.0.is_empty() {
            return Vec::new();
        }
        let (folded, starts) = fold(text);
        let mut found = Vec::new();
        for phrase in &self.0 {
            let first_char = phrase.chars().next().map_or(1, char::len_utf8);
            let mut from = 0;
            while let Some(at) = folded[from..].find(phrase.as_str()) {
                let start = from + at;
                found.push(Found {
                    range: original(text, &starts, start..start + phrase.len()),
                    kind: Kind::Phrase,
                });
                from = start + first_char;
            }
        }
        found
    }
}

/// Lower case, without accents or invisible characters, with one spelling for characters that apps
/// swap for each other, and with one space or hyphen for each run of them. Also returns, for each
/// byte of the result, where the character it came from starts in `text`.
fn fold(text: &str) -> (String, Vec<usize>) {
    let mut folded = String::with_capacity(text.len());
    let mut starts = Vec::with_capacity(text.len());
    for (start, c) in text.char_indices() {
        match c {
            // Decomposing would turn "´" into a space and a double prime into two single ones.
            '`' | '´' | '\u{1FFD}' => push(&mut folded, '\''),
            '″' | '‶' => push(&mut folded, '"'),
            // Korean letters that stand alone. Decomposing would join the one in "민수ㄳ" to the
            // name before it, and the name would not be found.
            '\u{3131}'..='\u{318E}' | '\u{FFA0}'..='\u{FFDC}' => push(&mut folded, c),
            _ if c.is_whitespace() => push(&mut folded, ' '),
            _ if c.is_ascii() => push(&mut folded, c.to_ascii_lowercase()),
            _ => decompose_compatible(c, |part| push_part(&mut folded, part)),
        }
        starts.resize(folded.len(), start);
    }
    (folded, starts)
}

/// Adds a folded character. Runs of hyphens become one because apps turn "--" into "—".
fn push(folded: &mut String, c: char) {
    if !(matches!(c, ' ' | '-') && folded.ends_with(c)) {
        folded.push(c);
    }
}

/// Folds and adds one of the characters that a character decomposes to.
fn push_part(folded: &mut String, part: char) {
    // Unicode decomposes an accent that stands alone to a space with the accent on it.
    if part == ' ' {
        return;
    }
    // Going through upper case joins "ς" with "σ" and "ı" with "i".
    for c in part.to_uppercase().flat_map(char::to_lowercase) {
        if is_accent_or_invisible(c) {
            continue;
        }
        if let Some(plain) = plain(c) {
            plain.chars().for_each(|c| push(folded, c));
            continue;
        }
        // Puts letters back together, or "이나" would match the start of "이난".
        match folded.chars().next_back().and_then(|last| compose(last, c)) {
            Some(whole) => {
                folded.pop();
                folded.push(whole);
            }
            None => push(folded, c),
        }
    }
}

/// The part of the original text that a non-empty range of folded text came from. It runs up to
/// the next character that folds to something, so it includes accents stored separately, and then
/// past any vowel signs, which are drawn on the last letter.
fn original(text: &str, starts: &[usize], folded: Range<usize>) -> Range<usize> {
    let last = starts[folded.end - 1];
    // One character can fold to several, so the next byte may belong to the same character.
    let next = starts[folded.end..].iter().find(|&&start| start > last);
    let end = next.copied().unwrap_or(text.len());
    let signs = text[end..].chars().take_while(|&c| is_combining_mark(c));
    starts[folded.start]..end + signs.map(char::len_utf8).sum::<usize>()
}

fn is_accent_or_invisible(c: char) -> bool {
    // These classes hold accents, the dots that Indian scripts add to a letter, and Hebrew and
    // Arabic vowel marks. The classes left out hold vowel signs and the marks that make "が" from
    // "か", which change the letter.
    matches!(canonical_combining_class(c), 1..=7 | 10..=36 | 200..)
        || matches!(c,
            // Circles and keycaps around a character.
            '\u{20DD}'..='\u{20E4}'
            // Soft hyphens, zero-width characters, direction marks and variation selectors. Pages
            // put them inside words, where nobody can see them.
            | '\u{AD}' | '\u{34F}' | '\u{61C}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}' | '\u{E0000}'..='\u{E0FFF}')
}

/// The usual spelling of a lowercase letter or punctuation mark that Unicode does not decompose.
fn plain(c: char) -> Option<&'static str> {
    Some(match c {
        'ⱥ' => "a",
        'æ' => "ae",
        'ƀ' | 'ƃ' | 'ɓ' => "b",
        'ƈ' | 'ȼ' => "c",
        'ð' | 'đ' | 'ƌ' | 'ȡ' | 'ɖ' | 'ɗ' => "d",
        'ɇ' | 'ⱸ' => "e",
        'ƒ' => "f",
        'ǥ' | 'ɠ' => "g",
        'ħ' | 'ɦ' | 'ⱨ' => "h",
        'ɨ' => "i",
        'ɉ' | 'ʝ' => "j",
        'ƙ' | 'ⱪ' => "k",
        'ł' | 'ƚ' | 'ȴ' | 'ɫ' | 'ɬ' | 'ⱡ' => "l",
        'ɱ' => "m",
        'ƞ' | 'ȵ' | 'ɲ' => "n",
        'ø' | 'ⱺ' => "o",
        'œ' => "oe",
        'ƥ' => "p",
        'ɋ' => "q",
        'ɍ' | 'ɽ' => "r",
        'ȿ' | 'ʂ' => "s",
        'ß' => "ss",
        'ŧ' | 'ƫ' | 'ƭ' | 'ȶ' | 'ʈ' | 'ⱦ' => "t",
        'þ' => "th",
        'ʋ' | 'ⱱ' | 'ⱴ' => "v",
        'ⱳ' => "w",
        'ƴ' | 'ɏ' | 'ỿ' => "y",
        'ƶ' | 'ȥ' | 'ɀ' | 'ⱬ' => "z",
        'ґ' | 'ғ' | 'ҕ' | 'ӷ' | 'ӻ' => "г",
        'җ' => "ж",
        'ҙ' => "з",
        'ҋ' => "и",
        'қ' | 'ҝ' | 'ҟ' | 'ӄ' => "к",
        'ӆ' | 'ԓ' | 'ԡ' | 'ԯ' => "л",
        'ӎ' => "м",
        'ң' | 'ӈ' | 'ӊ' | 'ԣ' | 'ԩ' => "н",
        'ҧ' | 'ԥ' => "п",
        'ҏ' => "р",
        'ҫ' => "с",
        'ҭ' => "т",
        'ҳ' | 'ӽ' | 'ӿ' => "х",
        'ҷ' | 'ҹ' => "ч",
        'ѽ' => "ѡ",
        'ұ' => "ү",
        'ԧ' => "һ",
        'ҿ' => "ҽ",
        // Apostrophes and single quotes, with the primes and accents typed in their place.
        '`' | '\u{2B9}' | '\u{2BB}' | '\u{2BC}' | '\u{2BD}' | '\u{2BE}' | '\u{2BF}' | '\u{55A}'
        | '\u{5F3}' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{2032}'
        | '\u{2035}' | '\u{2039}' | '\u{203A}' | '\u{A78C}' => "'",
        // Double quotes.
        '\u{AB}' | '\u{BB}' | '\u{2BA}' | '\u{2EE}' | '\u{5F4}' | '\u{201C}' | '\u{201D}'
        | '\u{201E}' | '\u{201F}' | '\u{2E42}' | '\u{301D}' | '\u{301E}' | '\u{301F}' => "\"",
        // Hyphens, dashes and minus signs.
        '\u{58A}' | '\u{5BE}' | '\u{1400}' | '\u{1806}' | '\u{2010}' | '\u{2012}' | '\u{2013}'
        | '\u{2014}' | '\u{2015}' | '\u{2043}' | '\u{2212}' | '\u{2E17}' | '\u{2E1A}'
        | '\u{2E3A}' | '\u{2E3B}' | '\u{2E40}' | '\u{2E5D}' | '\u{301C}' | '\u{3030}'
        | '\u{30A0}' | '\u{10D6E}' | '\u{10EAD}' => "-",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parts of the text that are found.
    fn find<'a>(phrase: &str, text: &'a str) -> Vec<&'a str> {
        let found = Phrases::new(&[phrase.to_owned()]).find(text);
        found.into_iter().map(|f| &text[f.range]).collect()
    }

    #[test]
    fn ignores_case_and_accents_on_both_sides() {
        assert_eq!(find("Zażółć", "x ZAZOLC y"), ["ZAZOLC"]);
        assert_eq!(find("zazolc", "«ZAŻÓŁĆ»"), ["ZAŻÓŁĆ"]);
        assert_eq!(find("Σίσυφος", "ΣΙΣΥΦΟΣ"), ["ΣΙΣΥΦΟΣ"]);
        assert!(find("Zażółć", "zażółw").is_empty());
    }

    #[test]
    fn covers_accents_stored_after_the_letter() {
        assert_eq!(find("café", "a cafe\u{301}!"), ["cafe\u{301}"]);
        assert_eq!(find("cafe\u{301}", "CAFÉ"), ["CAFÉ"]);
        // Hindi writers often leave out the dot below a letter.
        assert_eq!(
            find("फिरोज", "फ\u{93C}िरोज\u{93C}!"),
            ["फ\u{93C}िरोज\u{93C}"]
        );
    }

    #[test]
    fn maps_positions_when_folding_changes_lengths() {
        // "İ" takes two bytes and folds to one.
        assert_eq!(find("ala", "İİ Ala ma"), ["Ala"]);
        assert_eq!(find("strasse", "Straße 1"), ["Straße"]);
        // Half of a character can't be covered, so the whole of it is.
        assert_eq!(find("gros", "groß!"), ["groß"]);
        assert_eq!(find("sa", "ßa"), ["ßa"]);
    }

    #[test]
    fn covers_whole_characters_that_stand_for_several() {
        assert_eq!(find("in", "a ﬁn!"), ["ﬁn"]);
        assert_eq!(find("of", "of oﬃce"), ["of", "oﬃ"]);
        assert_eq!(find("式", "a㍿b"), ["㍿"]);
        // A vowel sign is drawn on the letter before it.
        assert_eq!(find("राम", "रामे का"), ["रामे"]);
    }

    #[test]
    fn letters_stored_in_parts_match_whole_ones() {
        for (whole, parts) in [
            ("김민", "\u{1100}\u{1175}\u{11B7}\u{1106}\u{1175}\u{11AB}"),
            ("ガス", "カ\u{3099}ス"),
            ("ガス", "ｶﾞｽ"),
            ("க\u{BCA}", "க\u{BC6}\u{BBE}"),
        ] {
            assert_eq!(find(whole, &format!("a {parts}.")), [parts]);
            assert_eq!(find(parts, &format!("a {whole}.")), [whole]);
        }
    }

    #[test]
    fn letters_after_a_phrase_do_not_hide_it() {
        assert_eq!(find("민수", "민수ㄳ 민수ㅠㅠ"), ["민수", "민수"]);
    }

    #[test]
    fn letters_that_share_a_part_stay_different() {
        assert!(find("이나", "이난").is_empty());
        assert!(find("か", "か\u{3099}").is_empty());
        assert!(find("कि", "की").is_empty());
    }

    #[test]
    fn matches_punctuation_and_widths_that_apps_swap() {
        let same = [
            ["O'Brien", "O’Brien"],
            ["O'Brien", "OʼBrien"],
            ["O'Brien", "O´Brien"],
            ["O'Brien", "O`Brien"],
            ["\"Jan\" x", "“Jan” x"],
            ["\"Jan\" x", "„Jan‟ x"],
            ["\"Jan\" x", "«Jan» x"],
            ["Nowak-Lis", "Nowak–Lis"],
            ["Nowak-Lis", "Nowak\u{2011}Lis"],
            ["Nowak-Lis", "Nowak−Lis"],
            ["Nowak--Lis", "Nowak—Lis"],
            ["O'Brien-1", "Ｏ＇Ｂｒｉｅｎ－１"],
        ];
        for [a, b] in same {
            assert_eq!(find(a, &format!("({b})")), [b]);
            assert_eq!(find(b, &format!("({a})")), [a]);
        }
        assert!(find("O'Brien", "O\"Brien").is_empty());
        assert!(find("O'Brien", "OBrien").is_empty());
    }

    #[test]
    fn any_run_of_whitespace_matches_one_space() {
        let text = "(Jan\u{A0}\r\n Nowak)";
        assert_eq!(find("Jan Nowak", text), ["Jan\u{A0}\r\n Nowak"]);
        assert_eq!(find(" Jan \t Nowak\n", "Jan Nowak"), ["Jan Nowak"]);
        assert!(find("Jan Nowak", "JanNowak").is_empty());
    }

    #[test]
    fn finds_phrases_split_by_invisible_characters() {
        assert_eq!(find("nightjar", "a night\u{AD}jar"), ["night\u{AD}jar"]);
    }

    #[test]
    fn finds_every_place_even_inside_words_and_overlapping() {
        assert_eq!(find("jar", "nightjars, JAR"), ["jar", "JAR"]);
        assert_eq!(find("aba", "abABA"), ["abA", "ABA"]);
    }

    #[test]
    fn phrases_with_nothing_to_find_match_nothing() {
        for phrase in ["", " \n\u{A0}", "\u{200B}"] {
            assert!(find(phrase, "some \u{200B} text").is_empty(), "{phrase:?}");
        }
    }
}
