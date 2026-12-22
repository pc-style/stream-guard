use std::{collections::BTreeSet, ops::Range};

use serde::{Deserialize, Serialize};

mod keys;
mod personal;
mod phrases;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Email,
    Phone,
    PaymentCard,
    Pesel,
    Iban,
    IpAddress,
    /// API keys, access tokens and private keys.
    Key,
    Password,
    /// Something the user asked to hide.
    Phrase,
}

impl Kind {
    pub const ALL: [Kind; 9] = [
        Kind::Email,
        Kind::Phone,
        Kind::PaymentCard,
        Kind::Pesel,
        Kind::Iban,
        Kind::IpAddress,
        Kind::Key,
        Kind::Password,
        Kind::Phrase,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Email => "Email address",
            Kind::Phone => "Phone number",
            Kind::PaymentCard => "Payment card",
            Kind::Pesel => "PESEL number",
            Kind::Iban => "Bank account",
            Kind::IpAddress => "IP address",
            Kind::Key => "API key or token",
            Kind::Password => "Password",
            Kind::Phrase => "Your phrase",
        }
    }
}

/// A secret in a text, as a UTF-8 byte range on character boundaries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub range: Range<usize>,
    pub kind: Kind,
}

/// Finds secrets in text.
pub struct Detector {
    hide: BTreeSet<Kind>,
    phrases: phrases::Phrases,
}

impl Detector {
    pub fn new(hide: &BTreeSet<Kind>, phrases: &[String]) -> Self {
        Self {
            hide: hide.clone(),
            phrases: phrases::Phrases::new(phrases),
        }
    }

    pub fn hides(&self, kind: Kind) -> bool {
        self.hide.contains(&kind)
    }

    /// The secret that `line` ends with, when someone is still typing it and it isn't complete.
    ///
    /// Much of what this finds is no secret, such as `deploy@host`. So only ask it about text that
    /// is being typed.
    pub(crate) fn find_unfinished(&self, line: &str) -> Option<Found> {
        // Longer than anything typed by hand, and short enough to look at on every key.
        const REACH: usize = 256;
        let start = line.floor_char_boundary(line.len().saturating_sub(REACH));
        let end = &line[start..];
        let mut found = personal::unfinished(end)
            .into_iter()
            .chain(keys::unfinished(end));
        let found = found.find(|f| self.hides(f.kind))?;
        Some(Found {
            range: start + found.range.start..start + found.range.end,
            ..found
        })
    }

    /// Every secret in the text, in order. Overlapping finds are merged into one that spans them
    /// all, so nothing found is ever left partly visible.
    pub fn find(&self, text: &str) -> Vec<Found> {
        let mut found = personal::find(text);
        found.extend(keys::find(text));
        found.extend(self.phrases.find(text));
        found.retain(|f| self.hides(f.kind));
        found.sort_by_key(|f| (f.range.start, std::cmp::Reverse(f.range.end)));

        let mut merged: Vec<Found> = Vec::with_capacity(found.len());
        for next in found {
            match merged.last_mut() {
                Some(last) if next.range.start < last.range.end => {
                    last.range.end = last.range.end.max(next.range.end);
                }
                _ => merged.push(next),
            }
        }
        merged
    }
}
