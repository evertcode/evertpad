//! Remembers the open tabs and the text that is not saved, like Notepad++.
//!
//! The folder contains:
//! - `session.json`: the list of tabs,
//! - `backup/<id>.txt`: the text of each tab with unsaved changes,
//! - `lock`: only one Evertpad window at a time can use the session.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::text_file::{FileKind, TextFormat};

const MAX_RECENT: usize = 20;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedSession {
    pub active: usize,
    pub tabs: Vec<SavedTab>,
    /// Old sessions do not have this.
    #[serde(default)]
    pub folder: Option<SavedFolder>,
    #[serde(default)]
    pub settings: Settings,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `None`: use the theme of the system.
    pub dark: Option<bool>,
    pub font_size: Option<f32>,
    /// The last files that were opened. The newest is the first.
    pub recent: Vec<PathBuf>,
}

impl Settings {
    pub fn add_recent(&mut self, path: PathBuf) {
        self.recent.retain(|recent| *recent != path);
        self.recent.insert(0, path);
        self.recent.truncate(MAX_RECENT);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedFolder {
    pub path: PathBuf,
    pub visible: bool,
    /// The width of the panel, in pixels.
    pub width: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SavedTab {
    Log {
        path: PathBuf,
        #[serde(default)]
        bookmarks: Vec<usize>,
    },
    /// Several logs in one tab.
    Joined {
        paths: Vec<PathBuf>,
        bookmarks: Vec<usize>,
    },
    Editor(SavedEditor),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedEditor {
    /// Also the name of the backup file.
    pub id: String,
    pub path: Option<PathBuf>,
    /// The title of a tab that has no file yet.
    pub name: String,
    pub kind: FileKind,
    /// True if the user chose the kind. If not, it comes from the extension.
    #[serde(default)]
    pub chosen_kind: bool,
    /// True if there is a backup with unsaved text.
    pub unsaved: bool,
    pub format: TextFormat,
    pub modified: Option<SystemTime>,
}

/// The text of one tab, ready to write. `revision` changes with every edit.
pub struct Backup<T> {
    pub id: String,
    pub revision: u64,
    pub text: T,
}

#[derive(Default)]
struct Written {
    /// Number of the last snapshot, so an old one never replaces a new one.
    snapshot: u64,
    session: Option<SavedSession>,
    revisions: HashMap<String, u64>,
}

#[derive(Clone)]
pub struct SessionStore(Arc<Inner>);

struct Inner {
    folder: PathBuf,
    snapshots: AtomicU64,
    written: Mutex<Written>,
    /// The lock ends when this file is closed, even after a crash.
    _lock: File,
}

pub fn default_folder() -> Option<PathBuf> {
    data_folder("Evertpad")
}

fn data_folder(app: &str) -> Option<PathBuf> {
    let var = |name: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    if let Some(folder) = var(&format!("{}_HOME", app.to_uppercase())) {
        return Some(folder);
    }
    if cfg!(target_os = "macos") {
        Some(var("HOME")?.join("Library/Application Support").join(app))
    } else if cfg!(windows) {
        Some(var("APPDATA")?.join(app))
    } else {
        let data = var("XDG_DATA_HOME").or_else(|| Some(var("HOME")?.join(".local/share")));
        Some(data?.join(app.to_lowercase()))
    }
}

/// Evertpad had another name before: Logpad. Bring its tabs and unsaved text.
pub fn move_old_folder(new: &Path) -> Result<()> {
    match data_folder("Logpad") {
        Some(old) => move_folder(&old, new),
        None => Ok(()),
    }
}

fn move_folder(old: &Path, new: &Path) -> Result<()> {
    if old == new || new.join("session.json").exists() || !old.join("session.json").exists() {
        return Ok(());
    }
    // The other program must not write in the folder while it moves.
    let lock = File::create(old.join("lock"))?;
    if lock.try_lock().is_err() {
        bail!("Close Logpad, and then open Evertpad again to see your tabs");
    }
    drop(lock); // Windows cannot move a folder with an open file.
    if let Some(parent) = new.parent() {
        fs::create_dir_all(parent)?;
    }
    // Only works if the folder is empty, so nothing is lost.
    fs::remove_dir(new).ok();
    fs::rename(old, new).with_context(|| {
        let (old, new) = (old.display(), new.display());
        format!("Cannot move your tabs from {old} to {new}")
    })
}

pub fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{:x}-{count}", time.as_nanos())
}

impl SessionStore {
    /// Returns `None` if another Evertpad is already using the session.
    pub fn open(folder: &Path) -> Result<Option<Self>> {
        let backups = folder.join("backup");
        fs::create_dir_all(&backups)
            .with_context(|| format!("Cannot create {}", backups.display()))?;
        #[cfg(unix)]
        {
            // The backups can be private: only this user can read them.
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
        }
        let lock = File::create(folder.join("lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        Ok(Some(Self(Arc::new(Inner {
            folder: folder.to_path_buf(),
            snapshots: AtomicU64::new(0),
            written: Mutex::default(),
            _lock: lock,
        }))))
    }

