//! API keys, access tokens, private keys and passwords written next to their name.
//!
//! A string is never reported only because it looks random, because git hashes, checksums and
//! embedded images do too. It needs a known shape, a telling name or a private key around it.

use std::{ops::Range, sync::LazyLock};

use regex::Regex;

use super::{Found, Kind};

/// How far to look for the end of a value. It limits the work per hit, so a page full of near
/// misses can't slow detection down.
const REACH: usize = 1024;

/// The same for the parts of a login or an expression.
const SHORT_REACH: usize = 256;

pub(super) fn find(text: &str) -> Vec<Found> {
    let mut found = Vec::new();
    known_shapes(text, &mut found);
    named_values(text, &mut found);
    logins(text, &mut found);
    wrapped_rows(text, &mut found);
    key_blocks(text, &mut found);
    found
}

/// Where a key starts that `line` ends with, once its first letter after a known prefix is typed.
pub(super) fn unfinished(line: &str) -> Option<Found> {
    let mut found = None;
    for prefix in PREFIX.captures_iter(line) {
        let whole = prefix.get(0)?;
        let rest = &line[whole.end()..];
        let body = BODY.find(rest).map_or("", |body| body.as_str());
        // The others also start ordinary words, and are found as soon as they look random.
        let sure = prefix.name("clear").is_some() && !body.is_empty()
            || prefix.name("hook").is_some() && !body.is_empty()
            || prefix.name("aws").is_some() && body.len() >= 4 && is_constant(body)
            || prefix.name("jwt").is_some() && body.len() >= 6
            || prefix.name("vague").is_some() && body.len() >= 4 && !wordy(body);
        if sure && body.len() == rest.len() && starts_word(line, whole.start()) {
            found.get_or_insert(key(whole.start()..line.len()));
        }
    }
    found
}

fn pattern(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is a constant")
}

fn key(range: Range<usize>) -> Found {
    Found {
        range,
        kind: Kind::Key,
    }
}

// Keys with a known shape

/// What issuers put in front of the secret part.
static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?x)
        # Means a key whatever follows.
        (?P<clear>
            gh[oprsu]_ | github_pat_
          | gl(?:pat|oas|dt|rtr?|cbt|ptt|ft|imt|agent|soat|ffct|jsrt|wt)- | GR1348941
          | sk-(?:proj|svcacct|admin|None)- | sk-ant-(?:[a-z]{2,8}[0-9]{2}-)? | sk-or-v1-
          | AIza | GOCSPX- | ya29\.
          | [rs]k_(?:live|test|prod|org)_ | whsec_
          | xox[a-z]- | xoxe\.xox[bp]- | xapp-
          | pypi-AgE | cf(?:k|ut|at|oat)_ | bedrock-api-key-
          | live_[0-9]{4,12}_ | live_sub_
        )
        # Also starts ordinary words.
      | (?P<vague> sk- | npm_ | hf_ | api_org_ | SG\. | AQ\. | 1//0 | mfa\. | oauth: | ABSK )
        # An address that ends in the secret.
      | (?P<hook>
            hooks\.slack\.com/(?:services|workflows|triggers)/
          | discord(?:app)?\.com/api/(?:v[0-9]{1,2}/)?webhooks/[0-9]{5,20}/
        )
      | (?P<aws> AKIA | ASIA | ABIA | ACCA | A3T[A-Z0-9] )
      | (?P<jwt> eyJ )",
    )
});

/// The rest of a key. Keys shown shortened have dots, stars or bullets inside.
static BODY: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^(?:[A-Za-z0-9_+/=~-]|\.{3}|\.{1,2}[A-Za-z0-9_-]|%[0-9A-Fa-f]{2}|…|[*•]{3,})+")
});

/// Keys recognised by their whole layout.
static LAYOUT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?x)(?-u:\b)(?:
            # Discord bot: the bot's number in base64, a timestamp, the secret.
            (?:[MNO][DTjz][AEIMQUYcgk][w-z0-5]){5,6}[A-Za-z0-9]{0,3}
                \.[A-Za-z0-9_-]{5,7}\.[A-Za-z0-9_-]{8,}
            # Telegram bot
          | (?:bot)?[0-9]{6,12}:AA[A-Za-z0-9_-]{8,}
            # Twilio
          | SK[0-9a-f]{16,32}
            # Cloudflare origin CA
          | v1\.0-[0-9a-f]{24}-[0-9a-f]{8,}
            # The first row of an RSA, PKCS #8, EC, Ed25519 or OpenSSH private key, in case its
            # BEGIN line is missing. Certificates and public keys start differently.
          | (?:
                MII[A-P][A-Za-z0-9+/][AQgw]IBA[AD] | MI[GH][A-Za-z0-9+/]AgE[AB][BM]
              | MH[A-Za-z0-9+/]CAQEE | MC4CAQAwBQYDK2V | b3BlbnNzaC1rZXktdjE
                # A whole block encoded once more, as Kubernetes does: BEGIN, then PRIVATE, RSA,
                # EC, OPENSSH or ENCRYPTED
              | LS0tLS1CRUdJTiB(?:QUklWQVRF|SU0Eg|FQyBQ|PUEVOU1NI|FTkNSWVBU)
            )[A-Za-z0-9+/=]{8,}
        )",
    )
});

fn known_shapes(text: &str, found: &mut Vec<Found>) {
    let mut from = 0;
    while let Some(prefix) = PREFIX.captures_at(text, from) {
        let Some(whole) = prefix.get(0) else { break };
        from = whole.end();
        if !starts_word(text, whole.start()) {
            continue;
        }
        let rest = &text[from..];
        if prefix.name("aws").is_some() {
            let id = lead(rest, |c| c.is_ascii_uppercase() || c.is_ascii_digit());
            let ends = !rest[id.len()..].starts_with(|c: char| c.is_ascii_lowercase() || c == '_');
            let sure = id.len() >= 16 || whole.as_str() == "AKIA" || has_digit(id);
            if ends && id.len() >= 8 && sure {
                from += id.len();
                found.push(key(whole.start()..from));
            }
            continue;
        }
        let body = BODY.find(rest).map_or("", |body| body.as_str());
        // Nothing inside a rejected body can be a key either, so the search goes on after it.
        from += body.len();
        let mut runs = body.split(|c: char| !c.is_ascii_alphanumeric());
        let secret = if prefix.name("jwt").is_some() {
            is_jwt(body)
        } else if prefix.name("vague").is_some() {
            runs.any(|run| {
                let capitals = run.chars().filter(char::is_ascii_uppercase).count();
                let mixed = (1..run.len()).contains(&capitals);
                run.len() >= 20 && varied(run)
                    || run.len() >= if mixed { 8 } else { 16 } && !wordy(run)
                    || run.len() >= 8 && mixed && capitals * 3 >= run.len()
            })
        } else {
            // `ghp_your_token_here` is no key, but one cut off after a few letters is.
            let cased = body
                .as_bytes()
                .windows(2)
                .any(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase());
            body.chars().filter(char::is_ascii_alphanumeric).count() >= 8
                && varied(body)
                && !stands_in(body)
                && !names_secret(body, Class::Secret, true)
                && (cased || !wordy(body) || runs.any(|run| run.len() >= 20))
        };
        if secret {
            let hook = prefix.name("hook").is_some();
            let start = if hook { whole.end() } else { whole.start() };
            found.push(key(start..from));
        }
    }

    found.extend(LAYOUT.find_iter(text).map(|layout| key(layout.range())));

    // OpenAI puts this in the middle of its keys, so it gives away a key whose start is scrolled
    // out of view.
    let mut from = 0;
    while let Some(at) = text[from..].find("T3BlbkFJ") {
        let token = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        let before = &text[from..from + at];
        let start = from + before.trim_end_matches(token).len();
        from += at + lead(&text[from + at..], token).len();
        if from - start >= 16 {
            found.push(key(start..from));
        }
    }
}

