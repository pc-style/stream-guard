//! Email addresses, phone numbers, payment cards, PESEL numbers, bank accounts and IP addresses.

use std::{
    net::{Ipv4Addr, Ipv6Addr},
    ops::{Range, RangeInclusive},
    sync::LazyLock,
};

use regex::Regex;

use super::{Found, Kind};

/// Every match, in no particular order. Matches may overlap.
pub(super) fn find(text: &str) -> Vec<Found> {
    let mut found = Vec::new();
    emails(text, &mut found);
    ibans(text, &mut found);
    ip_addresses(text, &mut found);
    numbers(text, &mut found);
    found
}

/// What the end of `line` may turn into while it is being typed.
pub(super) fn unfinished(line: &str) -> Vec<Found> {
    let mut found = Vec::new();
    let mut add = |kind, start: Option<usize>| {
        found.extend(start.map(|start| Found {
            range: start..line.len(),
            kind,
        }));
    };
    add(Kind::Email, unfinished_email(line));
    add(Kind::Iban, unfinished_iban(line));
    add(Kind::PaymentCard, unfinished_card(line));
    add(Kind::Phone, unfinished_phone(line));
    add(Kind::Pesel, unfinished_pesel(line));
    found
}

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is fixed and valid")
}

// ---- Characters ----

fn is_space(c: char) -> bool {
    c.is_whitespace() && !matches!(c, '\t'..='\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn is_dash(c: char) -> bool {
    matches!(
        c,
        '-' | '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{FE63}' | '\u{FF0D}'
    )
}

/// Soft hyphens, zero-width spaces and direction marks, which pages put inside long addresses and
/// around phone numbers.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{AD}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}'
    )
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The value of an ASCII, Arabic, Persian, Devanagari, Bengali, Thai or full-width digit.
fn digit(c: char) -> Option<u8> {
    if c.is_ascii() {
        return c.is_ascii_digit().then(|| c as u8 - b'0');
    }
    [0x0660, 0x06F0, 0x0966, 0x09E6, 0x0E50, 0xFF10]
        .iter()
        .find_map(|zero| (c as u32).checked_sub(*zero).filter(|value| *value < 10))
        .map(|value| value as u8)
}

/// The last `bytes` bytes of text before `end`, or a few more to keep characters whole.
fn before(text: &str, end: usize, bytes: usize) -> &str {
    &text[text.floor_char_boundary(end.saturating_sub(bytes))..end]
}

/// At most `bytes` bytes of text from `start`.
fn after(text: &str, start: usize, bytes: usize) -> &str {
    &text[start..text.floor_char_boundary(start + bytes)]
}

// ---- Email addresses ----

fn emails(text: &str, found: &mut Vec<Found>) {
    // Links write the sign as %40.
    let signs = text.match_indices('@').chain(text.match_indices("%40"));
    for (at, sign) in signs {
        if let Some(range) = email(text, at, at + sign.len()) {
            found.push(Found {
                range,
                kind: Kind::Email,
            });
        }
    }
}

/// Characters in the names of people and domains.
fn in_name(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '\u{300}'..='\u{36F}' | '-') || is_invisible(c)
}

fn unfinished_email(line: &str) -> Option<usize> {
    let at = line.rfind('@')?;
    let domain = &line[at + 1..];
    // `react@18.2.0`. A domain such as 163.com is found once it is complete.
    let version = domain.starts_with(|c: char| c.is_ascii_digit());
    let ends_here = domain.chars().all(|c| in_name(c) || c == '.');
    let local = local_part(line, at)?;
    (ends_here && !version).then_some(at - local.len())
}

/// The part of an address in front of the `@` at `at`.
fn local_part(text: &str, at: usize) -> Option<&str> {
    let mut start = at;
    let mut next = '@';
    for (i, c) in text[..at].char_indices().rev() {
        // Quotes and equals signs belong to the address only between letters, as in O'Brien.
        let inner = matches!(c, '\'' | '\u{2019}' | '=') && next.is_alphanumeric();
        if !(in_name(c) || matches!(c, '.' | '_' | '%' | '+') || inner) {
            break;
        }
        start = i;
        next = c;
    }
    let mut local = &text[start..at];
    // In `EMAIL=jan@example.com` the first part is a label. Mailing lists do put an equals sign
    // inside an address, as in `list+jan=example.com@example.org`, but not after a plain word.
    if let Some((label, value)) = local.split_once('=')
        && label.chars().all(|c| c.is_alphabetic() || c == '_')
    {
        local = value;
    }
    let local = local.trim_start_matches(|c| !is_word(c));
    // Nobody's name: `git@github.com` is how to reach a repository.
    (!local.is_empty() && local != "git").then_some(local)
}

fn email(text: &str, at: usize, after: usize) -> Option<Range<usize>> {
    let local = local_part(text, at)?;
    let domain = &text[after..];
    let end = domain
        .find(|c| !(in_name(c) || c == '.'))
        .unwrap_or(domain.len());
    let domain = &domain[..end];
    // The address ends with the last label that can be a top-level domain.
    let (dot, top) = domain.rmatch_indices('.').find_map(|(dot, _)| {
        let label = domain[dot + 1..].split('.').next()?;
        let named = label.chars().take(2).filter(|c| c.is_alphabetic()).count() == 2;
        (dot > 0 && named).then_some((dot, label))
    })?;
    // `logo@2x.png` is an image for sharper screens.
    let image = ["png", "jpg", "jpeg", "gif", "webp", "svg", "pdf"];
    if image
        .iter()
        .any(|extension| top.eq_ignore_ascii_case(extension))
    {
        return None;
    }
    Some(at - local.len()..after + dot + 1 + top.len())
}

// ---- Bank accounts ----

/// The length of an IBAN in each country, from the SWIFT registry and, for the countries that use
/// IBANs without being registered, from published national formats.
const IBAN_LENGTHS: &str = "\
    AD24 AE23 AL28 AO25 AT20 AZ28 BA20 BE16 BF28 BG22 BH22 BI27 BJ28 BR29 BY28 CF27 CG27 CH21 \
    CI28 CM27 CR22 CV25 CY28 CZ24 DE22 DJ27 DK18 DO28 DZ26 EE20 EG29 ES24 FI18 FK18 FO18 FR27 \
    GA27 GB22 GE22 GI23 GL18 GQ27 GR27 GT28 GW25 HN28 HR21 HU28 IE22 IL23 IQ23 IR26 IS26 IT27 \
    JO30 KM27 KW30 KZ20 LB28 LC32 LI21 LT20 LU20 LV21 LY25 MA28 MC27 MD24 ME22 MG27 MK19 ML28 \
    MN20 MR27 MT31 MU30 MZ25 NE28 NI28 NL18 NO15 OM23 PK24 PL28 PS29 PT25 QA29 RO24 RS22 RU33 \
    SA24 SC31 SD18 SE24 SI19 SK24 SM27 SN28 SO23 ST25 SV28 TD27 TG28 TL23 TN24 TR26 UA29 VA22 \
    VG24 XK20 YE30";

