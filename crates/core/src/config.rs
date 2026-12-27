use std::{
    collections::BTreeSet,
    env, fmt, fs,
    hash::{BuildHasher, Hasher, RandomState},
    io::{self, Write},
    path::{Path, PathBuf},
};

use directories::{BaseDirs, ProjectDirs};
use serde::{Deserialize, Deserializer, Serialize};

use crate::{Detector, Kind};

/// The user's settings. The app, the command line and the OBS source share one file.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub hide: BTreeSet<Kind>,
    pub phrases: Vec<String>,
    pub on_secret: OnSecret,
    pub match_background: bool,
    /// From 1000 to 10000 when loaded. With less, readings are often not late enough to know where
    /// a secret is, and then its whole window is covered.
    #[serde(deserialize_with = "limited::<_, 1000, 10_000>")]
    pub delay_ms: u32,
    /// From 5 to 60 when loaded.
    #[serde(deserialize_with = "limited::<_, 5, 60>")]
    pub fps: u32,
    /// Frames taller than this are scaled down. From 360 to 2160 when loaded.
    #[serde(deserialize_with = "limited::<_, 360, 2160>")]
    pub max_height: u32,
    pub cursor: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OnSecret {
    /// Also covers where the secret may have moved, until that is known.
    #[default]
    CoverSecret,
    /// Prefers tighter covers at the risk of exposing text while it moves.
    CoverOnlySecret,
    /// Cover the whole picture, and keep it covered until the user says it is safe.
    CoverPicture,
}

/// The phrase is already in the list, perhaps with other case, accents, spacing or quote marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DuplicatePhrase;

impl fmt::Display for DuplicatePhrase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("This phrase is already in the list")
    }
}

impl std::error::Error for DuplicatePhrase {}

impl Default for Config {
    fn default() -> Self {
        Self {
            hide: Kind::ALL.into(),
            phrases: Vec::new(),
            on_secret: OnSecret::default(),
            match_background: false,
            delay_ms: 2000,
            fps: 30,
            max_height: 1080,
            cursor: true,
        }
    }
}

/// Leaves out the phrases, so a stray debug log can't leak them.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("hide", &self.hide)
            .field("phrase_count", &self.phrases.len())
            .field("on_secret", &self.on_secret)
            .field("match_background", &self.match_background)
            .field("delay_ms", &self.delay_ms)
            .field("fps", &self.fps)
            .field("max_height", &self.max_height)
            .field("cursor", &self.cursor)
            .finish()
    }
}

impl Config {
    /// Where the settings are saved. Inside Flatpak this is the user's own settings folder and not
    /// the one Flatpak makes for each program, so that OBS uses the phrases saved by the app.
    pub fn path() -> io::Result<PathBuf> {
        let folder = if in_flatpak() {
            folder_outside_flatpak()
        } else {
            ProjectDirs::from("", "", "pii-guard").map(|dirs| dirs.config_dir().to_owned())
        };
        let folder = folder.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "This user has no home folder")
        })?;
        Ok(folder.join("config.toml"))
    }

    /// The saved settings, or the defaults when there are none yet. A file that can't be
    /// understood is an error, because falling back to defaults would drop the user's phrases.
    ///
    /// Settings this version doesn't know are ignored. An unknown value in `hide` is an error:
    /// this version can't find what the user asked to hide, and only an error tells them so. It is
    /// also an error when Flatpak hides the settings, because there may be phrases in them.
    pub fn load() -> io::Result<Self> {
        Self::read(&Self::path()?)
    }

    /// Replaces the saved settings. Another program may have saved since these were loaded, so
    /// load again right before making a change.
    pub fn save(&self) -> io::Result<()> {
        self.write(&Self::path()?)
    }

    /// Adds a phrase, without the whitespace around it. Returns whether the list changed, which
    /// it doesn't when the phrase has nothing to look for.
    pub fn add_phrase(&mut self, phrase: &str) -> Result<bool, DuplicatePhrase> {
        let phrase = phrase.trim();
        if !contains(phrase, phrase) {
            return Ok(false);
        }
        if self.phrases.iter().any(|other| same(other, phrase)) {
            return Err(DuplicatePhrase);
        }
        self.phrases.push(phrase.to_owned());
        Ok(true)
    }

    /// Replaces the phrase at `index`, with the same rules as [`Config::add_phrase`]. An `index`
    /// that isn't in the list changes nothing.
    pub fn edit_phrase(&mut self, index: usize, phrase: &str) -> Result<bool, DuplicatePhrase> {
        let phrase = phrase.trim();
        if index >= self.phrases.len() || !contains(phrase, phrase) {
            return Ok(false);
        }
        let mut others = self.phrases.iter().enumerate().filter(|(i, _)| *i != index);
        if others.any(|(_, other)| same(other, phrase)) {
            return Err(DuplicatePhrase);
        }
        let changed = self.phrases[index] != phrase;
        self.phrases[index] = phrase.to_owned();
        Ok(changed)
    }

    fn read(path: &Path) -> io::Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if in_flatpak() && !is_users_own(path).unwrap_or(false) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("{}: {FLATPAK_HIDES}", path.display()),
                    ));
                }
                return Ok(Self::default());
            }
            Err(e) => return Err(e),
        };
        toml::from_str(&text).map_err(|e| {
            // The parser's own message can quote the file, and the file holds private phrases.
            let line = e.span().map_or(String::new(), |span| {
                let before = text.bytes().take(span.start);
                format!(", line {}", before.filter(|b| *b == b'\n').count() + 1)
            });
            let file = path.display();
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{file}{line}: this is not a valid setting, or it needs a newer PII Guard"),
            )
        })
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        let text = toml::to_string_pretty(self).map_err(io::Error::other)?;
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        // Renaming swaps the whole file at once. The random name keeps two programs that save at
        // the same time out of each other's file.
        let random = RandomState::new().build_hasher().finish();
        let temporary = path.with_extension(format!("{random:016x}.tmp"));
        let saved = write_private(&temporary, &text).and_then(|()| fs::rename(&temporary, path));
        if saved.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        saved
    }
}

