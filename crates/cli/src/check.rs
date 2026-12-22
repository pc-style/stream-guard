//! `pii-guard check`

use pii_guard_core::{Detector, Found};
use serde_json::json;

use crate::{NO, Outcome, YES};

pub const USAGE: &str = "\
pii-guard check --stdin [--json] < FILE
       pii-guard check [--json] <TEXT>...";

pub const HELP: &str = "\
Text you type as part of a command stays in your shell's history. Pipe it in instead:
  pii-guard check --stdin < notes.txt

The result shows what kind of private text was found and where, never the text itself.
Lines and characters are counted from 1.

With --json the result is one line:
  {\"found\":[{\"end_byte\":25,\"kind\":\"email\",\"start_byte\":8}]}
Positions are UTF-8 bytes from the start of the text, counted from 0. The end is not included.

Exit codes:
  0  Nothing was found
  1  Private text was found
  2  Something went wrong, so the text was not checked. The reason is on standard error";

pub fn check(text: &str, stdin: bool, json: bool) -> Outcome {
    let config = crate::config()?;
    let piped;
    let text = if stdin {
        piped = crate::read_stdin()?;
        &piped
    } else {
        text
    };
    let found = Detector::new(&config.hide, &config.phrases).find(text);
    crate::print(&if json {
        as_json(&found)
    } else {
        as_lines(text, &found)
    })?;
    Ok(if found.is_empty() { YES } else { NO })
}

fn as_json(found: &[Found]) -> String {
    let found: Vec<_> = found
        .iter()
        .map(|f| json!({"kind": f.kind, "start_byte": f.range.start, "end_byte": f.range.end}))
        .collect();
    format!("{}\n", json!({ "found": found }))
}

fn as_lines(text: &str, found: &[Found]) -> String {
    if found.is_empty() {
        return "Nothing found.\n".into();
    }
    let mut lines = String::new();
    let (mut line, mut column, mut seen) = (1, 1, 0);
    for f in found {
        // Finds are in order, so the text only has to be counted once.
        for c in text[seen..f.range.start].chars() {
            if c == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
        }
        seen = f.range.start;
        let length = text[f.range.clone()].chars().count();
        lines += &format!(
            "{}: line {line}, character {column}, {length} characters long\n",
            f.kind.name()
        );
    }
    lines
}