fn ibans(text: &str, found: &mut Vec<Found>) {
    // With a space in it the country has to be in capitals, or "at 1700000000" would be Austrian.
    static START: LazyLock<Regex> =
        LazyLock::new(|| compile(r"[A-Za-z]{2}[0-9]{2}|[A-Z]{2}[ \x{A0}\x{2009}\x{202F}][0-9]{2}"));

    for candidate in START.find_iter(text) {
        let start = candidate.start();
        // It may stand right after a word, as in `KontoPL61`, but not inside a code or a hash.
        let left = before(text, start, 4);
        let new_word = left.ends_with(char::is_lowercase)
            && candidate.as_str().starts_with(|c: char| c.is_uppercase());
        if left.ends_with(is_word) && !new_word && !left.eq_ignore_ascii_case("iban") {
            continue;
        }
        if let Some(end) = iban_end(text, start) {
            found.push(Found {
                range: start..end,
                kind: Kind::Iban,
            });
        }
    }
}

/// With or without the country, as in `DE89 370` and `61 1090 1`.
fn unfinished_iban(line: &str) -> Option<usize> {
    static START: LazyLock<Regex> = LazyLock::new(|| {
        compile(
            r"(?-u:\b)(?:([A-Z]{2})[0-9]{2}\s?[0-9A-Z][0-9A-Z\s]{2,40}|[0-9]{2}(?:\s[0-9]{4}){1,5}\s[0-9]{1,4}\s?)$",
        )
    });
    let account = START.captures(line)?;
    if let Some(country) = account.get(1) {
        iban_length(country.as_str())?;
    } else if account[0].get(3..5).is_some_and(|c| c == "19" || c == "20") {
        // A date such as `22 2026 1`.
        return None;
    }
    Some(account.get(0)?.start())
}

fn iban_length(country: &str) -> Option<usize> {
    let mut countries = IBAN_LENGTHS.split(' ');
    let length = countries.find_map(|entry| entry.strip_prefix(country))?;
    length.parse().ok()
}

fn iban_end(text: &str, start: usize) -> Option<usize> {
    let country = text.get(start..start + 2)?.to_ascii_uppercase();
    let length = iban_length(&country)?;

    let mut compact = Vec::with_capacity(length);
    let mut end = start;
    let mut gap = 0;
    for (i, c) in text[start..].char_indices() {
        if c.is_ascii_alphanumeric() {
            if compact.len() == length {
                // Whatever follows directly makes it a longer number, unless it is a word.
                if gap == 0 && c.is_ascii_digit() {
                    return None;
                }
                break;
            }
            compact.push(c.to_ascii_uppercase() as u8);
            end = start + i + 1;
            gap = 0;
        } else if is_space(c) || is_dash(c) {
            gap += 1;
        } else if !is_invisible(c) {
            break;
        }
        if gap > 3 {
            break;
        }
    }

    // Accounts are mostly digits. This keeps out sentences that start with something like "NO12".
    let digits = compact.iter().filter(|c| c.is_ascii_digit()).count();
    let valid = compact.len() == length
        && digits * 2 >= length
        && mod_97(compact[4..].iter().chain(&compact[..4]).copied()) == 1;
    valid.then_some(end)
}

/// The remainder of an IBAN, given with its first four characters moved to the end.
fn mod_97(characters: impl Iterator<Item = u8>) -> u32 {
    characters.fold(0, |remainder, c| match c {
        b'0'..=b'9' => (remainder * 10 + u32::from(c - b'0')) % 97,
        _ => (remainder * 100 + u32::from(c - b'A') + 10) % 97,
    })
}

// ---- IP addresses ----

fn ip_addresses(text: &str, found: &mut Vec<Found>) {
    // Both patterns take in everything that could continue the address, so `1.2.3.4.5` is seen
    // whole and turned down.
    static V4: LazyLock<Regex> = LazyLock::new(|| compile(r"[0-9]+(?:\.[0-9]+){3,}"));
    static V6: LazyLock<Regex> =
        LazyLock::new(|| compile(r"[0-9A-Fa-f]*:[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*"));

    for candidate in V4.find_iter(text) {
        if is_private_v4(text, candidate.start(), candidate.as_str()) {
            found.push(Found {
                range: candidate.range(),
                kind: Kind::IpAddress,
            });
        }
    }
    for candidate in V6.find_iter(text) {
        if let Some(range) = private_v6(text, candidate.range()) {
            found.push(Found {
                range,
                kind: Kind::IpAddress,
            });
        }
    }
}

fn is_private_v4(text: &str, start: usize, value: &str) -> bool {
    // Version and section numbers can look the same, and only the text around tells them apart.
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        compile(
            r#"(?i)(?:^|[^\p{L}-])v(?:=?["']?)$|(?:^|[^\p{L}])(?:ver|version|wersj[aięe]|section)[_.:=\s"'-]{0,6}$|\.so\.$"#,
        )
    });
    static PRODUCT: LazyLock<Regex> = LazyLock::new(|| compile(r"\p{L}/?$"));

    let mut octets = [0; 4];
    let mut parts = value.split('.');
    for octet in &mut octets {
        let Some(Ok(part)) = parts.next().filter(|part| part.len() <= 3).map(str::parse) else {
            return false;
        };
        *octet = part;
    }
    let address = Ipv4Addr::from(octets);
    let context = before(text, start, 20);
    parts.next().is_none()
        && !address.is_loopback()
        && !address.is_unspecified()
        && !VERSION.is_match(context)
        && !text[start + value.len()..].starts_with('+')
        // Browsers call themselves `Chrome/120.0.0.0`.
        && !(octets[1..] == [0; 3] && PRODUCT.is_match(context))
}