/// The folder is created if needed, because Flatpak ignores a permission for a missing one.
const FLATPAK_HIDES: &str = "Flatpak hides this file from OBS. To allow it, run this in a terminal \
                             and restart OBS:\nflatpak override --user \
                             --filesystem=xdg-config/pii-guard:create com.obsproject.Studio";

/// Flatpak puts this file into every sandbox. `FLATPAK_ID` is less certain, because programs
/// started from a sandboxed terminal inherit it.
fn in_flatpak() -> bool {
    cfg!(target_os = "linux") && Path::new("/.flatpak-info").exists()
}

/// The folder that `ProjectDirs` gives programs outside the sandbox.
fn folder_outside_flatpak() -> Option<PathBuf> {
    let chosen = env::var_os("HOST_XDG_CONFIG_HOME").map(PathBuf::from);
    let config = match chosen.filter(|folder| folder.is_absolute()) {
        Some(folder) => folder,
        None => BaseDirs::new()?.home_dir().join(".config"),
    };
    Some(config.join("pii-guard"))
}

/// Whether the place of a missing file belongs to the user. Flatpak puts an empty folder in memory
/// where a program may not look, and there a missing file says nothing.
#[cfg(target_os = "linux")]
fn is_users_own(missing: &Path) -> io::Result<bool> {
    // A link that leads out of the sandbox exists but can't be opened, and that is an error.
    let nearest = missing.ancestors().find(|p| p.symlink_metadata().is_ok());
    let folder = fs::File::open(nearest.unwrap_or(missing))?;
    let info = fs::read_to_string(format!(
        "/proc/self/fdinfo/{}",
        std::os::fd::AsRawFd::as_raw_fd(&folder)
    ))?;
    let mount = info.lines().find_map(|line| line.strip_prefix("mnt_id:"));
    let mounts = fs::read_to_string("/proc/self/mountinfo")?;
    // The first word is the mount's number, and the first after " - " is its file system.
    let kind = mounts.lines().find_map(|line| {
        let same = line.split(' ').next() == mount.map(str::trim);
        line.split_once(" - ").filter(|_| same)?.1.split(' ').next()
    });
    Ok(kind.is_some_and(|kind| kind != "tmpfs"))
}

#[cfg(not(target_os = "linux"))]
fn is_users_own(_missing: &Path) -> io::Result<bool> {
    Ok(true)
}

/// Creates a file that only this user can read, and waits until it is on the disk.
fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

/// Reads any whole number and moves it into the range from `MIN` to `MAX`.
fn limited<'de, D: Deserializer<'de>, const MIN: u32, const MAX: u32>(
    deserializer: D,
) -> Result<u32, D::Error> {
    let number = i64::deserialize(deserializer)?;
    Ok(number.clamp(MIN.into(), MAX.into()) as u32)
}

/// Whether the detector would treat the two phrases as one.
fn same(a: &str, b: &str) -> bool {
    contains(a, b) && contains(b, a)
}

