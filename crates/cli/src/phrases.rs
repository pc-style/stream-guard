//! `pii-guard phrases`

use std::{
    error::Error,
    io::{self, IsTerminal},
};

use pii_guard_core::{DuplicatePhrase, Kind};

use crate::{Outcome, YES};

pub fn list() -> Outcome {
    let phrases = crate::config()?.phrases;
    if phrases.is_empty() {
        // Not on standard output, where a script would take it for a phrase.
        eprintln!("You have no phrases yet. Add one with: pii-guard phrases add");
    }
    crate::print(&phrases.iter().map(|p| format!("{p}\n")).collect::<String>())?;
    Ok(YES)
}

pub fn add(phrase: Option<String>) -> Outcome {
    let phrases = given(phrase)?;
    // Loaded only now, because the app may add a phrase while this one is being typed.
    let mut config = crate::config()?;
    let mut added = 0;
    for phrase in &phrases {
        match config.add_phrase(phrase) {
            Ok(true) => added += 1,
            Ok(false) => {
                return Err("PII Guard can't look for that phrase. Nothing was added.".into());
            }
            Err(DuplicatePhrase) => {}
        }
    }
    if added == 0 {
        crate::print("Already on your list.\n")?;
        return Ok(YES);
    }
    crate::save(&config)?;
    crate::print(&format!("Added {}. {RESTART}\n", count(added)))?;
    if !config.hide.contains(&Kind::Phrase) {
        crate::print("Hiding your phrases is turned off in the settings, so they still show.\n")?;
    }
    Ok(YES)
}

pub fn remove(phrase: Option<String>) -> Outcome {
    let phrases = given(phrase)?;
    let mut config = crate::config()?;
    if phrases.iter().any(|p| !config.phrases.contains(p)) {
        return Err("That phrase isn't on your list, so nothing was removed. \
                    To see your list, run: pii-guard phrases list"
            .into());
    }
    let before = config.phrases.len();
    config.phrases.retain(|p| !phrases.contains(p));
    let removed = before - config.phrases.len();
    crate::save(&config)?;
    crate::print(&format!("Removed {}. {RESTART}\n", count(removed)))?;
    Ok(YES)
}

const RESTART: &str = "If PII Guard is running, restart it to use the new list.";

fn count(phrases: usize) -> String {
    match phrases {
        1 => "1 phrase".into(),
        n => format!("{n} phrases"),
    }
}

/// The phrases to add or remove: the argument, one typed line, or every piped line.
fn given(phrase: Option<String>) -> Result<Vec<String>, Box<dyn Error>> {
    let text = match phrase {
        Some(phrase) => phrase,
        None if io::stdin().is_terminal() => {
            eprint!("Type the phrase and press Enter: ");
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            line
        }
        None => crate::read_stdin()?,
    };
    let phrases: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(Into::into)
        .collect();
    if phrases.is_empty() {
        return Err("The phrase is empty.".into());
    }
    Ok(phrases)
}