fn private_v6(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let Range { mut start, mut end } = range;
    if text[..start].ends_with(is_word) {
        // It starts inside a word such as `ip6:`, which ends at the colon.
        start += text[start..end].find(':')? + 1;
    }
    if text[start..end].starts_with(':') && !text[start..end].starts_with("::") {
        start += 1;
    }
    end = start + text[start..end].trim_end_matches('.').len();
    if text[start..end].ends_with(':') && !text[start..end].ends_with("::") {
        end -= 1;
    }
    let value = &text[start..end];
    let address: Ipv6Addr = value.parse().ok()?;
    if text[end..].starts_with(is_word) || address.is_loopback() || address.is_unspecified() {
        return None;
    }
    if let Some(v4) = address.to_ipv4_mapped() {
        return (!v4.is_loopback() && !v4.is_unspecified()).then_some(start..end);
    }
    // Code is full of names such as `f32::add`, which are valid addresses. Short ones have to
    // start with a prefix that is in use.
    let in_use = matches!(
        address.segments()[0],
        0x64 | 0x2000..=0x3FFF | 0xFC00..=0xFDFF | 0xFE80..=0xFEFF | 0xFF00..=0xFFFF
    );
    let groups = value.split(':').filter(|group| !group.is_empty()).count();
    (in_use || groups >= 4).then_some(start..end)
}

// ---- Numbers that are still being typed ----
//
// Without the last digit there is no checksum, so these go by how a number starts and how it is
// grouped. They ask for enough digits that prices, years and dates stay out.

/// The digits at the end of the line and where they start, unless they are part of a word, a sum
/// or a fraction.
fn last_digits(line: &str) -> Option<(usize, &str)> {
    let start = line
        .trim_end_matches(|c: char| c.is_ascii_digit() || is_space(c) || is_dash(c))
        .len();
    let number = line[start..].trim_start_matches(|c| is_space(c) || is_dash(c));
    let start = line.len() - number.len();
    let left = line[..start].chars().next_back();
    let alone = left.is_none_or(|c| !is_word(c) && !".,:+/#$".contains(c));
    (alone && !number.is_empty()).then_some((start, number))
}

fn unfinished_card(line: &str) -> Option<usize> {
    let (start, number) = last_digits(line)?;
    let groups: Vec<&str> = number
        .split(|c| is_space(c) || is_dash(c))
        .filter(|group| !group.is_empty())
        .collect();
    let first: u32 = groups.first()?.get(..2)?.parse().ok()?;
    // American Express goes on with six digits.
    let second = if matches!(first, 34 | 37) { 6 } else { 4 };
    let issued = matches!(first, 22..=27 | 30 | 34..=69);
    let (last, full) = groups.split_last()?;
    let grouped = full
        .iter()
        .enumerate()
        .all(|(i, group)| group.len() == if i == 1 { second } else { 4 })
        && last.len() <= if full.len() == 1 { second } else { 4 };
    let enough = if full.is_empty() {
        last.len() >= 8
    } else {
        grouped
    };
    (issued && enough).then_some(start)
}

fn unfinished_phone(line: &str) -> Option<usize> {
    // An international number, one after a word such as "tel", or two full groups of three.
    static START: LazyLock<Regex> = LazyLock::new(|| {
        compile(
            r"(?:^|[^\w)+])(?P<plus>\+[1-9](?:[\s().-]*[0-9]){3,14}[\s().-]*)$|(?:^|[^\w.,:+/#$-])(?P<groups>\(?[1-9][0-9]{2}\)?[\s.-][0-9]{3}[\s.-][0-9]{1,4})$",
        )
    });
    if let Some(number) = START.captures(line) {
        let number = number.name("plus").or(number.name("groups"))?;
        return Some(number.start());
    }
    let (start, number) = last_digits(line)?;
    let word = PHONE_WORD.find_iter(before(line, start, 40)).last()?;
    let between = &before(line, start, 40)[word.end()..];
    let digits = number.chars().filter(char::is_ascii_digit).count();
    (digits >= 3 && !between.contains(|c: char| c.is_ascii_digit())).then_some(start)
}

/// A date of birth and at least two digits more.
fn unfinished_pesel(line: &str) -> Option<usize> {
    let (start, number) = last_digits(line)?;
    let is_number = number.bytes().all(|c| c.is_ascii_digit());
    if !is_number || !(8..11).contains(&number.len()) {
        return None;
    }
    let (month, day): (u32, u32) = (number[2..4].parse().ok()?, number[4..6].parse().ok()?);
    // `20261222` is a date itself.
    let date = number.len() == 8 && (number.starts_with("19") || number.starts_with("20"));
    let born = matches!(month, 1..=12 | 21..=32) && (1..=31).contains(&day);
    (born && !date).then_some(start)
}

// ---- Numbers made of digit groups ----

/// What stands between two groups of digits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gap {
    /// Nothing visible.
    None,
    Space,
    Dash,
    Dot,
    Slash,
    /// A bracket, with or without spaces.
    Bracket,
    /// Several characters, such as a dash between spaces or the spaces between columns.
    Wide,
}

/// `None` when the text ends a number.
fn gap(between: &str) -> Option<Gap> {
    let mut gap = Gap::None;
    let mut visible = 0;
    for c in between.chars().filter(|c| !is_invisible(*c)) {
        let next = match c {
            '.' | '\u{B7}' => Gap::Dot,
            '/' => Gap::Slash,
            '(' | ')' => Gap::Bracket,
            c if is_space(c) => Gap::Space,
            c if is_dash(c) => Gap::Dash,
            _ => return None,
        };
        gap = match (gap, next) {
            (Gap::None, next) => next,
            (Gap::Dot, _) | (_, Gap::Dot) => return None,
            (Gap::Bracket, _) | (_, Gap::Bracket) => Gap::Bracket,
            (Gap::Slash, Gap::Space) | (Gap::Space, Gap::Slash) => Gap::Slash,
            _ => Gap::Wide,
        };
        visible += 1;
        if visible > 4 {
            return None;
        }
    }
    Some(gap)
}

/// Digits with nothing visible between them.
struct Group {
    text: Range<usize>,
    /// Where its digits are in the run.
    digits: Range<usize>,
    /// What separates it from the group before.
    gap: Gap,
    /// Part of a number with a valid checksum.
    checked: bool,
}

/// Groups of digits with only separators between them.
struct Run<'a> {
    text: &'a str,
    digits: Vec<u8>,
    groups: Vec<Group>,
    /// Where the latest phone number ended, and how many digits it had.
    phone: Option<(usize, usize)>,
}