    fn session_path(&self) -> PathBuf {
        self.0.folder.join("session.json")
    }

    fn backup_path(&self, id: &str) -> PathBuf {
        self.0.folder.join("backup").join(format!("{id}.txt"))
    }

    pub fn load(&self) -> Result<SavedSession> {
        let path = self.session_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SavedSession::default());
            }
            Err(error) => return Err(error).context("Cannot read the last session"),
        };
        let session = match serde_json::from_slice::<SavedSession>(&bytes) {
            Ok(session) => session,
            Err(error) => {
                // Keep the damaged file and all the backups: a person can
                // still get the text back by hand.
                let bad = self.0.folder.join(format!("session-{}.bad", new_id()));
                fs::rename(&path, &bad)?;
                let folder = self.0.folder.display();
                return Err(error).with_context(|| {
                    format!("The last session is damaged. Your unsaved text is in {folder}")
                });
            }
        };
        self.0.written.lock().unwrap().session = Some(session.clone());
        Ok(session)
    }

    pub fn read_backup(&self, id: &str) -> Result<String> {
        let path = self.backup_path(id);
        fs::read_to_string(&path).with_context(|| format!("Cannot read {}", path.display()))
    }

    /// Call this on the UI thread, when the snapshot is taken.
    pub fn next_snapshot(&self) -> u64 {
        self.0.snapshots.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Write what changed since the last time. Safe to call from any thread.
    pub fn write<T: ToString>(
        &self,
        snapshot: u64,
        session: SavedSession,
        backups: Vec<Backup<T>>,
    ) -> Result<()> {
        let mut written = self.0.written.lock().unwrap();
        if snapshot < written.snapshot {
            return Ok(());
        }
        written.snapshot = snapshot;

        // 1. The text. 2. The list of tabs. 3. Delete old backups. If the
        // computer stops in the middle, no text is lost.
        for backup in backups {
            if written.revisions.get(&backup.id) == Some(&backup.revision) {
                continue;
            }
            write_atomic(
                &self.backup_path(&backup.id),
                backup.text.to_string().as_bytes(),
            )?;
            written.revisions.insert(backup.id, backup.revision);
        }
        if written.session.as_ref() == Some(&session) {
            return Ok(());
        }
        write_atomic(&self.session_path(), &serde_json::to_vec_pretty(&session)?)?;

        // Delete only the backups that belonged to our own tabs.
        let needed = backup_ids(&session);
        if let Some(old) = &written.session {
            for id in backup_ids(old).difference(&needed) {
                fs::remove_file(self.backup_path(id)).ok();
            }
        }
        written.revisions.retain(|id, _| needed.contains(id));
        written.session = Some(session);
        Ok(())
    }
}

fn backup_ids(session: &SavedSession) -> HashSet<String> {
    let tabs = session.tabs.iter();
    tabs.filter_map(|tab| match tab {
        SavedTab::Editor(editor) if editor.unsaved => Some(editor.id.clone()),
        _ => None,
    })
    .collect()
}