/// `body` follows the `eyJ` that starts any JSON object in base64, source maps included. A token
/// also has dots, or starts with one of the usual header fields.
fn is_jwt(body: &str) -> bool {
    const HEADERS: &str = "hbGci 0eXAi raWQi 4NX qa3Ui lbmMi jdHki";
    let dotted = |(head, rest): (&str, &str)| head.len() >= 10 && rest.len() >= 8;
    body.split_once('.').is_some_and(dotted)
        || body.len() >= 16 && HEADERS.split(' ').any(|start| body.starts_with(start))
}

/// A key also starts after a line break written as `\n`, as in JSON.
fn starts_word(text: &str, at: usize) -> bool {
    let before = &text.as_bytes()[..at];
    match before {
        [.., b'\\', b'n' | b'r' | b't'] | [.., b'%', b'0'..=b'9', b'A'..=b'F' | b'0'..=b'9'] => {
            true
        }
        [.., last] => !last.is_ascii_alphanumeric(),
        [] => true,
    }
}

/// Terminals break a long key at the window's edge. Its other rows carry nothing recognisable, so
/// they are covered for as long as they look like more of the same key.
fn wrapped_rows(text: &str, found: &mut Vec<Found>) {
    const FULL_ROW: usize = 40;
    let keys = found.iter().filter(|found| found.kind == Kind::Key);
    let mut ends: Vec<usize> = keys.map(|found| found.range.end).collect();
    ends.sort_unstable();
    let mut done = 0;
    for mut end in ends {
        while end > done && end >= FULL_ROW {
            done = end;
            let row = &text.as_bytes()[end - FULL_ROW..end];
            let Some(start) = line_break(&text[end..]).map(|len| end + len) else {
                break;
            };
            let more = lead(&text[start..], |c| {
                c.is_ascii_alphanumeric() || "_-.+/=".contains(c)
            });
            end = start + more.len();
            let ends_well = text[end..]
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || "\"'`,;)".contains(c));
            if row.contains(&b'\n') || more.len() < 8 || wordy(more) || !ends_well {
                break;
            }
            found.push(key(start..end));
        }
    }
}

// Private key blocks

static MARKER: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"-{4,5} ?(?:(?P<begin>BEGIN)|END) (?:[A-Z0-9]{1,12} ){0,4}PRIVATE KEY(?: BLOCK)?(?: ?-{1,5})?",
    )
});

/// A line of base64, perhaps with quotes, comment signs or a line number around it.
static ROW: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"^(?:\s*[0-9]{1,5}[\s|:]+)?[\s"'`>|*#-]*(?:[/+]+\s+)?([A-Za-z0-9+/=]+)(?:\\[nr])*[\s"'`,+|.…\\]*$"#,
    )
});

/// A key on the line of its marker, where line breaks are spaces or written as `\n`.
static ONE_LINE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"^(?:\s|\\+[nr]?)*([^"'`]*?)(?:\s|\\+[nr]?)*(?:["'`]|$)"#));

/// Covers the rows of a key, not its BEGIN and END lines.
fn key_blocks(text: &str, found: &mut Vec<Found>) {
    if !text.contains("PRIVATE KEY") {
        return;
    }
    // Rows seen since BEGIN. Without a BEGIN line they are kept in case an END line follows,
    // because the start of the key may be scrolled out of view.
    let mut rows = Vec::new();
    let mut open = false;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let mut rest = at..at + line.len();
        for marker in MARKER.captures_iter(line) {
            let Some(whole) = marker.get(0) else { continue };
            let before = rest.start..at + whole.start();
            rest.start = at + whole.end();
            if marker.name("begin").is_some() {
                rows.clear();
                open = true;
            } else {
                if before.start > at {
                    found.extend(one_line_key(text, before));
                } else {
                    // Not just a line number
                    rows.extend(row(text, before).filter(|row| row.range.len() >= 4));
                }
                keep_key(&mut rows, found);
                open = false;
            }
        }
        let marked = rest.start > at;
        at = rest.end;
        if marked {
            // The key may go on right after BEGIN, up to the window's edge.
            if open {
                found.extend(one_line_key(text, rest));
            }
        } else if let Some(row) = row(text, rest) {
            rows.push(row);
        } else if line.contains(char::is_alphanumeric) && !line.contains(": ") {
            if open {
                keep_key(&mut rows, found);
            }
            rows.clear();
            open = false;
        }
    }
    if open {
        keep_key(&mut rows, found);
    }
}

fn row(text: &str, line: Range<usize>) -> Option<Found> {
    let base64 = ROW.captures(&text[line.clone()])?.get(1)?;
    Some(key(line.start + base64.start()..line.start + base64.end()))
}

fn one_line_key(text: &str, part: Range<usize>) -> Option<Found> {
    let base64 = ONE_LINE.captures(&text[part.clone()])?.get(1)?;
    let mut runs = base64.as_str().split([' ', '\\']);
    runs.any(|run| run.len() >= 16)
        .then(|| key(part.start + base64.start()..part.start + base64.end()))
}

/// Moves the rows to `found`. Code that handles keys has their markers too, but only short words
/// around them.
fn keep_key(rows: &mut Vec<Found>, found: &mut Vec<Found>) {
    if rows.iter().any(|row| row.range.len() >= 16) {
        found.append(rows);
    }
    rows.clear();
}

// Values assigned to a telling name

static NAME: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)passw(?:or)?d|passphrase|passcode|pass|pwd|pw|secret|credential|token|auth|bearer|key|sess(?:ion|id)|cookie|identified by|has(?:ł|l)o",
    )
});

/// How telling a name is.
#[derive(Clone, Copy, PartialEq)]
enum Class {
    /// Any word can be a password.
    Password,
    /// Names a secret and nothing else, such as `client_secret` or `api_key`.
    Secret,
    /// `token` and `auth` also appear in ordinary code, so the value must look like one.
    Token,
    /// Often something else, such as `cache_key`, so only a long random value counts.
    Weak,
    Cookie,
}

const PASSWORDS: &str = "password passwd passphrase passcode pwd identifiedby hasło haslo";

const SECRETS: &str = "secret apikey accesskey secretkey privatekey authkey encryptionkey \
    signingkey masterkey streamkey accountkey sharedkey servicekey clientkey appkey adminkey \
    licensekey deploykey webhookkey subscriptionkey";

const TOKENS: &str = "token auth authorization bearer";

/// Endings that leave a name as telling as it was, as in `DB_PASSWORD_PROD`.
const NEUTRAL: &str = "confirmation confirm repeat old new current production prod dev test \
    staging live value base64 base";

/// Endings that make a name mean several secrets or something about one.
const ABOUT: &str = "passwords secrets credentials tokens keys file path dir url uri name id type \
    length len min max size count limit age policy expiry timeout ttl days hash salt rounds \
    attempts enabled required";