fn numbers(text: &str, found: &mut Vec<Found>) {
    // Dates and times are never part of a number, and would otherwise look like its first groups.
    static DATE_OR_TIME: LazyLock<Regex> = LazyLock::new(|| {
        compile(concat!(
            r"(?:19|20)[0-9]{2}[-./](?:1[0-2]|0?[1-9])[-./](?:3[01]|[12][0-9]|0?[1-9])",
            r"|(?:3[01]|[12][0-9]|0?[1-9])[-./](?:3[01]|[12][0-9]|0?[1-9])[-./](?:19|20)[0-9]{2}",
            r"|(?:2[0-3]|[01]?[0-9]):[0-5][0-9](?::[0-5][0-9](?:[.,][0-9]+)?)?",
        ))
    });
    let mut dates = DATE_OR_TIME
        .find_iter(text)
        .map(|date| date.range())
        .filter(|date| {
            let left = before(text, date.start, 2).as_bytes();
            let inside = left.len() == 2
                && left[0].is_ascii_digit()
                && matches!(left[1], b'-' | b'.' | b'/');
            !inside
                && !left
                    .last()
                    .is_some_and(|c| c.is_ascii_digit() || *c == b'+')
                && !text[date.end..].starts_with(|c: char| c.is_ascii_digit())
        })
        .peekable();

    let mut run = Run {
        text,
        digits: Vec::new(),
        groups: Vec::new(),
        phone: None,
    };
    for (at, c) in text.char_indices() {
        let Some(value) = digit(c) else { continue };
        while dates.next_if(|date| date.end <= at).is_some() {}
        if dates.peek().is_some_and(|date| date.start <= at) {
            run.finish(found);
            continue;
        }
        run.push(at..at + c.len_utf8(), value, found);
    }
    run.finish(found);
}