/// Write a new file, then rename it. The old file stays good if this fails.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let temporary = path.with_extension("tmp");
    let write = || -> std::io::Result<()> {
        let mut file = File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    };
    write().with_context(|| format!("Cannot write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, unsaved: bool) -> SavedSession {
        SavedSession {
            folder: Some(SavedFolder {
                path: "/logs".into(),
                visible: true,
                width: 250.,
            }),
            settings: Settings {
                dark: Some(true),
                font_size: Some(15.),
                recent: vec!["/logs/a.log".into()],
            },
            active: 0,
            tabs: vec![SavedTab::Editor(SavedEditor {
                id: id.into(),
                path: None,
                name: "Untitled 1".into(),
                kind: FileKind::Json,
                chosen_kind: true,
                unsaved,
                format: TextFormat::default(),
                modified: Some(SystemTime::now()),
            })],
        }
    }

    fn backup(id: &str, revision: u64, text: &str) -> Vec<Backup<String>> {
        vec![Backup {
            id: id.into(),
            revision,
            text: text.into(),
        }]
    }

    #[test]
    fn unsaved_text_comes_back() {
        let folder = tempfile::tempdir().unwrap();
        let saved = session("a", true);
        {
            let store = SessionStore::open(folder.path()).unwrap().unwrap();
            assert_eq!(store.load().unwrap(), SavedSession::default());
            let (first, second) = (store.next_snapshot(), store.next_snapshot());
            store
                .write(second, saved.clone(), backup("a", 2, "new ñ"))
                .unwrap();
            // A slow, old snapshot must not replace the new one.
            store
                .write(first, saved.clone(), backup("a", 1, "old"))
                .unwrap();
        }
        let store = SessionStore::open(folder.path()).unwrap().unwrap();
        assert_eq!(store.load().unwrap(), saved);
        assert_eq!(store.read_backup("a").unwrap(), "new ñ");

        // After a real save the backup is not needed.
        let snapshot = store.next_snapshot();
        store
            .write::<String>(snapshot, session("a", false), vec![])
            .unwrap();
        assert!(store.read_backup("a").is_err());
    }

    #[test]
    fn old_sessions_still_load() {
        let old = r#"{"active":0,"tabs":[{"Log":{"path":"/a.log"}}]}"#;
        let session: SavedSession = serde_json::from_str(old).unwrap();
        let (path, bookmarks) = ("/a.log".into(), vec![]);
        assert_eq!(session.tabs, [SavedTab::Log { path, bookmarks }]);
        assert_eq!(session.settings, Settings::default());
    }

    #[test]
    fn recent_files_have_no_repeats() {
        let mut settings = Settings::default();
        for n in [1, 2, 1].into_iter().chain(10..28) {
            settings.add_recent(format!("/{n}").into());
        }
        assert_eq!(settings.recent.len(), MAX_RECENT);
        assert_eq!(settings.recent[0], Path::new("/27"));
        assert_eq!(settings.recent[18], Path::new("/1"));
        assert_eq!(settings.recent[19], Path::new("/2"));
    }

    #[test]
    fn tabs_move_from_the_old_name() {
        let home = tempfile::tempdir().unwrap();
        let (old, new) = (home.path().join("logpad"), home.path().join("a/evertpad"));
        move_folder(&old, &new).unwrap(); // No old folder: nothing to do.
        assert!(!new.exists());
        {
            let store = SessionStore::open(&old).unwrap().unwrap();
            let snapshot = store.next_snapshot();
            let saved = session("a", true);
            store
                .write(snapshot, saved, backup("a", 1, "text"))
                .unwrap();
            // The old program is still open.
            assert!(move_folder(&old, &new).is_err());
        }
        fs::create_dir_all(&new).unwrap();
        move_folder(&old, &new).unwrap();
        assert!(!old.exists());
        {
            let store = SessionStore::open(&new).unwrap().unwrap();
            assert_eq!(store.read_backup("a").unwrap(), "text");
            assert_eq!(store.load().unwrap().tabs.len(), 1);
        }
        // A new session is never replaced by an old one.
        fs::create_dir(&old).unwrap();
        fs::write(old.join("session.json"), "{}").unwrap();
        move_folder(&old, &new).unwrap();
        assert!(old.exists() && new.join("backup/a.txt").exists());
    }

    #[test]
    fn only_one_window_owns_the_session() {
        let folder = tempfile::tempdir().unwrap();
        let store = SessionStore::open(folder.path()).unwrap();
        assert!(store.is_some());
        assert!(SessionStore::open(folder.path()).unwrap().is_none());
        drop(store);
        assert!(SessionStore::open(folder.path()).unwrap().is_some());
    }

    #[test]
    fn damaged_session_keeps_the_backups() {
        let folder = tempfile::tempdir().unwrap();
        let store = SessionStore::open(folder.path()).unwrap().unwrap();
        let snapshot = store.next_snapshot();
        store
            .write(snapshot, session("a", true), backup("a", 1, "text"))
            .unwrap();
        fs::write(store.session_path(), "{oops").unwrap();
        assert!(store.load().is_err());
        let store = SessionStore(Arc::clone(&store.0));
        assert_eq!(store.read_backup("a").unwrap(), "text");
        assert_eq!(store.load().unwrap(), SavedSession::default());
    }
}