fn contains(text: &str, phrase: &str) -> bool {
    let detector = Detector::new(&[Kind::Phrase].into(), &[phrase.to_owned()]);
    !detector.find(text).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A settings file in a new folder, which is removed at the end of the test.
    struct TestFile(PathBuf);

    impl TestFile {
        fn new(text: &str) -> Self {
            let random = RandomState::new().build_hasher().finish();
            let folder = std::env::temp_dir().join(format!("pii-guard-test-{random:016x}"));
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("config.toml"), text).unwrap();
            Self(folder)
        }

        fn path(&self) -> PathBuf {
            self.0.join("config.toml")
        }
    }

    impl Drop for TestFile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn load(text: &str) -> io::Result<Config> {
        Config::read(&TestFile::new(text).path())
    }

    #[test]
    fn no_file_means_defaults() {
        let file = TestFile::new("");
        let missing = file.0.join("missing").join("config.toml");
        assert_eq!(Config::read(&missing).unwrap(), Config::default());
    }

    #[test]
    fn saving_replaces_the_file_with_a_private_one() {
        let file = TestFile::new("fps = 24");
        let mut open_before = fs::File::open(file.path()).unwrap();
        let config = Config {
            hide: [Kind::Email, Kind::PaymentCard].into(),
            phrases: vec!["Zażółć \"gęślą\"\njaźń".into()],
            on_secret: OnSecret::CoverPicture,
            match_background: true,
            delay_ms: 3000,
            fps: 60,
            max_height: 720,
            cursor: false,
        };
        config.write(&file.path()).unwrap();

        assert_eq!(Config::read(&file.path()).unwrap(), config);
        // A program that was reading during the save still sees all of the old file.
        assert_eq!(io::read_to_string(&mut open_before).unwrap(), "fps = 24");
        assert_eq!(fs::read_dir(&file.0).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(file.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn unknown_settings_are_ignored() {
        let config = load("phrases = [\"Nightjar\"]\nnew = 1\n[newer]\nx = true").unwrap();
        assert_eq!(config.phrases, ["Nightjar"]);
        assert_eq!(config.hide, Kind::ALL.into());
    }

    #[test]
    fn errors_give_the_line_but_never_the_text() {
        for text in [
            "fps = 30\nhide = [\"email\", \"Nightjar\"]",
            "fps = 30\nphrases = \"Nightjar\"",
            "fps = 30\nphrases = [\"Nightjar",
        ] {
            let error = load(text).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(error.to_string().contains("line 2"), "{error}");
            assert!(!format!("{error} {error:?}").contains("Nightjar"));
        }
    }

    #[test]
    fn loaded_numbers_stay_in_range() {
        let numbers = |delay_ms: i64, fps: i64, max_height: i64| {
            let text = format!("delay_ms = {delay_ms}\nfps = {fps}\nmax_height = {max_height}");
            let config = load(&text).unwrap();
            (config.delay_ms, config.fps, config.max_height)
        };
        assert_eq!(numbers(999, 4, 359), (1000, 5, 360));
        assert_eq!(numbers(1001, 6, 361), (1001, 6, 361));
        assert_eq!(numbers(9999, 59, 2159), (9999, 59, 2159));
        assert_eq!(numbers(10_001, 61, 2161), (10_000, 60, 2160));
        assert_eq!(numbers(-1, i64::MIN, i64::MAX), (1000, 5, 2160));
    }

    #[test]
    fn debug_output_leaves_out_phrases() {
        let config = Config {
            phrases: vec!["Nightjar".into()],
            ..Config::default()
        };
        assert!(!format!("{config:?}").contains("Nightjar"));
    }

    fn with_phrases(phrases: &[&str]) -> Config {
        Config {
            phrases: phrases.iter().map(|p| p.to_string()).collect(),
            ..Config::default()
        }
    }

    #[test]
    fn adding_trims_and_rejects_duplicates() {
        let mut config = with_phrases(&["Café Łódź"]);
        assert_eq!(config.add_phrase(" CAFE\u{A0} LODZ "), Err(DuplicatePhrase));
        assert_eq!(config.add_phrase(" \n"), Ok(false));
        assert_eq!(config.phrases, ["Café Łódź"]);
        // Containing another phrase, or being part of one, does not make a duplicate.
        assert_eq!(config.add_phrase(" Café "), Ok(true));
        assert_eq!(config.add_phrase("Café Łódź 2"), Ok(true));
        assert_eq!(config.phrases, ["Café Łódź", "Café", "Café Łódź 2"]);
    }

    #[test]
    fn editing_changes_only_the_chosen_phrase() {
        let mut config = with_phrases(&["Nightjar", "Café"]);
        assert_eq!(config.edit_phrase(1, "NIGHTJAR"), Err(DuplicatePhrase));
        assert_eq!(config.edit_phrase(1, "Café"), Ok(false));
        assert_eq!(config.edit_phrase(1, " "), Ok(false));
        assert_eq!(config.edit_phrase(2, "Skylark"), Ok(false));
        assert_eq!(config.phrases, ["Nightjar", "Café"]);
        // Another spelling of the phrase being edited is a change, not a duplicate.
        assert_eq!(config.edit_phrase(1, "CAFE"), Ok(true));
        assert_eq!(config.edit_phrase(0, "  Skylark  "), Ok(true));
        assert_eq!(config.phrases, ["Skylark", "CAFE"]);
    }
}