impl Run<'_> {
    fn push(&mut self, at: Range<usize>, value: u8, found: &mut Vec<Found>) {
        let gap = self
            .groups
            .last()
            .map(|last| gap(&self.text[last.text.end..at.start]));
        if gap == Some(None) {
            self.finish(found);
        }
        let place = self.digits.len();
        self.digits.push(value);
        match (gap.flatten(), self.groups.last_mut()) {
            (Some(Gap::None), Some(last)) => {
                last.text.end = at.end;
                last.digits.end = place + 1;
            }
            (gap, _) => self.groups.push(Group {
                text: at,
                digits: place..place + 1,
                gap: gap.unwrap_or(Gap::None),
                checked: false,
            }),
        }
    }

    /// Looks for numbers in the groups so far, then starts over.
    fn finish(&mut self, found: &mut Vec<Found>) {
        if self.digits.len() >= *PHONE_DIGITS.start() {
            self.find_checked(found);
            self.find_phones(found);
        }
        self.digits.clear();
        self.groups.clear();
    }

    fn digits(&self, first: usize, last: usize) -> &[u8] {
        &self.digits[self.groups[first].digits.start..self.groups[last].digits.end]
    }

    fn lengths(&self, first: usize, last: usize) -> impl Iterator<Item = usize> {
        self.groups[first..=last]
            .iter()
            .map(|group| group.digits.len())
    }

    /// Part of a longer hexadecimal string, such as a hash.
    fn in_hex(&self, first: usize, last: usize) -> bool {
        let left = before(self.text, self.groups[first].text.start, 64);
        let right = after(self.text, self.groups[last].text.end, 64);
        let left = left.rsplit(|c| !is_word(c)).next().unwrap_or("");
        let right = right.split(|c| !is_word(c)).next().unwrap_or("");
        let hex = |part: &str| part.bytes().all(|c| c.is_ascii_hexdigit());
        !(left.is_empty() && right.is_empty()) && hex(left.trim_start_matches("0x")) && hex(right)
    }

    // ---- Cards, PESEL numbers and Polish accounts ----

    /// Tries every row of groups, because a card's expiry date or the next column can follow it.
    fn find_checked(&mut self, found: &mut Vec<Found>) {
        for first in 0..self.groups.len() {
            for last in first..self.groups.len() {
                let count = self.digits(first, last).len();
                let split =
                    last > first && matches!(self.groups[last].gap, Gap::Slash | Gap::Bracket);
                if count > 26 || split {
                    break;
                }
                let kind = match count {
                    11 if self.is_pesel(first, last) => Kind::Pesel,
                    13..=19 if self.is_card(first, last) => Kind::PaymentCard,
                    26 if self.is_polish_account(first, last) => Kind::Iban,
                    _ => continue,
                };
                // The digits after a decimal point.
                let fraction = first == last && self.groups[first].gap == Gap::Dot;
                if fraction || self.in_hex(first, last) {
                    continue;
                }
                let range = self.groups[first].text.start..self.groups[last].text.end;
                found.push(Found { range, kind });
                for group in &mut self.groups[first..=last] {
                    group.checked = true;
                }
            }
        }
    }

    /// One in ten numbers passes the Luhn check, so timestamps and rows of small numbers have to
    /// be told apart by their first digits and by how they are grouped.
    fn is_card(&self, first: usize, last: usize) -> bool {
        static WORD: LazyLock<Regex> = LazyLock::new(|| {
            compile(r"(?i)\bcard|\bkart|\bvisa|mastercard|maestro|\bamex|american express")
        });
        let digits = self.digits(first, last);
        let sum: u32 = digits
            .iter()
            .rev()
            .enumerate()
            .map(|(i, digit)| match (i % 2, u32::from(*digit)) {
                (0, digit) => digit,
                (_, digit) if digit > 4 => digit * 2 - 9,
                (_, digit) => digit * 2,
            })
            .sum();
        if !sum.is_multiple_of(10) || digits.iter().all(|digit| *digit == digits[0]) {
            return false;
        }
        let issued = match (digits.len(), digits[0] * 10 + digits[1]) {
            // Maestro, Discover, UnionPay and RuPay.
            (_, 50 | 56..=58 | 60..=69) => true,
            (13 | 18 | 19, 40..=49) => true,
            (14..=19, 30 | 36 | 38 | 39) => true,
            (15, 10..=19 | 21 | 34 | 37) => true,
            (16, 22..=99) => true,
            (17..=19, 35 | 81 | 82) => true,
            _ => false,
        };
        // Fours with a shorter end, or 4-6-5 and 4-6-4 as on American Express and Diners Club.
        let lengths: Vec<usize> = self.lengths(first, last).collect();
        let grouped = match lengths[..] {
            [_] => true,
            [4, 6, 4 | 5] => digits[0] == 3,
            [ref fours @ .., end] => fours.iter().all(|length| *length == 4) && end <= 4,
            [] => false,
        };
        issued && grouped || WORD.is_match(before(self.text, self.groups[first].text.start, 40))
    }

    fn is_pesel(&self, first: usize, last: usize) -> bool {
        static WORD: LazyLock<Regex> = LazyLock::new(|| compile("(?i)pesel"));

        let digits = self.digits(first, last);
        let sum: u32 = digits
            .iter()
            .zip([1, 3, 7, 9, 1, 3, 7, 9, 1, 3, 1])
            .map(|(digit, weight)| u32::from(*digit) * weight)
            .sum();
        let pair = |i: usize| u32::from(digits[i] * 10 + digits[i + 1]);
        // The month also says which century: 81 is January 1800, 1 is 1900 and 21 is 2000.
        // Nobody has a number from the later centuries yet.
        let (century, month) = match pair(2) {
            month @ 1..=12 => (1900, month),
            month @ 21..=32 => (2000, month - 20),
            month @ 81..=92 => (1800, month - 80),
            _ => return false,
        };
        let year: u32 = century + pair(0);
        let leap = year.is_multiple_of(4) && !year.is_multiple_of(100) || year.is_multiple_of(400);
        let days = match month {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        let usual = [&[11][..], &[6, 5], &[2, 2, 2, 5]]
            .iter()
            .any(|usual| self.lengths(first, last).eq(usual.iter().copied()));
        sum.is_multiple_of(10)
            && (1..=days).contains(&pair(4))
            && (usual || WORD.is_match(before(self.text, self.groups[first].text.start, 40)))
    }

    /// Polish banks show account numbers without the country code.
    fn is_polish_account(&self, first: usize, last: usize) -> bool {
        let digits = self.digits(first, last);
        let characters = digits[2..].iter().map(|digit| b'0' + digit);
        let check = digits[..2].iter().map(|digit| b'0' + digit);
        (first == last || self.lengths(first, last).eq([2, 4, 4, 4, 4, 4, 4]))
            && mod_97(characters.chain(*b"PL").chain(check)) == 1
    }

    // ---- Phone numbers ----
    //
    // Phone numbers have no checksum, so most long numbers on a screen could be one. A number
    // counts as a phone number when something about it says so:
    //
    // - a leading +, or the international 00;
    // - a leading 0 or an area code in brackets, because quantities have neither;
    // - digits grouped the way a country writes phone numbers, such as 501 234 567 or
    //   555-123-4567, as long as they are not cut out of a longer code or a row of a table;
    // - a word such as "tel" or "phone" just before it, or in brackets after it;
    // - its place in a list, right after another phone number.
    //
    // Everything else stays visible, including bare digits such as 501234567. They look the same
    // as order numbers, file sizes and timestamps, which are on every screen.

    fn find_phones(&mut self, found: &mut Vec<Found>) {
        let mut first = 0;
        while first < self.groups.len() {
            // Rows of zeros and ones are binary.
            let number = self
                .phone(first)
                .filter(|(_, last)| self.digits(first, *last).iter().any(|digit| *digit > 1));
            let Some((start, last)) = number else {
                first += 1;
                continue;
            };
            let end = self.groups[last].text.end;
            self.phone = Some((end, self.digits(first, last).len()));
            found.push(Found {
                range: start..end,
                kind: Kind::Phone,
            });
            first = last + 1;
        }
    }

    /// Where the phone number that starts with this group starts in the text, and its last group.
    fn phone(&self, first: usize) -> Option<(usize, usize)> {
        let start = self.groups[first].text.start;
        if first == 0
            && let Some(plus) = plus_before(self.text, start)
            && let Some(last) = self.international(first)
        {
            return Some((plus, last));
        }
        let bracket = self.text[..start].ends_with('(')
            && self
                .groups
                .get(first + 1)
                .is_some_and(|next| next.gap == Gap::Bracket);
        let outer = if bracket { start - 1 } else { start };
        self.national(first, outer, bracket)
            .or_else(|| self.announced(first))
            .map(|last| (outer, last))
    }

    /// The last group that keeps the number within `most` digits.
    fn longest(&self, first: usize, most: usize, joins: impl Fn(usize) -> bool) -> Option<usize> {
        let fits = |last: usize| self.digits(first, last).len() <= most;
        let more = (first + 1..self.groups.len()).take_while(|last| joins(*last) && fits(*last));
        fits(first).then(|| more.last().unwrap_or(first))
    }

    /// A number that follows a +.
    fn international(&self, first: usize) -> Option<usize> {
        let dotted = self
            .groups
            .get(first + 1)
            .is_some_and(|next| next.gap == Gap::Dot);
        let last = self.longest(first, *PHONE_DIGITS.end(), |last| {
            // Poland and North America have numbers of one length, so what follows is not theirs.
            let so_far = self.digits(first, last - 1);
            let complete = so_far.len() == 11 && matches!(so_far, [4, 8, ..] | [1, ..]);
            !complete && (!dotted || self.groups[last].gap == Gap::Dot)
        })?;
        let digits = self.digits(first, last);
        // Changes such as +12.345678 have a point too. Domain records write +48.501234567.
        let fewest = if dotted && last == first + 1 { 10 } else { 8 };
        (digits.len() >= fewest && digits[0] != 0).then_some(last)
    }

    /// A number written the way it is dialled inside its country.
    fn national(&self, first: usize, start: usize, bracket: bool) -> Option<usize> {
        let digits = &self.digits[self.groups[first].digits.clone()];
        let shaped = SHAPES.iter().find_map(|(lengths, leading)| {
            let last = first + lengths.len() - 1;
            let fits = last < self.groups.len()
                && leading.contains(&digits[0])
                && self.lengths(first, last).eq(lengths.iter().copied());
            fits.then_some(last)
        });
        let last = match (shaped, digits) {
            (Some(last), _) => last,
            (None, [0, 0, 1..=9, ..]) => self.dialled(first, 10..=16, 12..=15)?,
            (None, [0, 1..=9, ..]) => self.dialled(first, 9..=12, 10..=11)?,
            (None, [_, _] | [_, _, _]) if bracket => self.dialled(first, 9..=11, 0..=0)?,
            _ => return None,
        };
        let ok = self.evenly_separated(first, last)
            && self.stands_alone(first, last)
            && !self.counts_up(first, last)
            && !self.is_quantity(first, last)
            && !self.text[..start].ends_with(is_word)
            && !self.text[self.groups[last].text.end..].starts_with(is_word);
        ok.then_some(last)
    }

    /// As many groups as a dialled number can have. `bare` is for digits without any gaps.
    fn dialled(
        &self,
        first: usize,
        grouped: RangeInclusive<usize>,
        bare: RangeInclusive<usize>,
    ) -> Option<usize> {
        let last = self.longest(first, *grouped.end(), |last| {
            self.evenly_separated(first, last)
        })?;
        let allowed = if last == first { bare } else { grouped };
        // French numbers are five pairs. Other rows of pairs are lists, calendars and clocks.
        let pairs = self.lengths(first, last).all(|length| length == 2);
        // American postcodes, such as 02110-1301.
        if self.lengths(first, last).eq([5, 4]) && self.groups[last].gap == Gap::Dash {
            return None;
        }
        (allowed.contains(&self.digits(first, last).len()) && (!pairs || last - first == 4))
            .then_some(last)
    }

    /// Dots are used throughout or not at all, and a slash only after the area code.
    fn evenly_separated(&self, first: usize, last: usize) -> bool {
        let gaps = || self.groups[first + 1..=last].iter().map(|group| group.gap);
        let dots = gaps().filter(|gap| *gap == Gap::Dot).count();
        (dots == 0 || dots == last - first)
            && gaps().all(|gap| gap != Gap::Wide)
            && gaps().skip(1).all(|gap| gap != Gap::Slash)
    }

    /// Not cut out of a longer code or version, or out of a row with many numbers.
    fn stands_alone(&self, first: usize, last: usize) -> bool {
        let groups = &self.groups;
        // In 22 123 45 67-69 the dash is not one of its own separators, so nothing is cut.
        let joined = |gap: Gap| {
            matches!(gap, Gap::Dash | Gap::Dot)
                && (first == last
                    || groups[first + 1..=last]
                        .iter()
                        .any(|group| group.gap == gap))
        };
        let start = groups[first].text.start;
        let end = groups[last].text.end;

        let left_joined = match first {
            0 => {
                let left = before(self.text, start, 8);
                joined(Gap::Dash)
                    && left
                        .strip_suffix(is_dash)
                        .is_some_and(|rest| rest.ends_with(is_word))
            }
            _ => joined(groups[first].gap) && !groups[first - 1].checked,
        };
        let right_joined = match groups.get(last + 1) {
            None => {
                let right = after(self.text, end, 8);
                joined(Gap::Dash)
                    && right
                        .strip_prefix(is_dash)
                        .is_some_and(|rest| rest.starts_with(is_word))
            }
            Some(next) => joined(next.gap) && !next.checked,
        };
        let left = (1..=first)
            .rev()
            .take(3)
            .take_while(|i| groups[*i].gap == Gap::Space && !groups[*i - 1].checked);
        let right = groups[last + 1..]
            .iter()
            .take(3)
            .take_while(|group| group.gap == Gap::Space && !group.checked);
        !left_joined && !right_joined && left.count() + right.count() <= 2
    }

    /// Axis labels, page numbers and calendar rows, such as 100 200 300 or 101 102 103, and rows
    /// that end in two years.
    fn counts_up(&self, first: usize, last: usize) -> bool {
        let value = |group: usize| {
            let digits = self.digits(group, group).iter();
            digits.fold(0_i64, |value, digit| value * 10 + i64::from(*digit))
        };
        if last - first < 2 {
            return false;
        }
        if last - first == 2 && self.are_years(last - 1, last) {
            return true;
        }
        let length = self.groups[first].digits.len();
        let step = value(last) - value(last - 1);
        self.lengths(first, last).all(|other| other == length)
            && (first..last).all(|group| value(group + 1) - value(group) == step)
            && step > 0
            && (step <= 10 || step % 50 == 0)
    }

    fn are_years(&self, first: usize, last: usize) -> bool {
        (first..=last).all(|group| matches!(self.digits(group, group), [1, 9, _, _] | [2, 0, _, _]))
    }

    /// Nine digits in threes are also how many countries write large numbers.
    fn is_quantity(&self, first: usize, last: usize) -> bool {
        static UNIT_AFTER: LazyLock<Regex> = LazyLock::new(|| {
            compile(concat!(
                r"^(?:[.,][0-9]{1,2})?\s?(?:[$€£¥%]|(?:zł|PLN|EUR|USD|GBP|CHF|[kKMGT]?i?B|bytes?",
                r"|bajt\p{L}*|views|wyświetle\p{L}*|odsłon\p{L}*|vues|Aufrufe)\b)\s*(?:$|[^\s0-9])",
            ))
        });
        static CURRENCY_BEFORE: LazyLock<Regex> =
            LazyLock::new(|| compile(r"(?:^|[^\s0-9])\s*(?:[$€£¥]|\b(?:PLN|EUR|USD|GBP|CHF))\s?$"));
        let groups = &self.groups;
        let thousands = groups[first + 1..=last]
            .iter()
            .all(|group| group.digits.len() == 3 && matches!(group.gap, Gap::Space | Gap::Dot));
        if last - first < 2 || !thousands || self.digits(first, last)[0] == 0 {
            return false;
        }
        let spaced = groups[last].gap == Gap::Space;
        let goes_on = groups
            .get(last + 1)
            .is_some_and(|next| next.gap == Gap::Space && next.digits.len() == 3);
        let began_earlier = first > 0
            && groups[first].gap == Gap::Space
            && matches!(groups[first - 1].digits.len(), 1 | 3);
        spaced && (goes_on || began_earlier)
            || UNIT_AFTER.is_match(after(self.text, groups[last].text.end, 24))
            || CURRENCY_BEFORE.is_match(before(self.text, groups[first].text.start, 16))
    }

    /// A number introduced by a word, or listed right after another phone number.
    fn announced(&self, first: usize) -> Option<usize> {
        let last = self.longest(first, *PHONE_DIGITS.end(), |_| true)?;
        let count = self.digits(first, last).len();
        if count < *PHONE_DIGITS.start() || self.are_years(first, last) {
            return None;
        }
        let start = self.groups[first].text.start;
        let end = self.groups[last].text.end;

        let listed = self.phone.is_some_and(|(previous, digits)| {
            let between = &self.text[previous..start];
            let mut words = between
                .split(|c: char| !c.is_alphanumeric())
                .filter(|word| !word.is_empty());
            between.len() <= 8
                && words
                    .all(|word| ["or", "and", "lub", "i", "oraz", "oder", "und"].contains(&word))
                && (digits == count
                    || !between
                        .chars()
                        .all(|c| c.is_whitespace() || is_invisible(c)))
        });
        // With more digits in between, the word belongs to those.
        let near = self.groups[first].digits.start < 5;
        let left = if near {
            before(self.text, start, 40)
        } else {
            ""
        };
        let word = PHONE_WORD.find_iter(left).last().is_some_and(|word| {
            let between = &left[word.end()..];
            between.chars().filter(|c| digit(*c).is_some()).count() < 5
                && (between.is_empty() || !between.ends_with(char::is_alphanumeric))
        });
        let glued = self.text[..start].ends_with(is_word);
        // An x starts an extension. Other letters make it a code, or a number in a program.
        let runs_on = self.text[end..].starts_with(|c| is_word(c) && c != 'x');
        let follows = !glued && PHONE_WORD_AFTER.is_match(after(self.text, end, 24));
        ((listed && !glued || word || follows) && !runs_on && !self.in_hex(first, last))
            .then_some(last)
    }
}

