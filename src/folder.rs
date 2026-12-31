//! Lists folders and finds files by their name.

use std::{
    cmp::Reverse,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use ignore::WalkBuilder;

/// Show only this many files when the user looks for a name.
pub const MAX_FOUND: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub is_folder: bool,
}

/// Everything in a folder: first the folders, then the files, sorted by name.
pub fn list(folder: &Path) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        entries.push(Entry {
            name: entry.file_name().to_string_lossy().into_owned(),
            // This also works for links to folders.
            is_folder: path.is_dir(),
            path,
        });
    }
    entries
        .sort_by_cached_key(|entry| (!entry.is_folder, sort_key(&entry.name), entry.name.clone()));
    Ok(entries)
}

/// Makes `app.log.2` come before `app.log.10`, by adding zeros to the numbers.
fn sort_key(name: &str) -> String {
    let mut key = String::new();
    let mut digits = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else {
            if !digits.is_empty() {
                key.push_str(&format!("{digits:0>20}"));
                digits.clear();
            }
            key.push(c);
        }
    }
    if !digits.is_empty() {
        key.push_str(&format!("{digits:0>20}"));
    }
    key
}

#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    /// Paths from the folder, best results first.
    pub files: Vec<PathBuf>,
    pub too_many: bool,
}

/// Find files by name. All the words of `query` must be in the path. Hidden
/// files are skipped, like in the text search.
pub fn find(folder: &Path, query: &str, cancel: &AtomicBool) -> Found {
    // On Windows, the user can type "/" or "\".
    let query = query.to_lowercase().replace('\\', "/");
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut found = Vec::new();
    let walker = WalkBuilder::new(folder)
        .standard_filters(false)
        .hidden(true)
        .build();
    for entry in walker {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entry) = entry else {
            continue; // A folder that we cannot read.
        };
        if entry.file_type().is_none_or(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path().strip_prefix(folder).unwrap_or(entry.path());
        let text = path.to_string_lossy().to_lowercase().replace('\\', "/");
        if !words.iter().all(|word| text.contains(word)) {
            continue;
        }
        let name = text.rsplit('/').next().unwrap_or_default();
        // Words in the file name are better than words in a folder name.
        let in_name = words.iter().filter(|word| name.contains(*word)).count();
        let starts = words.first().is_some_and(|word| name.starts_with(word));
        let rank = (Reverse(in_name), Reverse(starts), text.len(), text);
        found.push((rank, path.to_path_buf()));
    }
    found.sort();
    let too_many = found.len() > MAX_FOUND;
    let files = found.into_iter().take(MAX_FOUND);
    Found {
        files: files.map(|(_, path)| path).collect(),
        too_many,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for file in files {
            let path = dir.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        dir
    }

    #[test]
    fn folders_are_first() {
        let dir = folder(&["b.log", "A.log", "z/1.txt", "C/1.txt", ".env"]);
        let entries = list(dir.path()).unwrap();
        let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["C", "z", ".env", "A.log", "b.log"]);
        assert!(entries[1].is_folder && !entries[2].is_folder);
        assert!(list(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn numbers_are_in_order() {
        let dir = folder(&[
            "app.log.10",
            "app.log",
            "app.log.2",
            "2026-01-10.log",
            "2026-01-9.log",
        ]);
        let entries = list(dir.path()).unwrap();
        let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
        let expected = [
            "2026-01-9.log",
            "2026-01-10.log",
            "app.log",
            "app.log.2",
            "app.log.10",
        ];
        assert_eq!(names, expected);
    }

    #[test]
    fn finds_files_by_name() {
        let dir = folder(&[
            "app/readme.txt",
            "logs/app.log",
            "logs/old/my-app.log",
            "logs/other.log",
            ".git/app.log",
        ]);
        let find = |query| {
            let found = find(dir.path(), query, &AtomicBool::new(false));
            let names = found.files.iter();
            names
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            find("APP"),
            ["logs/app.log", "logs/old/my-app.log", "app/readme.txt"]
        );
        assert_eq!(find("old .log"), ["logs/old/my-app.log"]);
        assert_eq!(find("logs\\app"), ["logs/app.log"]);
        assert!(find("nothing").is_empty());
    }

    #[test]
    fn shows_a_limited_number_of_files() {
        let names: Vec<String> = (0..MAX_FOUND + 5).map(|n| format!("{n}.log")).collect();
        let dir = folder(&names.iter().map(String::as_str).collect::<Vec<_>>());
        let found = find(dir.path(), "log", &AtomicBool::new(false));
        assert_eq!((found.files.len(), found.too_many), (MAX_FOUND, true));
    }
}
