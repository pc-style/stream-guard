//! Runs the finished command the way a script would.

use std::{
    env, fs,
    io::Write,
    path::PathBuf,
    process::{self, Command, Stdio},
};

const MIB: usize = 1024 * 1024;

/// A user with settings of their own, so the tests never touch the real ones.
struct User {
    home: PathBuf,
}

struct Ran {
    code: Option<i32>,
    out: String,
    err: String,
}

impl User {
    fn new(name: &str) -> Self {
        let home = env::temp_dir().join(format!("pii-guard-cli-{}-{name}", process::id()));
        fs::create_dir_all(&home).unwrap();
        Self { home }
    }

    fn run(&self, args: &[&str], input: &[u8]) -> Ran {
        let mut child = Command::new(env!("CARGO_BIN_EXE_pii-guard"))
            .args(args)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join("config"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The command may stop reading early, which closes the pipe.
        let _ = child.stdin.take().unwrap().write_all(input);
        let output = child.wait_with_output().unwrap();
        Ran {
            code: output.status.code(),
            out: String::from_utf8(output.stdout).unwrap(),
            err: String::from_utf8(output.stderr).unwrap(),
        }
    }
}

impl Drop for User {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

#[test]
fn check_says_what_and_where_but_never_shows_it() {
    let user = User::new("check");
    // "Zoë: " is 5 characters and 6 bytes.
    let text = "hello\nZoë: ann@example.com\n";

    let ran = user.run(&["check", "--stdin"], text.as_bytes());
    assert_eq!(ran.code, Some(1));
    assert_eq!(
        ran.out,
        "Email address: line 2, character 6, 15 characters long\n"
    );
    assert_eq!(ran.err, "");

    let ran = user.run(&["check", "--stdin", "--json"], text.as_bytes());
    assert_eq!(ran.code, Some(1));
    let result: serde_json::Value = serde_json::from_str(&ran.out).unwrap();
    assert_eq!(
        result,
        serde_json::json!({"found": [{"kind": "email", "start_byte": 12, "end_byte": 27}]})
    );
}

#[test]
fn check_reports_clean_text_with_its_own_exit_code() {
    let user = User::new("clean");
    let ran = user.run(&["check", "just", "some", "words"], b"");
    assert_eq!((ran.code, ran.out.as_str()), (Some(0), "Nothing found.\n"));
    let ran = user.run(&["check", "--stdin", "--json"], b"");
    assert_eq!((ran.code, ran.out.as_str()), (Some(0), "{\"found\":[]}\n"));
}

#[test]
fn check_refuses_text_it_can_not_check_in_full() {
    let user = User::new("limit");
    let mut text = vec![b' '; MIB];
    text[MIB - 15..].copy_from_slice(b"ann@example.com");
    let ran = user.run(&["check", "--stdin"], &text);
    assert_eq!((ran.code, ran.err.as_str()), (Some(1), ""));

    text.push(b' ');
    let ran = user.run(&["check", "--stdin"], &text);
    assert_eq!((ran.code, ran.out.as_str()), (Some(2), ""));
    assert!(ran.err.contains("1 MiB"));

    let ran = user.run(&["check", "--stdin"], b"ann@example.com \xff");
    assert_eq!((ran.code, ran.out.as_str()), (Some(2), ""));
    assert!(ran.err.contains("UTF-8") && !ran.err.contains("ann"));
}

#[test]
fn mistakes_fail_without_repeating_what_was_typed() {
    let user = User::new("mistakes");
    for args in [
        &["hunter2"][..],
        &["phrases", "hunter2"],
        &["phrases", "add", "my", "hunter2"],
        &["check", "--hunter2"],
        &["check", "--stdin=hunter2"],
        &["check", "--stdin", "hunter2"],
        &["check"],
    ] {
        let ran = user.run(args, b"");
        assert_eq!((ran.code, ran.out.as_str()), (Some(2), ""), "{args:?}");
        assert!(
            !ran.err.is_empty() && !ran.err.contains("hunter2"),
            "{args:?}: {}",
            ran.err
        );
    }
}

// On Windows the settings folder can't be moved, so this would change the real settings.
#[cfg(unix)]
#[test]
fn phrases_are_kept_and_used() {
    let user = User::new("phrases");
    assert_eq!(user.run(&["check", "Elm Street 5"], b"").code, Some(0));

    let ran = user.run(&["phrases", "add"], "Elm Street\r\n\n  Zoë  \n".as_bytes());
    assert_eq!(ran.code, Some(0), "{}", ran.err);
    assert!(!ran.out.contains("Elm"));
    assert_eq!(user.run(&["phrases", "add", "Bob"], b"").code, Some(0));
    assert_eq!(
        user.run(&["phrases", "list"], b"").out,
        "Elm Street\nZoë\nBob\n"
    );
    let ran = user.run(&["check", "Elm Street 5"], b"");
    assert_eq!((ran.code, ran.out.contains("Elm")), (Some(1), false));

    // One wrong phrase leaves the whole list as it was.
    assert_eq!(
        user.run(&["phrases", "remove"], b"Bob\nAlice\n").code,
        Some(2)
    );
    assert_eq!(user.run(&["phrases", "add", "  "], b"").code, Some(2));
    assert_eq!(
        user.run(&["phrases", "list"], b"").out,
        "Elm Street\nZoë\nBob\n"
    );

    assert_eq!(
        user.run(&["phrases", "remove", "Elm Street"], b"").code,
        Some(0)
    );
    assert_eq!(user.run(&["phrases", "list"], b"").out, "Zoë\nBob\n");
    assert_eq!(user.run(&["check", "Elm Street 5"], b"").code, Some(0));
}

// The defaults have none of the user's phrases, so using them would call private text clean.
#[cfg(unix)]
#[test]
fn unusable_settings_stop_everything_and_are_kept() {
    let user = User::new("settings");
    assert_eq!(
        user.run(&["phrases", "add", "Elm Street"], b"").code,
        Some(0)
    );
    let file = settings_file(&user.home).expect("the settings were saved");

    for settings in ["phrases = [\"Elm Street", "hide = [\"email\", \"dna\"]"] {
        fs::write(&file, settings).unwrap();
        for args in [
            &["check", "Elm Street 5"][..],
            &["check", "--stdin", "--json"],
            &["run"],
            &["phrases", "list"],
            &["phrases", "add", "Bob"],
            &["phrases", "remove", "Elm Street"],
        ] {
            let ran = user.run(args, b"Elm Street 5");
            assert_eq!((ran.code, ran.out.as_str()), (Some(2), ""), "{args:?}");
            assert!(
                ran.err.contains("settings") && !ran.err.contains("Elm"),
                "{}",
                ran.err
            );
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), settings);
    }
}

#[cfg(unix)]
fn settings_file(folder: &std::path::Path) -> Option<PathBuf> {
    fs::read_dir(folder).unwrap().find_map(|entry| {
        let path = entry.unwrap().path();
        if path.is_dir() {
            settings_file(&path)
        } else {
            path.ends_with("config.toml").then_some(path)
        }
    })
}