/// How many digits a phone number can have, with its country code.
const PHONE_DIGITS: RangeInclusive<usize> = 7..=15;

/// How countries group phone numbers that have no leading zero, and the digits they start with.
const SHAPES: &[(&[usize], &[u8])] = &[
    // Poland, Spain, Czechia and Portugal, then the same with a country code.
    (&[3, 3, 3], &[1, 2, 3, 4, 5, 6, 7, 8, 9]),
    (&[2, 3, 3, 3], &[1, 2, 3, 4, 5, 6, 7, 8, 9]),
    // Polish landlines, also with a country code or the old leading zero.
    (&[2, 3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9]),
    (&[2, 2, 3, 2, 2], &[4]),
    (&[1, 2, 3, 2, 2], &[0]),
    // Spain.
    (&[3, 2, 2, 2], &[6, 7, 8, 9]),
    // North America.
    (&[3, 3, 4], &[2, 3, 4, 5, 6, 7, 8, 9]),
    (&[1, 3, 3, 4], &[1]),
    // Russia and Turkey.
    (&[3, 3, 2, 2], &[2, 3, 4, 5, 6, 7, 8, 9]),
    (&[1, 3, 3, 2, 2], &[7, 8]),
    // Brazil, Mexico, Hungary and China.
    (&[2, 5, 4], &[1, 2, 3, 4, 5, 6, 7, 8, 9]),
    (&[2, 4, 4], &[1, 2, 3, 4, 5, 6, 7, 8, 9]),
    (&[2, 3, 4], &[1, 2, 3, 4, 5, 6, 7, 8, 9]),
    (&[3, 4, 4], &[1]),
];

