//! Turns what the engine covers into the rows of the app list.

use std::collections::{BTreeMap, BTreeSet};

use pii_guard_core::{Config, Cover, CoverReason, Detector, Kind, Rect, SeenWindow, Unreadable};

/// The most dots shown for a phrase, so that a long one doesn't give away its length.
const DOTS: usize = 8;

/// An app with windows on the shared display.
#[derive(Clone, Debug, PartialEq)]
pub struct App {
    /// What the app calls itself. Only to tell apps apart, because it may be private.
    pub key: String,
    /// The first window's id and the places of all of them, front to back.
    pub window: u64,
    pub frames: Vec<Rect>,
    /// How many of its windows can't be read, and why the first of them can't.
    pub unreadable: Option<(usize, Unreadable)>,
    /// How many secrets of each kind are covered.
    pub found: Vec<(Kind, usize)>,
}

impl App {
    pub fn covered(&self) -> usize {
        self.found.iter().map(|(_, count)| count).sum()
    }
}

/// One row for each app, in alphabetical order, so that rows stay in place while the user
/// switches between windows.
pub fn apps(windows: &[SeenWindow], covers: &[Cover]) -> Vec<App> {
    let mut apps: Vec<App> = Vec::new();
    for window in windows {
        let at = match apps.iter().position(|app| app.key == window.app) {
            Some(at) => at,
            None => {
                apps.push(App {
                    key: window.app.clone(),
                    window: window.id,
                    frames: Vec::new(),
                    unreadable: None,
                    found: found(covers, &window.app),
                });
                apps.len() - 1
            }
        };
        let app = &mut apps[at];
        if window.frame.is_usable() {
            app.frames.push(window.frame);
        }
        if let Some(why) = window.unreadable {
            let (count, first) = app.unreadable.unwrap_or((0, why));
            app.unreadable = Some((count + 1, first));
        }
    }
    apps.sort_by_cached_key(|app| (app.key.to_lowercase(), app.key.clone()));
    apps
}

/// How many secrets of each kind are covered in an app. One secret can have several covers, for
/// example when it spans two lines.
fn found(covers: &[Cover], app: &str) -> Vec<(Kind, usize)> {
    let mut keys: BTreeMap<Kind, BTreeSet<u64>> = BTreeMap::new();
    for cover in covers.iter().filter(|cover| cover.app == app) {
        if let CoverReason::Secret(kind) = cover.reason {
            keys.entry(kind).or_default().insert(cover.key);
        }
    }
    keys.into_iter()
        .map(|(kind, keys)| (kind, keys.len()))
        .collect()
}

/// "Email address" or "Email addresses".
pub fn kind_name(kind: Kind, many: bool) -> &'static str {
    let (one, more) = match kind {
        Kind::Email => ("Email address", "Email addresses"),
        Kind::Phone => ("Phone number", "Phone numbers"),
        Kind::PaymentCard => ("Payment card", "Payment cards"),
        Kind::Pesel => ("PESEL number", "PESEL numbers"),
        Kind::Iban => ("Bank account", "Bank accounts"),
        Kind::IpAddress => ("IP address", "IP addresses"),
        Kind::Key => ("API key", "API keys"),
        Kind::Password => ("Password", "Passwords"),
        Kind::Phrase => ("Own phrase", "Own phrases"),
    };
    if many { more } else { one }
}

/// What is covered in one line, such as "Email address, 2 own phrases and 3 more". Names as many
/// kinds as `fits` allows.
pub fn summary(found: &[(Kind, usize)], fits: impl Fn(&str) -> bool) -> String {
    if let [(kind, count)] = found {
        return kind_name(*kind, *count > 1).to_owned();
    }
    let most = if found.len() > 3 { 2 } else { found.len() };
    let texts = (1..=most).rev().map(|shown| sentence(found, shown));
    let mut texts = texts.peekable();
    while let Some(text) = texts.next() {
        if fits(&text) || texts.peek().is_none() {
            return text;
        }
    }
    String::new()
}

/// Names the first `shown` kinds and counts the rest.
fn sentence(found: &[(Kind, usize)], shown: usize) -> String {
    let words = found[..shown]
        .iter()
        .enumerate()
        .map(|(i, &(kind, count))| {
            let name = kind_name(kind, count > 1);
            let is_abbreviation = matches!(kind, Kind::Pesel | Kind::IpAddress | Kind::Key);
            match (count, is_abbreviation) {
                (1, false) if i > 0 => name.to_lowercase(),
                (1, _) => name.to_owned(),
                (_, true) => format!("{count} {name}"),
                (_, false) => format!("{count} {}", name.to_lowercase()),
            }
        });
    let words = words.collect::<Vec<_>>().join(", ");
    match found[shown..].iter().map(|(_, count)| count).sum::<usize>() {
        0 => words,
        rest => format!("{words} and {rest} more"),
    }
}