/// Reads the name in `text[name]`, which holds one of the words in [`NAME`].
fn classify(text: &str, name: &Range<usize>) -> Option<Class> {
    let before = &text[..name.start];
    let name = &text[name.clone()];
    let mut flat = flatten(name);
    // On screen, "API key" is two words.
    if flat == "key"
        && let Some(before) = before.strip_suffix(' ')
    {
        let words = before.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        flat.insert_str(0, &before[words.len()..].to_ascii_lowercase());
    }
    let mut core = flat.trim_end_matches(|c: char| c.is_ascii_digit());
    while let Some(rest) = NEUTRAL
        .split(' ')
        .find_map(|ending| core.strip_suffix(ending))
    {
        core = rest.trim_end_matches(|c: char| c.is_ascii_digit());
    }

    if ends_with_any(core, "publickey publishablekey pubkey") {
        return None;
    }
    if ends_with_any(core, PASSWORDS) || names_pass(name, core) {
        return Some(Class::Password);
    }
    if ends_with_any(core, SECRETS) {
        return Some(Class::Secret);
    }
    if ends_with_any(core, TOKENS) {
        return Some(Class::Token);
    }
    if core.ends_with("cookie") {
        return Some(Class::Cookie);
    }
    let contains = |words: &str| words.split(' ').any(|word| core.contains(word));
    // `PASSWORD_REDIS`, `API_KEY_ACME`: only environment variables put more words after the name.
    if is_constant(name) && !ends_with_any(core, ABOUT) {
        if contains(PASSWORDS) {
            return Some(Class::Password);
        }
        if contains(SECRETS) || core.contains("token") {
            return Some(Class::Token);
        }
    }
    let own_key = core == "key" || ends_with_any(name, "_key -key Key _KEY -KEY");
    let session = ends_with_any(core, "session sessionid sessid");
    (own_key || session || contains(PASSWORDS) || contains(SECRETS) || core.contains("token"))
        .then_some(Class::Weak)
}

/// `pass` and `pw` also end other names, such as `render_pass`.
fn names_pass(name: &str, core: &str) -> bool {
    const OWNERS: &str =
        "db database user root admin my auth login smtp mail email ftp ssh require redis";
    let name = name.trim_end_matches(|c: char| c.is_ascii_digit());
    is_constant(name) && ends_with_any(name, "_PASS _PW")
        || core
            .strip_suffix("pass")
            .or_else(|| core.strip_suffix("pw"))
            .is_some_and(|owner| owner.is_empty() || is_listed(OWNERS, owner))
}

/// How a value follows its name.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Link {
    /// `NAME=value`, as in shells, .env files and query strings.
    Tight,
    /// `name = value`
    Equals,
    /// `name: value`
    Colon,
    /// `--name value`
    Flag,
    /// `<name>value</name>`
    Tag,
    /// `name == "value"` or `"name" => "value"`. Without quotes the value is an expression.
    Quoted,
    /// `PASSWORD 'value'`, as in SQL
    Beside,
    /// "the password is hunter2"
    Is,
    /// `name value` in tables, `"name", "value"`, or the value on the next line.
    Near,
}

/// `name="DB_PASSWORD" value="..."`, and the same in JSON or YAML.
static PAIR: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"^[\s,]{0,80}["']?(?i:value|content)["']?\s{0,8}[:=]"#));

/// What ties the name to the text after it, and where that text starts.
fn link(text: &str, name: &Range<usize>) -> Option<(Link, usize)> {
    let blank = |c: char| c == ' ' || c == '\t' || c == '\u{a0}';
    // `"name"`, `env["name"]`, `**name**`, `name?` and `name!`
    let closing = lead(&text[name.end..], |c| "\\\"'`]*?!".contains(c));
    let quoted = closing.contains(['"', '\'', '`']);
    let mut at = name.end + closing.len();
    let gap = lead(&text[at..], blank).len();
    at += gap;
    let rest = &text[at..];

    if (quoted || line_break(rest).is_some())
        && let Some(pair) = PAIR.find(rest)
    {
        at += pair.end();
        return Some((Link::Colon, at + lead(&text[at..], blank).len()));
    }

    const OPERATORS: [(&str, Link); 15] = [
        ("===", Link::Quoted),
        ("!==", Link::Quoted),
        ("==", Link::Quoted),
        ("!=", Link::Quoted),
        ("=>", Link::Quoted),
        ("||", Link::Quoted),
        ("??", Link::Quoted),
        (":=", Link::Equals),
        // A default in the shell: `${NAME:-value}`
        (":-", Link::Tight),
        ("=", Link::Equals),
        (":", Link::Colon),
        ("|", Link::Near),
        ("-", Link::Near),
        ("–", Link::Near),
        (",", Link::Near),
    ];
    let operator = OPERATORS.iter().find(|(sign, _)| rest.starts_with(sign));
    let (mut link, sign) = match operator {
        Some(_) if rest.starts_with("::") => return None,
        // "password - hunter2" is a note, `password-` is not.
        Some(("-" | "–", _)) if gap == 0 => return None,
        // Commas also separate parameters.
        Some((",", _)) if !quoted || !opens_string(&rest[1..]) => return None,
        Some((sign, link)) => (*link, sign.len()),
        None if text[..name.start].ends_with('<') => {
            let inside = lead(rest.strip_prefix('>')?, |c| c != '<' && c != '\n');
            if !rest[1 + inside.len()..].starts_with("</") {
                return None;
            }
            (Link::Tag, 1)
        }
        None if rest.starts_with('(') && gap == 0 && opens_string(&rest[1..]) => (Link::Near, 1),
        None if gap > 0 && text[name.clone()].starts_with('-') => (Link::Flag, 0),
        None if gap > 0 && rest.starts_with("is ") => (Link::Is, 3),
        None if gap > 0 && rest.starts_with("is: ") => (Link::Is, 4),
        None if gap > 0 && rest.starts_with(['"', '\'']) => (Link::Beside, 0),
        None if !quoted && (gap > 0 || line_break(rest).is_some()) => (Link::Near, 0),
        None => return None,
    };
    at += sign;
    let after = lead(&text[at..], blank).len();
    if link == Link::Equals && sign == 1 && gap + after == 0 {
        link = Link::Tight;
    }
    at += after;
    if let Some(len) = line_break(&text[at..]) {
        at += len;
        at += lead(&text[at..], blank).len();
        link = Link::Near;
    }
    // `**Password:** hunter2`
    if text[..name.start].ends_with('*') {
        at += lead(&text[at..], |c| c == '*' || blank(c)).len();
    }
    Some((link, at))
}

fn opens_string(text: &str) -> bool {
    text.trim_start_matches(' ').starts_with(['"', '\'', '`'])
}

struct Value<'t> {
    range: Range<usize>,
    text: &'t str,
    quoted: bool,
    /// Nothing but a comment follows on the line.
    last: bool,
    /// What comes after the value.
    next: &'t str,
}