static PHONE_WORD: LazyLock<Regex> = LazyLock::new(|| {
    compile(concat!(
        r"(?i)phone|t[eé]l[eé]fon|mobile|mobil(?:\b|n)|whatsapp|komórk|komork|dzwoń|dzwon|m[oó]vil|kontakt|contact",
        r"|телефон|電話|电话|手机|전화",
        r"|(?:\b|_)(?:t[eé]l|mob|cell|kom|sms|fax|faks|handy|gsm|тел|моб)(?:\b|_)",
        // Programs have calls too, so nothing else may stand between this word and the number.
        r"|\bcall(?:\s(?:me|us|at|on|now))*[^\p{L}]*$",
    ))
});

/// As in `501234567 (mobile)`. Without the punctuation it would count things, as in
/// `1234567 mobile users`.
static PHONE_WORD_AFTER: LazyLock<Regex> = LazyLock::new(|| {
    compile(concat!(
        r"(?i)^\s?[(\[–—-]\s?",
        r"(?:t[eé]l|mob|cell|kom|sms|fax|faks|gsm|phone|mobile|t[eé]l[eé]fon|whatsapp)\b",
    ))
});

/// Where a + in front of a number stands. `2+12345678` is a sum.
fn plus_before(text: &str, start: usize) -> Option<usize> {
    let tight = text[..start].trim_end_matches(|c| c == '(' || is_invisible(c));
    let loose = tight.trim_end_matches(is_space);
    // `%2B` is how links write it.
    let sign = loose
        .strip_suffix(['+', '\u{FF0B}'])
        .or_else(|| loose.strip_suffix("%2B"))?;
    let sum = if loose.len() == tight.len() {
        sign.ends_with(|c: char| c.is_numeric() || c == ')')
    } else {
        sign.trim_end_matches(is_space)
            .ends_with(|c| is_word(c) || c == ')')
    };
    (!sum).then_some(sign.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(Kind, &str)> {
        let mut found = find(text);
        found.sort_by_key(|f| (f.range.start, f.range.end));
        found
            .into_iter()
            .map(|f| (f.kind, &text[f.range]))
            .collect()
    }

    /// Each text holds one secret of this kind, given as the part that has to be found.
    fn assert_finds(kind: Kind, cases: &[(&str, &str)]) {
        for (text, part) in cases {
            assert!(
                kinds(text).contains(&(kind, *part)),
                "{part:?} in {text:?} gave {:?}",
                kinds(text)
            );
        }
    }

    fn assert_nothing(cases: &[&str]) {
        for text in cases {
            assert_eq!(kinds(text), [], "{text:?}");
        }
    }

    #[test]
    fn finds_email_addresses() {
        assert_finds(
            Kind::Email,
            &[
                (
                    "Pisz: jan.kowalski@example.com.",
                    "jan.kowalski@example.com",
                ),
                ("jan+faktury@example.com", "jan+faktury@example.com"),
                ("łukasz.żółć@przykład.pl", "łukasz.żółć@przykład.pl"),
                (
                    "o'brien@mail.dept.example.photography",
                    "o'brien@mail.dept.example.photography",
                ),
                ("EMAIL='jan@example.com'", "jan@example.com"),
                ("?email=jan%40example.com&page=2", "jan%40example.com"),
                // Pages put zero-width spaces into long addresses so they can wrap.
                ("jan@\u{200B}example.com", "jan@\u{200B}example.com"),
            ],
        );
        assert_nothing(&[
            "logo@2x.png",
            "+@app.route(\"/\")",
            "react@18.2.0",
            "root@localhost",
            "git@github.com:pc-style/stream-guard.git",
        ]);
    }

    #[test]
    fn finds_phone_numbers_that_look_like_phone_numbers() {
        assert_finds(
            Kind::Phone,
            &[
                ("+48 123 456 789", "+48 123 456 789"),
                (
                    "+48\u{A0}123\u{2009}456\u{202F}789",
                    "+48\u{A0}123\u{2009}456\u{202F}789",
                ),
                ("+48–123–456–789", "+48–123–456–789"),
                ("+48501234567", "+48501234567"),
                ("+1 (555) 123-4567", "+1 (555) 123-4567"),
                ("0048 501 234 567", "0048 501 234 567"),
                ("501 234 567", "501 234 567"),
                ("555.123.4567", "555.123.4567"),
                ("(22) 123 45 67", "(22) 123 45 67"),
                ("22 123 45 67-69", "22 123 45 67"),
                ("01 23 45 67 89", "01 23 45 67 89"),
                ("07700 900123", "07700 900123"),
                // Other columns of the same row.
                ("2026-12-22 10:30 501 234 567 34", "501 234 567"),
                ("120 PLN 501 234 567 PLN 80", "501 234 567"),
            ],
        );
    }

    #[test]
    fn finds_bare_digits_only_next_to_a_phone_word_or_another_phone_number() {
        assert_finds(
            Kind::Phone,
            &[
                ("tel. 501234567", "501234567"),
                ("Phone:\n501234567", "501234567"),
                ("\"phone_number\": \"501234567\"", "501234567"),
                ("501234567 (mobile)", "501234567"),
                ("tel. 501234567, 602345678", "602345678"),
                ("tel. 501234567 602345678", "602345678"),
                ("tel. 501234567 lub 602345678", "602345678"),
            ],
        );
        assert_nothing(&[
            "501234567",
            "hotel 501234567",
            "order 501234567",
            "501234567 users",
        ]);
        // The word belongs to the number right after it.
        assert_eq!(
            kinds("tel. +48 501 234 567, build 1734825600"),
            [(Kind::Phone, "+48 501 234 567")]
        );
    }

    #[test]
    fn leaves_ordinary_digits_visible() {
        assert_nothing(&[
            "2026-12-22 10:30:45.123 22.12.2026 12/22/2026",
            "01-12-2026 15 orders",
            "1734825600 1734825600000 20261222103045",
            "120.0.6099.109 v1.20.300 10.0.19045.3803",
            "123 456 789 bytes",
            "123.456.789 €",
            "$ 123 456 789",
            "1 234 567 890",
            "1,234,567,890",
            "100 200 300",
            "101 102 103",
            "120 340 560 780 900",
            "12 2025 2026",
            "ORD-123-456-789",
            "6bf8ce81234567890123456789012345678901ab",
            "550e8400-e29b-41d4-a716-446655440000",
            "MA 02110-1301",
            "+12.345678 2+12345678",
            "0.4242424242424242",
        ]);
    }

    #[test]
    fn finds_payment_cards_with_a_valid_luhn_sum() {
        assert_finds(
            Kind::PaymentCard,
            &[
                ("4242424242424242", "4242424242424242"),
                ("4242-4242-4242-4242", "4242-4242-4242-4242"),
                (
                    "4242\u{A0}4242\u{A0}4242\u{A0}4242",
                    "4242\u{A0}4242\u{A0}4242\u{A0}4242",
                ),
                ("3782 822463 10005", "3782 822463 10005"),
                // With a row number before it, and the expiry date and code after it.
                ("5 4242 4242 4242 4242 12 28 123", "4242 4242 4242 4242"),
            ],
        );
        // The second is a timestamp in milliseconds that happens to have a valid sum.
        assert_nothing(&[
            "4242 4242 4242 4243",
            "1734825600003",
            "0000 0000 0000 0000",
        ]);
    }

    #[test]
    fn finds_pesel_numbers_with_a_valid_checksum_and_birth_date() {
        assert_finds(
            Kind::Pesel,
            &[
                ("PESEL44051401458", "44051401458"),
                ("440514 01458", "440514 01458"),
                // Born on 8 July 2002, and on 29 February 1944.
                ("02270803624", "02270803624"),
                ("44022912347", "44022912347"),
            ],
        );
        // A wrong checksum, 29 February 1943, and a digit too many.
        assert_nothing(&["44051401459", "43022912340", "144051401458"]);
    }

    #[test]
    fn finds_ibans_with_a_valid_checksum_and_length() {
        assert_finds(
            Kind::Iban,
            &[
                (
                    "PL61 1090 1014 0000 0712 1981 2874",
                    "PL61 1090 1014 0000 0712 1981 2874",
                ),
                (
                    "KontoPL61109010140000071219812874",
                    "PL61109010140000071219812874",
                ),
                (
                    "de89\u{A0}3704\u{A0}0044\u{A0}0532\u{A0}0130\u{A0}00 BIC",
                    "de89\u{A0}3704\u{A0}0044\u{A0}0532\u{A0}0130\u{A0}00",
                ),
                ("GB82 WEST 1234 5698 7654 32", "GB82 WEST 1234 5698 7654 32"),
                // Polish banks leave out the country.
                (
                    "61 1090 1014 0000 0712 1981 2874",
                    "61 1090 1014 0000 0712 1981 2874",
                ),
            ],
        );
        // A wrong checksum, then right ones with a digit too many and for a country without IBANs.
        assert_nothing(&[
            "DE88370400440532013000",
            "DE543704004405320130001",
            "XX46370400440532013000",
        ]);
    }

    #[test]
    fn finds_ip_addresses_except_loopback() {
        assert_finds(
            Kind::IpAddress,
            &[
                ("Connect to 192.168.1.42.", "192.168.1.42"),
                ("ssh -v 10.0.0.5", "10.0.0.5"),
                ("[2001:db8::1]:443", "2001:db8::1"),
                ("IPv6:2001:db8::1", "2001:db8::1"),
                ("fe80::1%en0", "fe80::1"),
                (
                    "2001:0db8:85a3:0000:0000:8a2e:0370:7334",
                    "2001:0db8:85a3:0000:0000:8a2e:0370:7334",
                ),
            ],
        );
        assert_nothing(&[
            "127.0.0.1 0.0.0.0 ::1 :: ::ffff:127.0.0.1",
            "256.1.1.1 1.2.3 1.2.3.4.5",
            "version 1.2.3.4 Chrome/120.0.0.0",
            "std::fs f32::add 10:30:45 aa:bb:cc:dd:ee:ff",
        ]);
    }
}
