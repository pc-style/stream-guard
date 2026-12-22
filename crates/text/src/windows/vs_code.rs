//! Recognises VS Code, Cursor and the other editors made from it.

use std::path::Path;

/// Whether a program is one of them, going by the files it comes with. When they can't be listed,
/// it could be.
pub(super) fn is_vs_code(program: &Path) -> bool {
    let has_editor = |folder: &Path| folder.join("resources/app/out/vs").is_dir();
    let Some(folder) = program.parent() else {
        return true;
    };
    // Newer versions keep everything but the program itself in a folder named after the version.
    has_editor(folder)
        || folder.read_dir().map_or(true, |mut files| {
            files.any(|file| file.map_or(true, |file| has_editor(&file.path())))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, fs, process};

    #[test]
    fn an_editor_is_known_by_its_files_and_not_its_name() {
        let root = env::temp_dir().join(format!("pii-guard-vs-code-{}", process::id()));
        let program = |folder: &str, inside: &str| {
            let folder = root.join(folder);
            fs::create_dir_all(folder.join(inside)).unwrap();
            folder.join("Some App.exe")
        };
        let flat = program("flat", "resources/app/out/vs/workbench");
        let versioned = program("versioned", "0958016b2a/resources/app/out/vs/workbench");
        let chat = program("chat", "resources/app/out/main");
        let found = [&flat, &versioned, &chat].map(|program| is_vs_code(program));
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(found, [true, true, false]);
        // Its folder is gone, so there is nothing to go by.
        assert!(is_vs_code(&chat));
    }
}