/// The value that starts at `at`. `whole` keeps everything up to the next space, for places where
/// no code can follow.
fn value(text: &str, at: usize, whole: bool) -> Value<'_> {
    let rest = &text[at..];
    let mut value = quoted_value(text, at).unwrap_or_else(|| {
        let near = &rest[..rest.floor_char_boundary(REACH)];
        let end = match near.find(char::is_whitespace) {
            Some(end) => cut(&near[..end], whole),
            None => {
                let end = cut(near, whole);
                // Longer than the reach, so what follows belongs to it as well.
                if end == near.len() {
                    rest.find(char::is_whitespace).unwrap_or(rest.len())
                } else {
                    end
                }
            }
        };
        Value {
            range: at..at + end,
            text: &rest[..end],
            quoted: false,
            last: false,
            next: &rest[end..],
        }
    });
    let after = value.next.trim_start_matches([' ', '\t', '\u{a0}']);
    let cell = text[..at].trim_end().ends_with('|') && after.starts_with('|');
    value.last = line_ends(after) || after.starts_with('#') || after.starts_with("//") || cell;
    value
}

fn quoted_value(text: &str, at: usize) -> Option<Value<'_>> {
    let rest = &text[at..];
    // `b"..."`, `@"..."` and `\"...\"` inside another string
    let prefix = lead(rest, |c| c.is_ascii_alphabetic() || "@$\\".contains(c));
    let open = rest[prefix.len()..].chars().next()?;
    let close = match open {
        '"' | '\'' | '`' => open,
        '“' | '„' => '”',
        '‘' => '’',
        '«' => '»',
        _ => return None,
    };
    if prefix.len() > 2 {
        return None;
    }
    let inner = &rest[prefix.len() + open.len_utf8()..];
    // Without a closing quote, the window's edge cut the value off, or the quote closes a string
    // such as "Password: ".
    let mut end = inner.len();
    let mut chars = inner.char_indices();
    while let Some((i, c)) = chars.next() {
        let escaped_end = c == '\\' && prefix.ends_with('\\') && inner[i + 1..].starts_with(close);
        if c == close || c == '\n' || escaped_end {
            end = i;
            break;
        }
        if c == '\\' {
            chars.next();
        }
    }
    let after_string = inner.starts_with([',', ';', ')', ' '])
        || !inner[end..].starts_with(close) && inner.starts_with(['.', ':', '!', '?']);
    if after_string && !is_generated(&inner[..end]) {
        return None;
    }
    let start = at + rest.len() - inner.len();
    Some(Value {
        range: start..start + end,
        text: &inner[..end],
        quoted: true,
        last: false,
        next: &inner[end..],
    })
}

/// Where an unquoted value ends in `run`, which has no spaces.
fn cut(run: &str, whole: bool) -> usize {
    let generated = is_generated(run);
    let mut end = run.len();
    for (i, c) in run.char_indices() {
        let rest = &run[i + c.len_utf8()..];
        let ends = match c {
            // The quote closes a string around both name and value.
            '"' | '\'' | '`' => {
                rest.is_empty() || rest.starts_with([',', ';', ')', ']', '}', '>', '\\', '"', '\''])
            }
            '\\' => rest.starts_with(['"', '\'']),
            '<' => rest.starts_with('/'),
            // A bracket that opened before the name, as in Markdown links
            ')' if !generated => {
                !run[..i].contains('(')
                    && rest.starts_with([']', ')', '}', ',', ';', '.', '"', '\''])
            }
            ';' if !whole && !generated => {
                rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_alphabetic())
            }
            '&' | ',' | ';' if !whole => {
                let next = lead(rest, |c| is_name(c) || c == '.' || c == '"' || c == '\'');
                rest.is_empty() && !generated
                    || !next.is_empty() && rest[next.len()..].starts_with(['=', ':'])
            }
            _ => false,
        };
        if ends {
            end = i;
            break;
        }
    }
    let mut run = &run[..end];
    if generated {
        return end;
    }
    // Brackets that opened before the value
    while let Some(rest) = [('(', ')'), ('[', ']'), ('{', '}')]
        .iter()
        .find_map(|(open, close)| {
            run.strip_suffix(*close)
                .filter(|rest| !rest.contains(*open))
        })
        .or_else(|| run.strip_suffix(',').filter(|_| !whole))
    {
        run = rest;
    }
    run.len()
}

fn named_values(text: &str, found: &mut Vec<Found>) {
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(hit) = NAME.find_at(text, from) {
        let mut name = hit.range();
        while name.start > from
            && hit.start() - name.start < 64
            && is_name(bytes[name.start - 1] as char)
        {
            name.start -= 1;
        }
        name.end += lead(&text[name.end..], is_name).len();
        // `password->value`
        name.end -=
            text[hit.end()..name.end].len() - text[hit.end()..name.end].trim_end_matches('-').len();
        from = name.end;
        let Some((link, at)) = link(text, &name) else {
            continue;
        };
        let Some(class) = classify(text, &name) else {
            continue;
        };
        if let Some(range) = assigned(text, name, class, link, at) {
            from = from.max(range.end);
            let kind = match class {
                Class::Password => Kind::Password,
                _ => Kind::Key,
            };
            found.push(Found { range, kind });
        }
    }
}

/// The secret in what follows a name, if there is one.
fn assigned(
    text: &str,
    name: Range<usize>,
    class: Class,
    link: Link,
    at: usize,
) -> Option<Range<usize>> {
    let indent = text[..name.start].trim_end_matches([' ', '\t']);
    let starts_line = indent.is_empty() || indent.ends_with('\n');
    let name = &text[name];
    if class == Class::Cookie {
        return cookies(text, link, at);
    }
    let loose = matches!(link, Link::Beside | Link::Near | Link::Is);
    // "PASS login2.test.js", "identified by 0b0100"
    if loose && name.eq_ignore_ascii_case("pass")
        || link != Link::Beside && name.eq_ignore_ascii_case("identified by")
    {
        return None;
    }
    let constant = is_constant(name) && link == Link::Tight;
    // In the environment, `GITHUB_TOKEN` can't be a token of some language.
    let class = match class {
        Class::Token if constant && ends_with_any(&flatten(name), TOKENS) => Class::Secret,
        _ => class,
    };
    let mut value = value(text, at, constant);
    let mut scheme = false;
    if flatten(name).ends_with("authorization") {
        // `Basic dXNlcjpwYXNz`
        let word = lead(&text[value.range.start..], is_name);
        let after = value.range.start + word.len();
        if !word.is_empty() && text[after..].starts_with(' ') {
            scheme = true;
            if value.quoted {
                value.text = value.text[word.len()..].trim_start();
                value.range.start = value.range.end - value.text.len();
            } else {
                value = self::value(
                    text,
                    after + lead(&text[after..], |c| c == ' ').len(),
                    false,
                );
            }
        }
    }
    // `user, password = parse(line)`
    if link == Link::Equals && !value.quoted && !starts_line && !has_digit(value.text) {
        return literal_in_code(text, at, class);
    }
    let mixed = value.text.contains(|c: char| c.is_ascii_lowercase())
        && value.text.chars().skip(1).any(|c| c.is_ascii_uppercase());
    if holds_secret(class, link, constant, &value)
        || scheme && mixed && value.text.len() >= 8 && !stands_in(value.text)
    {
        return Some(value.range);
    }
    if class == Class::Password && link == Link::Colon && !value.quoted {
        let near = &text[at..text.floor_char_boundary(at + SHORT_REACH)];
        let line = lead(near, |c| c != '\n').trim_end();
        if is_passphrase(line) {
            return Some(at..at + line.len());
        }
    }
    let expression = matches!(link, Link::Tight | Link::Equals | Link::Colon);
    if expression && !value.quoted && class != Class::Weak {
        return literal_in_code(text, at, class);
    }
    None
}