/// A phrase as its first letter and dots.
pub fn masked(phrase: &str) -> String {
    let length = phrase.chars().count();
    let first = phrase.chars().next().filter(|_| length > 2);
    let dots = (length - usize::from(first.is_some())).min(DOTS);
    first.into_iter().chain((0..dots).map(|_| '•')).collect()
}

/// Checks the names of apps. Apps choose them, so a name can hold the very thing the user wants
/// to hide.
pub struct Names(Detector);

impl Names {
    /// Looks for every kind, because this window may be in someone else's picture.
    pub fn new(config: &Config) -> Self {
        Self(Detector::new(&Kind::ALL.into(), &config.phrases))
    }

    /// The name if it can be shown.
    pub fn check(&self, name: &str) -> Result<String, &'static str> {
        let name: String = name.chars().filter(|c| !c.is_control()).collect();
        if name.trim().is_empty() {
            Err("App without a name")
        } else if self.0.find(&name).is_empty() {
            Ok(name)
        } else {
            Err("App with a private name")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: u64, app: &str, unreadable: Option<Unreadable>) -> SeenWindow {
        SeenWindow {
            id,
            app: app.into(),
            frame: Rect::new(id as f64, 0.0, 10.0, 10.0),
            desktop: None,
            unreadable,
        }
    }

    fn secret(app: &str, kind: Kind, key: u64) -> Cover {
        Cover {
            rect: Rect::new(0.0, 0.0, 5.0, 5.0),
            reason: CoverReason::Secret(kind),
            window: 1,
            app: app.into(),
            key,
            element: None,
            anywhere: false,
        }
    }

    #[test]
    fn a_secret_on_two_lines_counts_once() {
        let covers = [
            secret("Mail", Kind::Email, 1),
            secret("Mail", Kind::Email, 1),
            secret("Mail", Kind::Email, 2),
            secret("Shop", Kind::Phone, 3),
        ];
        let apps = apps(&[window(1, "Mail", None)], &covers);
        assert_eq!(apps[0].found, [(Kind::Email, 2)]);
    }

    #[test]
    fn windows_of_one_app_share_a_row() {
        let windows = [
            window(5, "shop", None),
            window(6, "Mail", None),
            window(7, "shop", Some(Unreadable::NoText)),
            window(8, "shop", Some(Unreadable::TimedOut)),
        ];
        let apps = apps(&windows, &[]);
        assert_eq!(apps.len(), 2);
        assert_eq!(
            (apps[0].key.as_str(), apps[1].key.as_str()),
            ("Mail", "shop")
        );
        assert_eq!((apps[1].window, apps[1].frames.len()), (5, 3));
        assert_eq!(apps[1].unreadable, Some((2, Unreadable::NoText)));
    }

    #[test]
    fn summaries_read_like_a_sentence() {
        use Kind::*;
        for (found, expected) in [
            (vec![], ""),
            (vec![(Email, 4)], "Email addresses"),
            (vec![(Password, 1)], "Password"),
            (
                vec![(IpAddress, 1), (Key, 2), (Password, 1)],
                "IP address, 2 API keys, password",
            ),
            (
                vec![(Email, 1), (Phrase, 2), (Pesel, 1), (Phone, 2)],
                "Email address, 2 own phrases and 3 more",
            ),
        ] {
            assert_eq!(summary(&found, |_| true), expected);
        }
    }

    #[test]
    fn a_summary_without_room_names_fewer_kinds_but_counts_all() {
        let found = [(Kind::Email, 3), (Kind::Phone, 1), (Kind::Iban, 2)];
        let within = |most: usize| summary(&found, |text| text.len() <= most);
        assert_eq!(
            within(50),
            "3 email addresses, phone number, 2 bank accounts"
        );
        assert_eq!(within(47), "3 email addresses, phone number and 2 more");
        assert_eq!(within(41), "3 email addresses and 3 more");
        assert_eq!(within(0), "3 email addresses and 3 more");
    }

    #[test]
    fn a_masked_phrase_never_shows_more_than_its_first_letter() {
        for (phrase, expected) in [
            ("Ż", "•"),
            ("Źd", "••"),
            ("Żył", "Ż••"),
            ("123456789", "1••••••••"),
            ("1234567890", "1••••••••"),
        ] {
            assert_eq!(masked(phrase), expected);
        }
    }

    #[test]
    fn private_app_names_are_not_shown() {
        let config = Config {
            hide: BTreeSet::new(),
            phrases: vec!["Nightjar".into()],
            ..Config::default()
        };
        let names = Names::new(&config);
        assert_eq!(names.check("Mail\u{7}"), Ok("Mail".into()));
        assert!(names.check("Notes of ola@example.com").is_err());
        assert!(names.check("Project NIGHTJAR").is_err());
        assert!(names.check(" \n").is_err());
    }
}