/// What an unquoted value looks like when it is code: a call, an index, an operator or a path of
/// names.
static CODE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"(?x)
        ^[(\[{<&|=+*.,;:)\]}>?/-]
      | ^!+[A-Za-z_(]
      | [A-Za-z_][A-Za-z0-9_]*[!?]?[(\[]
      | => | -> | && | \|\| | :: | [!=]=[A-Za-z0-9"'] | \?\.
      | ^_*[uif](?:8|16|32|64|128)$ | ^[A-Z][0-9]{1,2}$ | ^0(?:[xX][0-9A-Fa-f]{1,16}|[bB][01]+)(?:[^A-Za-z0-9]|$)
      | ^[0-9][0-9_]*(?:[uif](?:8|16|32|64|128|size)|[uUlL]{1,3}|<<.*)$
      | ^[A-Za-z_$][A-Za-z0-9_$]*(?:[!?]?\.[A-Za-z_$][A-Za-z0-9_$]*)+[!?;]*$
      | ^[A-Za-z_][A-Za-z0-9_]*<[A-Za-z&*\[(']"#,
    )
});

fn holds_secret(class: Class, link: Link, constant: bool, value: &Value) -> bool {
    let text = value.text;
    if stands_in(text) || is_ordinary(text) {
        return false;
    }
    let len = text.chars().count();
    let word = text
        .chars()
        .all(|c| c.is_alphabetic() || c == '_' || c == '-');
    let digits = text.chars().all(|c| c.is_ascii_digit());
    let spaced = text.contains(char::is_whitespace);
    // `password: password` is a label or a variable, but `PASSWORD=password` is a bad password.
    if !(constant && class == Class::Password) && names_secret(text, class, value.quoted) {
        return false;
    }
    if matches!(link, Link::Quoted | Link::Beside) && !value.quoted {
        return false;
    }
    if class != Class::Weak && is_generated(text) {
        return true;
    }
    if link == Link::Flag && (text.starts_with('-') || word && text == text.to_ascii_uppercase()) {
        return false;
    }
    // `password: Digest2 = ...` declares a type, and a statement ends with a semicolon.
    let declared = link == Link::Colon && value.next.trim_start_matches(' ').starts_with('=')
        || link != Link::Tight && value.next.starts_with(';') && is_variable(text);
    let code = !value.quoted && !constant && link != Link::Tag && (declared || CODE.is_match(text));
    // Near a name, a value needs to look like a secret by itself. SQL puts passwords in quotes.
    let near = match link {
        Link::Near | Link::Is => true,
        Link::Beside => class != Class::Password,
        _ => false,
    };
    let argument = word && value.next.starts_with([',', ')', '}', ']']);
    let literal = !near
        && (value.quoted
            || constant
            || matches!(link, Link::Flag | Link::Tag)
            || link == Link::Tight && !code && !argument);
    let plain = text
        .chars()
        .all(|c| c.is_alphanumeric() || "_-.+/=~:%|@!$*…•".contains(c));
    let issued = plain && len >= 8 && varied(text) && !wordy(text);
    // `abc123` is short for a token, but nothing else either.
    let short = len >= 6
        && text.chars().all(|c| c.is_ascii_alphanumeric())
        && !word
        && text.chars().filter(char::is_ascii_digit).count() >= 3;
    // Properties in code end with a comma, YAML has nothing after the value.
    let property = link == Link::Colon && value.last && text.starts_with(char::is_lowercase);
    let variable = !value.quoted && !property && len < 24 && is_variable(text);

    match class {
        Class::Password if near => {
            let symbol = text
                .trim_end_matches(|c: char| !c.is_alphanumeric())
                .contains(['@', '$', '!', '#', '%', '^', '&', '*']);
            let telling = len >= 6
                && !spaced
                && !code
                && plain
                && !text.contains('/')
                && text.contains(char::is_alphabetic)
                && (symbol || has_digit(text) || !wordy(text));
            telling && (issued || value.last || value.quoted || link == Link::Is)
        }
        Class::Password if literal => len >= 3 && !(spaced && is_sentence(text)),
        Class::Password if code => false,
        Class::Password if word => len >= 3 && value.last,
        Class::Password if digits => len >= 4,
        Class::Password => len >= 3,
        Class::Secret if near => issued && !code,
        Class::Secret if literal => len >= 6 && !spaced && !is_file(text),
        Class::Secret if word => property && len >= 6,
        Class::Secret => {
            let numbered = len >= 6 && has_digit(text) && value.last && !spaced;
            !code && !variable && (issued || numbered)
        }
        Class::Token if digits => len >= 6 && !near,
        Class::Token => !code && (literal || !variable) && (issued || short && !near),
        Class::Weak => {
            let hex = text.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
            let mut runs = text.split(|c: char| !c.is_ascii_alphanumeric());
            let random = runs.any(|run| run.len() >= 16 && !wordy(run));
            random
                && !near
                && plain
                && !code
                && !variable
                && (constant || !hex)
                // Certificates and public keys
                && !text.starts_with("MII")
        }
        Class::Cookie => false,
    }
}

/// A string somewhere in the expression assigned to a name, as in `getenv("DB_PW") or "hunter2"`
/// or `password: str = "hunter2"`.
fn literal_in_code(text: &str, at: usize, class: Class) -> Option<Range<usize>> {
    let end = text.floor_char_boundary(at + SHORT_REACH);
    let mut depth = 0;
    let mut from = at;
    while let Some((i, c)) = text[from..end]
        .char_indices()
        .find(|(_, c)| "\"'`([{)]},;\n".contains(*c))
    {
        from += i;
        match c {
            '"' | '\'' | '`' => {
                let value = quoted_value(text, from)?;
                let before = text[at..from].trim_end();
                let typed = before.ends_with('=') && !before.ends_with("==");
                let link = if typed { Link::Equals } else { Link::Near };
                if holds_secret(class, link, false, &value) {
                    return Some(value.range);
                }
                from = value.range.end;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth > 0 => {}
            _ => return None,
        }
        if depth < 0 || from >= end {
            return None;
        }
        from += 1;
    }
    None
}

/// The whole value of a cookie header, when any of its cookies looks like a session.
fn cookies(text: &str, link: Link, at: usize) -> Option<Range<usize>> {
    if !matches!(link, Link::Colon | Link::Equals | Link::Tight) {
        return None;
    }
    let quoted = quoted_value(text, at);
    let line = match &quoted {
        Some(value) => value.text,
        None => lead(&text[at..text.floor_char_boundary(at + REACH)], |c| {
            c != '\n'
        }),
    };
    let mut values = line.split(';').filter_map(|cookie| cookie.split_once('='));
    if !values.any(|(_, value)| value.len() >= 16 && !wordy(value) && !CODE.is_match(value)) {
        return None;
    }
    Some(quoted.map_or_else(
        || at..at + lead(&text[at..], |c| c != '\n').trim_end().len(),
        |value| value.range,
    ))
}

// Logins in addresses and commands

static LOGIN_FLAG: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?m)(?:^|[ \t])(-u|--user|-p|-a)[ \t=]?"));

fn logins(text: &str, found: &mut Vec<Found>) {
    let password = |range| Found {
        range,
        kind: Kind::Password,
    };

    // `scheme://user:password@host`
    for (at, sign) in text.match_indices("://") {
        let start = at + sign.len();
        let rest = &text[start..text.floor_char_boundary(start + SHORT_REACH)];
        let user = lead(rest, |c| !c.is_whitespace() && !"/:@?#\"'`<>[".contains(c));
        let Some(rest) = rest[user.len()..].strip_prefix(':') else {
            continue;
        };
        let start = start + user.len() + 1;
        let address = lead(rest, |c| !c.is_whitespace() && !"\"'`<>".contains(c));
        let authority = lead(address, |c| !"/?#".contains(c));
        let port = authority.chars().all(|c| c.is_ascii_digit());
        // Only web addresses commonly have an `@` further on.
        let web = text[..at].ends_with("http") || text[..at].ends_with("https");
        let end = match (authority.rfind('@'), address.rfind('@')) {
            (Some(end), last) => {
                if web {
                    end
                } else {
                    last.unwrap_or(end)
                }
            }
            (None, _) if port => continue,
            // A slash in the password that should have been escaped
            (None, Some(end)) => end,
            // The window's edge cut the address off
            (None, None)
                if has_digit(authority)
                    && line_ends(&rest[address.len()..])
                    && authority
                        .trim_start_matches(|c: char| c.is_ascii_digit())
                        .starts_with(char::is_alphabetic) =>
            {
                authority.len()
            }
            (None, None) => continue,
        };
        if end > 0 && !stands_in(&address[..end]) {
            found.push(password(start..start + end));
        }
    }

    // `user:password@tcp(host)`, as Go programs write it
    for sign in ["@tcp(", "@unix("] {
        for (at, _) in text.match_indices(sign) {
            let near = &text[text.ceil_char_boundary(at.saturating_sub(SHORT_REACH))..at];
            let mut words = near.rsplit(|c: char| c.is_whitespace() || "\"'`/".contains(c));
            if let Some((_, secret)) = words.next().and_then(|login| login.split_once(':'))
                && !secret.is_empty()
                && !stands_in(secret)
            {
                found.push(password(at - secret.len()..at));
            }
        }
    }

    // `curl -u user:password`, `mysql -ppassword`
    for flag in LOGIN_FLAG.captures_iter(text) {
        let (Some(whole), Some(flag)) = (flag.get(0), flag.get(1)) else {
            continue;
        };
        let before =
            &text[text.ceil_char_boundary(flag.start().saturating_sub(REACH))..flag.start()];
        let line = before.rsplit('\n').next().unwrap_or(before);
        let spaced = whole.end() > flag.end();
        let programs: &[&str] = match flag.as_str() {
            "-p" if spaced => &["sshpass"],
            "-p" => &["sshpass", "mysql", "mariadb"],
            "-a" => &["redis-cli"],
            _ => &["curl"],
        };
        if !programs.iter().any(|program| line.contains(program)) {
            continue;
        }
        let value = value(text, whole.end(), true);
        let user = match flag.as_str() {
            "-u" | "--user" => match value.text.find(':') {
                Some(colon) => colon + 1,
                None => continue,
            },
            _ => 0,
        };
        let secret = &value.text[user..];
        if secret.len() >= 3 && !secret.starts_with('-') && !stands_in(secret) {
            found.push(password(value.range.start + user..value.range.end));
        }
    }
}

// What values look like

/// References to a value kept elsewhere.
static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?x)
        \$[a-z]*\{ | \$\( | \{\{ | \#\{ | <% | %\([a-z_]+\)
      | ^(?:[^A-Za-z0-9]*%[srd])+[^A-Za-z0-9]*$
      | ^(?:
            <[^<>]*>\.? | <[A-Za-z][A-Za-z0-9\ _.-]* | \{[^{}]*\}? | \[[A-Za-z\ _-]+\]? | \([A-Za-z\ _-]+\)?
          | \$(?:[A-Z_][A-Z0-9_]* | [a-z_][A-Za-z_]*[0-9]? | [0-9]) | \$env:.*
          | %[A-Za-z0-9_]+% | @[A-Za-z_]+@ | :[a-z_]+ | [\^~<>=v]*[0-9]+(?:\.[0-9]+)+ | 0[xX][0-9A-Fa-f]{1,8}
        )$
      | ^(?:
            process\.env | import\.meta | os\.(?:environ|getenv) | System\.getenv | ENV\[
          | env[.(] | secrets\. | vars?\. | !(?:vault|secret|Ref|Sub|GetAtt)\b | ENC\[ | -----BEGIN
          | [a-z][a-z0-9+.-]*:// | (?:arn|data|env|file): | \.{1,2}/ | ~/ | [A-Za-z]:\\
        )",
    )
});

/// Whether the value stands in for a secret: a placeholder, a mask, a reference or a path.
fn stands_in(value: &str) -> bool {
    // Whole words, because `yourmom99` and `wish-you-were-here` are passwords.
    const WORDS: &str = "your example placeholder insert replace redacted dummy todo fixme \
        yourpassword yourpass yoursecret yourtoken yourkey yourapikey";
    let lower = value.to_ascii_lowercase();
    let shown = value.chars().filter(|c| c.is_alphanumeric()).count();
    let masked = ["***", "•••", "●●●", "···"]
        .iter()
        .any(|mask| value.contains(mask));
    let elided = value.contains("...") || value.contains('…');
    let crossed = lower.contains("xxxx") && lower.chars().filter(|c| *c != 'x').count() < 8;
    if masked && shown < 8 || elided && shown < 4 || crossed || lower.contains("xxxxxx") {
        return true;
    }
    // Only punctuation can be a password, unless it repeats or draws something.
    let drawn = |c: char| c == 'x' || c == 'X' || "*•●·.…,-_?#=/|<>[]{}() ".contains(c);
    if value.chars().all(drawn) {
        return true;
    }
    if is_generated(value) {
        return false;
    }
    if REFERENCE.is_match(value) || value.starts_with('/') && wordy(value) {
        return true;
    }
    let flat = flatten(value);
    let told = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| is_listed(WORDS, word));
    let change = flat.starts_with("changeme") || flat.starts_with("changethis");
    let here = flat.strip_suffix("here").is_some_and(|rest| {
        ["key", "token", "secret", "password"]
            .iter()
            .any(|name| rest.contains(name))
    });
    wordy(value) && (told || here || change && !has_digit(value))
}

/// Whether the value mixes characters as password generators do: small letters, capitals, digits
/// and symbols in short runs. Code has longer words, and fewer symbols right after them.
fn is_generated(value: &str) -> bool {
    let sort = |b: u8| match b {
        b'a'..=b'z' => 0,
        b'A'..=b'Z' => 1,
        b'0'..=b'9' => 2,
        _ => 3,
    };
    let (mut runs, mut odd) = (1, false);
    for pair in value.as_bytes().windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let word = a.is_ascii_uppercase() && b.is_ascii_lowercase();
        runs += usize::from(sort(a) != sort(b) && !word);
        odd |= a.is_ascii_digit() && b.is_ascii_alphabetic()
            || a.is_ascii_alphanumeric() && b"#@~^%$!*&".contains(&b);
    }
    // `utf8Bytes(key)`
    let name = lead(value, |c| c.is_ascii_alphanumeric() || c == '_');
    let call = name.len() >= 5 && value[name.len()..].starts_with(['(', '[']);
    odd && !call
        && value.len() >= 8
        && runs * 2 >= value.len()
        && value.contains(|c: char| c.is_ascii_lowercase())
        && value.contains(|c: char| c.is_ascii_uppercase())
        && !value.contains(char::is_whitespace)
}

/// Types, constants, states and algorithms, which follow telling names in code and on forms.
fn is_ordinary(value: &str) -> bool {
    const ORDINARY: &str = "string str text bytes byte char boolean bool number integer int float \
        object any unknown never void array list dict map vec option optional result secretstr \
        securestring secretstring varchar uuid true false null none nil undefined nan default self \
        this new await async function func fn lambda return if else in is of on off yes no not and \
        or the a an to for from with without must will should can when flag argument parameter \
        options required weak strong medium valid invalid expired active inactive enabled disabled \
        set unset missing incorrect wrong correct change changed edit show hide hidden copy reset \
        forgot forgotten encrypted hashed protected confirm submit login cancel save include omit \
        same-origin inherit manager field input pass passed fail failed error skip ok basic bearer \
        digest jwt oauth oauth2 sha1 sha256 sha384 sha512 md5 bcrypt argon2 argon2i argon2id \
        scrypt pbkdf2 base32 base64 base64url latin1 latin-1 utf8 utf-8 utf16 rs256 hs256 es256 \
        ed25519 aes128 aes256 rsa2048 rsa4096 int8 int16 int32 int64 uint8 uint16 uint32 uint64 \
        float32 float64";
    let word = value.trim_matches(|c: char| !c.is_alphanumeric());
    is_listed(ORDINARY, &word.to_lowercase())
}

/// `correct horse battery staple` without quotes, as in YAML and notes
fn is_passphrase(line: &str) -> bool {
    let word = |word: &str| word.len() >= 3 && word.chars().all(|c| c.is_ascii_lowercase());
    line.len() <= 100
        && (4..=10).contains(&line.split(' ').count())
        && line.split(' ').all(word)
        && !is_sentence(line)
}

/// Text about a password rather than a passphrase.
fn is_sentence(value: &str) -> bool {
    const WORDS: &str = "password passwords passphrase hasło your enter type choose must should \
        please required invalid incorrect wrong forgot reset show hide confirm repeat new current \
        old is are not at least characters the or";
    value
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| is_listed(WORDS, &word.to_lowercase()))
}

/// `accessToken`, `my-secret` or `db_password`: the name of a secret, not the secret.
fn names_secret(value: &str, class: Class, quoted: bool) -> bool {
    let name = value
        .strip_suffix(|c: char| c.is_ascii_digit() && !quoted)
        .unwrap_or(value);
    if !name
        .chars()
        .all(|c| c.is_alphabetic() || "_-. ".contains(c))
    {
        return false;
    }
    let flat = flatten(name);
    if ends_with_any(&flat, PASSWORDS) || names_pass(name, &flat) {
        return true;
    }
    if class == Class::Password && (quoted || flat == "secret") {
        return false;
    }
    ends_with_any(&flat, SECRETS)
        || ends_with_any(&flat, TOKENS)
        || ends_with_any(&flat, "key credentials")
}

fn is_file(value: &str) -> bool {
    const ENDINGS: &str = ".pem .key .json .txt .yml .yaml .crt .pub .env .js";
    ends_with_any(value, ENDINGS)
}

/// `token2` or `utf8Bytes`
fn is_variable(value: &str) -> bool {
    let mut groups = value
        .split(|c: char| !c.is_ascii_digit())
        .filter(|digits| !digits.is_empty());
    value.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && groups.next().is_none_or(|digits| digits.len() <= 3)
        && groups.next().is_none()
}

/// Whether the text reads as words, perhaps with small numbers, rather than as something
/// generated: `blue-500`, `session_v2` or `someLongName`.
fn wordy(value: &str) -> bool {
    value.split(|c: char| !c.is_alphanumeric()).all(|part| {
        let letters = part.trim_end_matches(|c: char| c.is_ascii_digit());
        let digits = part.len() - letters.len();
        // Names have few capitals, random letters have about as many as small ones.
        let capitals = letters.chars().filter(char::is_ascii_uppercase).count();
        let small = letters.chars().filter(char::is_ascii_lowercase).count();
        let share = if letters.len() < 24 { 40 } else { 30 };
        let mixed = letters.len() >= 8 && capitals.min(small) * 100 >= letters.len() * share;
        !has_digit(letters) && digits <= if letters.is_empty() { 5 } else { 3 } && !mixed
    })
}

/// Not one or two characters over and over, as in `xxxx-xxxx`.
fn varied(value: &str) -> bool {
    let mut seen = [None; 3];
    for c in value.chars().filter(|c| c.is_alphanumeric()) {
        if seen.contains(&Some(c)) {
            continue;
        }
        match seen.iter_mut().find(|slot| slot.is_none()) {
            Some(slot) => *slot = Some(c),
            None => return true,
        }
    }
    false
}

fn has_digit(value: &str) -> bool {
    value.contains(|c: char| c.is_ascii_digit())
}

/// `DB_PASSWORD`
fn is_constant(name: &str) -> bool {
    name.len() >= 3
        && name.contains(|c: char| c.is_ascii_uppercase())
        && !name.contains(|c: char| c.is_ascii_lowercase())
}

fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Lowercase letters and digits only, so `API_KEY`, `apiKey` and `api-key` are the same.
fn flatten(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Lists of words are written with spaces in between.
fn is_listed(list: &str, word: &str) -> bool {
    list.split(' ').any(|listed| listed == word)
}

fn ends_with_any(value: &str, endings: &str) -> bool {
    endings.split(' ').any(|ending| value.ends_with(ending))
}

/// The start of the text for as long as `accept` holds.
fn lead(text: &str, accept: impl Fn(char) -> bool) -> &str {
    &text[..text.find(|c| !accept(c)).unwrap_or(text.len())]
}

/// The length of the line break the text starts with.
fn line_break(text: &str) -> Option<usize> {
    match text.as_bytes() {
        [b'\n', ..] => Some(1),
        [b'\r', b'\n', ..] => Some(2),
        _ => None,
    }
}

fn line_ends(text: &str) -> bool {
    text.is_empty() || line_break(text).is_some()
}

#[cfg(test)]
mod tests {
    use crate::{Detector, Kind};

    /// Stands in for the random part of a key.
    const RANDOM: &str = "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8s9T0u1V2w3X4y5Z6a7B8c9D0e1F2";

    /// Takes a text with `«` and `»` around everything that must be covered, and nothing else.
    fn check(marked: &str) {
        let text = marked.replace(['«', '»'], "");
        let mut shown = String::new();
        let mut at = 0;
        for found in Detector::new(&[Kind::Key, Kind::Password].into(), &[]).find(&text) {
            shown += &text[at..found.range.start];
            shown += &format!("«{}»", &text[found.range.clone()]);
            at = found.range.end;
        }
        shown += &text[at..];
        assert_eq!(shown, marked);
    }

    fn marker(edge: &str) -> String {
        format!("-----{edge} RSA {} KEY-----", "PRIVATE")
    }

    #[test]
    fn covers_keys_by_their_shape() {
        for (prefix, len) in [
            ("ghp_", 36),
            ("github_pat_", 60),
            ("glpat-", 20),
            ("sk-proj-", 60),
            ("sk-ant-api03-", 60),
            ("AIzaSy", 33),
            ("AQ.Ab8RN6", 40),
            ("sk_live_", 24),
            ("xoxb-123456789012-1234567890123-", 24),
            ("npm_", 36),
            ("pypi-AgEIcHlwaS5vcmc", 60),
            ("hf_", 34),
            ("cfut_", 48),
            ("live_123456789_", 30),
            ("123456789:AA", 33),
            ("SG.a1B2c3D4e5F6g7H8i9J0k1.", 43),
        ] {
            let secret = [prefix, &RANDOM[..len]].concat();
            check(&format!("connect(\"«{secret}»\"); // later"));
        }
        check(&format!("id «AKIA{}» ok", "QWERTY234567ASDF"));
        check(&format!("sid «SK{}» ok", "0123456789abcdef".repeat(2)));
        let token = format!("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.{}", &RANDOM[..43]);
        check(&format!("jwt «{token}» ok"));
        let bot = format!("MTIzNDU2Nzg5MDEyMzQ1Njc4.GaBcDe.{}", &RANDOM[..38]);
        check(&format!("bot «{bot}» ok"));
    }

    #[test]
    fn covers_keys_that_are_cut_off_or_shortened() {
        check(&format!("«ghp_{}»", &RANDOM[..8]));
        check(&format!("ghp_{}", &RANDOM[..7]));
        check("«ghp_a1B2…9xQ4»");
        check("«sk-ant-api03-k3J...9xQaAA»");
        // The start is scrolled away, but OpenAI's own mark is still there.
        check(&format!("«{}T3BlbkFJ{}»", &RANDOM[..20], &RANDOM[..20]));
        // A terminal breaks the key at its edge.
        let row = &RANDOM[..60];
        check(&format!(
            "$ echo «ghs_1_{row}»\n«{row}»\n«{}»\nbob:~$ ls",
            &row[..20]
        ));
    }

    #[test]
    fn covers_only_the_value_after_a_telling_name() {
        for text in [
            "DB_PASSWORD=«hunter2»",
            "export DB_PASSWORD=\"«correct horse»\"",
            "  password: «hunter2» # local",
            "{\"user\":\"bob\",\"password\":\"«hunter2»\",\"x\":1}",
            "mytool --password «hunter2» --user bob",
            "curl -u bob:«hunter2» https://example.com",
            "postgres://user:«pass»@host/db",
            "redis://:«hunter2»@localhost:6379/0",
            "https://example.com/?api_key=«a1b2c3d4e5f6a7b8»&page=2",
            "Server=db;Password=«hunter2»;Database=x",
            "password = os.getenv(\"DB_PASSWORD\") or \"«hunter2»\"",
            "Password\n«hunter2»\nSave",
            "API key: «a1b2c3d4e5f6a7b8c9d0»",
            "hasło: «kotek12»",
            // This once split a character in two.
            "”\u{a0}bob:«hunter2»@tcp(db)",
        ] {
            check(text);
        }
        check(&format!("Authorization: Bearer «{}»", &RANDOM[..40]));
        check(&format!("-H \"X-Api-Key: «{}»\"", &RANDOM[..32]));
    }

    #[test]
    fn covers_all_of_a_password_with_symbols() {
        for secret in ["+Kq9x!2zR;b", "S7-*l#SI{dEUr$y}", "aB3$d)E9%dx&"] {
            check(&format!("Password: «{secret}»"));
            check(&format!("DB_PASSWORD=«{secret}»"));
            check(&format!("\"password\": \"«{secret}»\","));
        }
    }

    #[test]
    fn leaves_placeholders_alone() {
        for text in [
            "api_key: your-api-key",
            "API_KEY=<token>",
            "DB_PASSWORD=${VAR}",
            "password: process.env.X,",
            "password: ****",
            "password: \"\"",
            "DB_PASSWORD=",
            "Authorization: Bearer ${token}",
            "postgres://user:${DB_PASS}@host/db",
            "OPENAI_API_KEY=sk-...",
            "GITHUB_TOKEN=ghp_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
        ] {
            check(text);
        }
        // Real passwords can hold the same words.
        check("password: \"«yourmom99»\"");
        check("password: \"«wish-you-were-here»\"");
    }

    #[test]
    fn leaves_ordinary_code_alone() {
        for text in [
            "commit 6bf8ce8d0b1e4c7a9f2d3e5b6a7c8d9e0f1a2b3c",
            "id: 3f2a91bc-7d4e-4a1b-9c8d-0e1f2a3b4c5d",
            "checksum = \"9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08\"",
            "\"integrity\": \"sha512-z4PhNX7vuL3xVChQ1m2AB9Yg5AULVxXcg/SpIdNs6c5H0NE8XYXysP==\"",
            "<img src=\"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJ\">",
            "//# sourceMappingURL=data:application/json;base64,eyJ2ZXJzaW9uIjozLCJzb3VyY2VzIjpb",
            "!function(e,t){e.password=t(n[0]),e.token=r}(this);e.key=A.b(e,0)",
            "let token = lexer.next_token();",
            "password: Option<String>,",
            "const password = req.body.password;",
            "const key: X509CertificateTemplatePrivateKeyFlag = 12288;",
            "cacheKey: \"9f86d081884c7d659a2feaa0c55ad015\"",
            "max_tokens: 128000",
            "Password must be at least 8 characters",
            "https://example.com:8080/@scope/pkg@1.2.3",
            "git@github.com:pc-style/stream-guard.git",
        ] {
            check(text);
        }
    }

    #[test]
    fn covers_the_rows_of_a_private_key() {
        let (begin, end) = (marker("BEGIN"), marker("END"));
        let row = RANDOM;
        check(&format!(
            "{begin}\n«{row}»\n«{row}»\n«Kg==»\n{end}\nssh bob"
        ));
        check(&format!("  1 {begin}\r\n  2 «{row}»\r\n  3 {end}"));
        check(&format!("\"key\": \"{begin}\\n«{row}\\nKg==»\\n{end}\\n\""));
        // Cut off below, then above.
        check(&format!("{begin}\n«{row}»"));
        check(&format!("«{row}»\n«Kg==»\n{end}"));
        // One line at a time, only the first row of a key can be told from other base64.
        check(&format!("«MIIEpAIBAAKCAQEA{}»", &row[..48]));
        check(row);
        let public = "CERTIFICATE-----";
        check(&format!("-----BEGIN {public}\n{row}\n-----END {public}"));
        // Code that handles keys
        check(&format!(
            "const BEGIN = \"{begin}\";\nconst END = \"{end}\";\nreturn"
        ));
    }

    #[test]
    fn tells_passwords_from_keys() {
        let find = Detector::new(&Kind::ALL.into(), &[]);
        let kinds = |text: &str| find.find(text).iter().map(|f| f.kind).collect::<Vec<_>>();
        assert_eq!(kinds("DB_PASSWORD=hunter2"), [Kind::Password]);
        assert_eq!(kinds("postgres://user:pass@host"), [Kind::Password]);
        assert_eq!(kinds("API_KEY=a1b2c3d4e5f6g7h8"), [Kind::Key]);
    }
}
