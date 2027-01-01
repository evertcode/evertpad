//! The main window: toolbar, tabs and status bar.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

use anyhow::Context as _;
use gpui_kit::{
    assets::IconName as Lucide,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, Theme,
        ThemeMode, TitleBar, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        checkbox::Checkbox,
        command::{Command, CommandItem, CommandState},
        dialog::DialogButtonProps,
        h_flex,
        input::{Input, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        popover::Popover,
        resizable::{ResizableState, h_resizable, resizable_panel},
        status_bar::StatusBar,
        tab::{Tab, TabBar},
        v_flex,
    },
    prelude::*,
    *,
};

use crate::{
    compare_view::CompareView,
    document::Document,
    editor_view::{EditorView, FormatStyle},
    folder_panel::{FolderEvent, FolderPanel},
    log_source,
    log_view::{BookmarksChanged, LogView},
    search_view::{FilesChanged, OpenHit, SearchView},
    session::{
        self, Backup, SavedEditor, SavedFolder, SavedSession, SavedTab, SessionStore, Settings,
    },
    text_file::{self, FileKind, TextFile, TextFormat},
    zoom,
};

actions!(
    evertpad,
    [
        NewFile,
        OpenFile,
        Save,
        SaveAs,
        CloseTab,
        ReopenTab,
        NextTab,
        PreviousTab,
        GoToLine,
        FormatText,
        MinifyText,
        FindInFiles,
        FindFileName,
        ToggleFolder,
        ToggleTheme,
        ToggleTree,
        BiggerText,
        SmallerText,
        NormalText,
        Quit
    ]
);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(main_key!("n"), NewFile, None),
        KeyBinding::new(main_key!("o"), OpenFile, None),
        KeyBinding::new(main_key!("s"), Save, None),
        KeyBinding::new(main_key!("shift-s"), SaveAs, None),
        KeyBinding::new(main_key!("w"), CloseTab, None),
        KeyBinding::new(main_key!("shift-t"), ReopenTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new(main_key!("g"), GoToLine, None),
        KeyBinding::new(main_key!("shift-f"), FindInFiles, None),
        KeyBinding::new(main_key!("p"), FindFileName, None),
        KeyBinding::new(main_key!("b"), ToggleFolder, None),
        KeyBinding::new(main_key!("t"), ToggleTree, None),
        // The key "+" needs Shift on some keyboards and not on others.
        KeyBinding::new(main_key!("="), BiggerText, None),
        KeyBinding::new(main_key!("+"), BiggerText, None),
        KeyBinding::new(main_key!("shift-="), BiggerText, None),
        KeyBinding::new(main_key!("-"), SmallerText, None),
        KeyBinding::new(main_key!("0"), NormalText, None),
        KeyBinding::new("alt-shift-f", FormatText, None),
        KeyBinding::new(main_key!("q"), Quit, None),
    ]);
}

/// Unsaved text is written to the backup this long after an edit.
const BACKUP_DELAY: Duration = Duration::from_secs(1);
const FOLDER_WIDTH: f32 = 240.;
/// How many closed tabs we remember.
const MAX_CLOSED: usize = 50;
/// Scroll this much with Ctrl to change the size of the text one step.
const ZOOM_SCROLL: f32 = 20.;

/// The tab that the user is dragging, drawn next to the mouse.
struct DraggedTab {
    title: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .text_sm()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.title.clone())
    }
}

#[derive(Clone)]
enum Content {
    Editor(Entity<EditorView>),
    Log(Entity<LogView>),
    Search(Entity<SearchView>),
    Compare(Entity<CompareView>),
}

impl Content {
    fn path(&self, cx: &App) -> Option<PathBuf> {
        match self {
            Self::Editor(editor) => editor.read(cx).path().map(Path::to_path_buf),
            Self::Log(log) => log.read(cx).path().map(Path::to_path_buf),
            Self::Search(_) | Self::Compare(_) => None,
        }
    }

    fn title(&self, cx: &App) -> SharedString {
        match self {
            Self::Editor(editor) if editor.read(cx).path().is_none() => {
                return editor.read(cx).name().to_string().into();
            }
            Self::Log(log) => return log.read(cx).title(),
            Self::Search(_) => return "Search".into(),
            Self::Compare(compare) => return compare.read(cx).title(),
            _ => {}
        }
        let path = self.path(cx).unwrap_or_default();
        let name = path.file_name().unwrap_or(path.as_os_str());
        name.to_string_lossy().into_owned().into()
    }

    /// For search and compare. `None` for tabs that are not files.
    fn document(&self, cx: &App) -> Option<Document> {
        let editor = match self {
            Self::Editor(editor) => Some(editor.downgrade()),
            Self::Log(log) if log.read(cx).path().is_some() => None,
            Self::Log(_) | Self::Search(_) | Self::Compare(_) => return None,
        };
        Some(Document {
            title: self.title(cx),
            path: self.path(cx),
            editor,
        })
    }

    /// What to write in the session.
    fn to_saved(&self, cx: &App) -> Option<SavedTab> {
        match self {
            Self::Log(log) => {
                let log = log.read(cx);
                let bookmarks = log.bookmarks();
                Some(match log.path().map(Path::to_path_buf) {
                    Some(path) => SavedTab::Log { path, bookmarks },
                    None => SavedTab::Joined {
                        paths: log.paths().to_vec(),
                        bookmarks,
                    },
                })
            }
            Self::Editor(editor) => Some(SavedTab::Editor(editor.read(cx).to_saved())),
            // These tabs are quick to make again, so we do not save them.
            Self::Search(_) | Self::Compare(_) => None,
        }
    }

    fn is_dirty(&self, cx: &App) -> bool {
        matches!(self, Self::Editor(editor) if editor.read(cx).is_dirty())
    }

    fn focus(&self, window: &mut Window, cx: &mut App) {
        let handle = match self {
            Self::Editor(editor) => editor.focus_handle(cx),
            Self::Log(log) => log.focus_handle(cx),
            Self::Search(search) => search.focus_handle(cx),
            Self::Compare(compare) => compare.focus_handle(cx),
        };
        handle.focus(window, cx);
    }
}

struct OpenTab {
    content: Content,
    /// Redraw the title and the status bar when the content changes.
    _changes: Subscription,
}

pub struct Workspace {
    tabs: Vec<OpenTab>,
    active: usize,
    /// Has the focus when there are no tabs, so the shortcuts still work.
    focus_handle: FocusHandle,
    folder: Entity<FolderPanel>,
    folder_visible: bool,
    /// The width from the last session.
    folder_width: f32,
    panels: Entity<ResizableState>,
    settings: Settings,
    /// Closed tabs, with the place they had. The last one is the newest.
    closed: Vec<(usize, SavedTab)>,
    zoom_scroll: f32,
    /// `None` if the tabs cannot be remembered, for example because another
    /// Evertpad window is open. Then we ask before we quit with unsaved text.
    session: Option<SessionStore>,
    /// Some while a backup is waiting or being written.
    backup: Option<Task<()>>,
    /// Something changed while a backup was being written.
    backup_again: bool,
    backup_failed: bool,
    /// Checked on each redraw. See `schedule_backup`.
    needs_backup: bool,
    /// Some while the list with the types of file is open.
    kind_list: Option<Entity<CommandState>>,
}

impl Workspace {
    pub fn new(paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let folder = cx.new(|cx| FolderPanel::new(window, cx));
        cx.subscribe_in(&folder, window, |this, _, event, window, cx| match event {
            FolderEvent::OpenFile(path) => this.open_paths(std::slice::from_ref(path), window, cx),
            FolderEvent::ChooseFolder => this.choose_folder(window, cx),
        })
        .detach();
        let this = Self {
            tabs: Vec::new(),
            active: 0,
            focus_handle: cx.focus_handle(),
            folder,
            folder_visible: false,
            folder_width: FOLDER_WIDTH,
            panels: cx.new(|_| ResizableState::default()),
            settings: Settings::default(),
            closed: Vec::new(),
            zoom_scroll: 0.,
            session: None,
            backup: None,
            backup_again: false,
            backup_failed: false,
            needs_backup: false,
            kind_list: None,
        };
        this.focus_handle.focus(window, cx);
        // Notifications need the window to be ready, so wait a moment.
        cx.defer_in(window, move |this, window, cx| {
            this.restore_session(window, cx);
            this.open_paths(&paths, window, cx);
        });
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            view.update(cx, |this, cx| {
                this.quit(&Quit, window, cx);
                false
            })
            .unwrap_or(true)
        });
        this.update_title(window, cx);
        this
    }

    fn active(&self) -> Option<Content> {
        self.tabs.get(self.active).map(|tab| tab.content.clone())
    }

    fn active_editor(&self) -> Option<Entity<EditorView>> {
        match self.active()? {
            Content::Editor(editor) => Some(editor),
            _ => None,
        }
    }

    fn show_error(&self, error: impl std::fmt::Display, window: &mut Window, cx: &mut App) {
        window.push_notification(Notification::error(error.to_string()), cx);
    }

    // ----- Session -----

    fn restore_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = session::default_folder() else {
            return;
        };
        if let Err(error) = session::move_old_folder(&folder) {
            // Without a session, the old tabs can still move the next time.
            self.show_error(format!("{error:#}"), window, cx);
            return;
        }
        let store = match SessionStore::open(&folder) {
            Ok(Some(store)) => store,
            Ok(None) => {
                let message = "Evertpad is already open. This window will not remember its tabs.";
                window.push_notification(Notification::warning(message), cx);
                return;
            }
            Err(error) => {
                self.show_error(format!("{error:#}"), window, cx);
                return;
            }
        };
        let saved = store.load().unwrap_or_else(|error| {
            self.show_error(format!("{error:#}"), window, cx);
            SavedSession::default()
        });
        if let Some(dark) = saved.settings.dark {
            self.set_dark(dark, window, cx);
        }
        if let Some(size) = saved.settings.font_size {
            zoom::set_size(size, cx);
        }
        self.settings = saved.settings;
        for (ix, tab) in saved.tabs.into_iter().enumerate() {
            match Self::restore_tab(Some(&store), tab, window, cx) {
                Ok(content) => {
                    let tab = self.make_tab(content, cx);
                    self.tabs.push(tab);
                    if ix == saved.active {
                        self.active = self.tabs.len() - 1;
                    }
                }
                Err(error) => self.show_error(format!("{error:#}"), window, cx),
            }
        }
        if let Some(folder) = saved.folder {
            self.folder_visible = folder.visible;
            self.folder_width = folder.width;
            self.folder
                .update(cx, |panel, cx| panel.set_root(folder.path, window, cx));
        }
        self.session = Some(store);
        self.activate(self.active, window, cx);
    }

    fn restore_tab(
        store: Option<&SessionStore>,
        tab: SavedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Content> {
        match tab {
            SavedTab::Log { path, bookmarks } => Self::load_logs(vec![path], bookmarks, window, cx),
            SavedTab::Joined { paths, bookmarks } => Self::load_logs(paths, bookmarks, window, cx),
            SavedTab::Editor(SavedEditor {
                path: Some(path),
                unsaved: false,
                kind,
                chosen_kind,
                ..
            }) => {
                // The file can be different now: maybe it is too big to edit.
                let as_log = Self::check_editable(&path).is_err() && path.exists();
                let content = Self::load(&path, as_log, window, cx)?;
                if let Content::Editor(editor) = &content
                    && chosen_kind
                {
                    editor.update(cx, |editor, cx| editor.choose_kind(kind, window, cx));
                }
                Ok(content)
            }
            SavedTab::Editor(saved) => {
                let text = if saved.unsaved {
                    store
                        .context("There is no backup")?
                        .read_backup(&saved.id)?
                } else {
                    String::new()
                };
                let unsaved = saved.unsaved;
                Ok(Content::Editor(cx.new(|cx| {
                    let mut editor = EditorView::restore(saved, text, window, cx);
                    editor.set_dirty(unsaved);
                    editor
                })))
            }
        }
    }

    fn snapshot(&self, cx: &App) -> (SavedSession, Vec<Backup<Entity<EditorView>>>) {
        let mut backups = Vec::new();
        let mut tabs = Vec::new();
        let mut active = 0;
        for (ix, tab) in self.tabs.iter().enumerate() {
            let Some(saved) = tab.content.to_saved(cx) else {
                continue;
            };
            if let (Content::Editor(editor), SavedTab::Editor(saved)) = (&tab.content, &saved)
                && saved.unsaved
            {
                backups.push(Backup {
                    id: saved.id.clone(),
                    revision: editor.read(cx).revision(),
                    text: editor.clone(),
                });
            }
            tabs.push(saved);
            active += (ix < self.active) as usize;
        }
        let width = self.panels.read(cx).sizes().first().copied();
        let folder = self.folder.read(cx).root().map(|path| SavedFolder {
            path: path.to_path_buf(),
            visible: self.folder_visible,
            width: width.map_or(self.folder_width, |width| width.as_f32()),
        });
        let session = SavedSession {
            folder,
            settings: self.settings.clone(),
            active: active.min(tabs.len().saturating_sub(1)),
            tabs,
        };
        (session, backups)
    }

    /// Returns a function that writes the session. It can run on any thread.
    fn prepare_backup(&self, cx: &App) -> Option<impl FnOnce() -> Result<()> + Send + use<>> {
        let store = self.session.clone()?;
        let (session, backups) = self.snapshot(cx);
        // Copying a rope is very fast: the text itself is shared.
        let backups: Vec<_> = backups
            .into_iter()
            .map(|backup| Backup {
                id: backup.id,
                revision: backup.revision,
                text: backup.text.read(cx).state().read(cx).text().clone(),
            })
            .collect();
        let snapshot = store.next_snapshot();
        Some(move || store.write(snapshot, session, backups))
    }

    /// Something changed: write the backup in a moment.
    fn schedule_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.is_none() {
            return;
        }
        if self.backup.is_some() {
            self.backup_again = true;
            return;
        }
        self.backup = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(BACKUP_DELAY).await;
                let write = this.update(cx, |this, cx| {
                    this.backup_again = false;
                    this.prepare_backup(cx)
                });
                let Ok(Some(write)) = write else {
                    return;
                };
                let result = cx.background_spawn(async move { write() }).await;
                let again = this.update_in(cx, |this, window, cx| {
                    let failed = result.is_err();
                    if let Err(error) = result
                        && !this.backup_failed
                    {
                        // Show this only once, not every second.
                        let message = format!("Your unsaved text has no backup. {error:#}");
                        this.show_error(message, window, cx);
                    }
                    this.backup_failed = failed;
                    if !this.backup_again {
                        this.backup = None;
                    }
                    this.backup_again
                });
                if !again.unwrap_or(false) {
                    return;
                }
            }
        }));
    }

    // ----- Tabs -----

    fn make_tab(&self, content: Content, cx: &mut Context<Self>) -> OpenTab {
        let _changes = match &content {
            Content::Editor(editor) => cx.observe(editor, |this, _, cx| {
                this.needs_backup = true;
                cx.notify();
            }),
            Content::Log(log) => Subscription::join(
                cx.observe(log, |_, _, cx| cx.notify()),
                cx.subscribe(log, |this, _, _: &BookmarksChanged, cx| {
                    this.needs_backup = true;
                    cx.notify();
                }),
            ),
            Content::Search(search) => cx.observe(search, |_, _, cx| cx.notify()),
            Content::Compare(compare) => cx.observe(compare, |_, _, cx| cx.notify()),
        };
        OpenTab { content, _changes }
    }

    fn add_tab(&mut self, content: Content, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.make_tab(content, cx);
        self.tabs.push(tab);
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = ix.min(self.tabs.len().saturating_sub(1));
        match self.active() {
            Some(content) => content.focus(window, cx),
            None => self.focus_handle.focus(window, cx),
        }
        self.update_title(window, cx);
        let current = self.active().and_then(|content| content.path(cx));
        self.folder
            .update(cx, |folder, cx| folder.set_current(current, cx));
        self.needs_backup = true;
        cx.notify();
    }

    fn update_title(&self, window: &mut Window, cx: &App) {
        let title = match self.active() {
            Some(content) => format!("{} — Evertpad", content.title(cx)),
            None => "Evertpad".to_string(),
        };
        window.set_window_title(&title);
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        let content = tab.content.clone();
        let blank = matches!(&content, Content::Editor(editor) if editor.read(cx).is_blank(cx));
        if blank || !content.is_dirty(cx) {
            self.remove_tab(ix, window, cx);
            return;
        }
        let title = format!("Close {} without saving?", content.title(cx));
        self.confirm(
            title,
            "Discard changes",
            window,
            cx,
            move |this, window, cx| {
                // Find the tab again: the order can change while the dialog is open.
                let same = |tab: &OpenTab| match (&tab.content, &content) {
                    (Content::Editor(a), Content::Editor(b)) => a == b,
                    _ => false,
                };
                if let Some(ix) = this.tabs.iter().position(same) {
                    this.remove_tab(ix, window, cx);
                }
            },
        );
    }

    fn remove_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.tabs.remove(ix);
        match tab.content.to_saved(cx) {
            // A text without a file is gone: the user said so.
            Some(SavedTab::Editor(SavedEditor { path: None, .. })) | None => {}
            Some(mut tab) => {
                if let SavedTab::Editor(editor) = &mut tab {
                    editor.unsaved = false;
                }
                self.closed.push((ix, tab));
                if self.closed.len() > MAX_CLOSED {
                    self.closed.remove(0);
                }
            }
        }
        let active = if ix < self.active {
            self.active - 1
        } else {
            self.active
        };
        self.activate(active, window, cx);
    }

    fn reopen_tab(&mut self, _: &ReopenTab, window: &mut Window, cx: &mut Context<Self>) {
        let Some((ix, tab)) = self.closed.pop() else {
            return;
        };
        let path = match &tab {
            SavedTab::Log { path, .. } => Some(path),
            SavedTab::Editor(editor) => editor.path.as_ref(),
            SavedTab::Joined { .. } => None,
        };
        // Maybe the user already opened it again.
        if let Some(open) = path.and_then(|path| self.tab_of(path, cx)) {
            self.activate(open, window, cx);
            return;
        }
        match Self::restore_tab(None, tab, window, cx) {
            Ok(content) => {
                let ix = ix.min(self.tabs.len());
                let tab = self.make_tab(content, cx);
                self.tabs.insert(ix, tab);
                self.activate(ix, window, cx);
            }
            Err(error) => self.show_error(format!("{error:#}"), window, cx),
        }
    }

    fn tab_of(&self, path: &Path, cx: &App) -> Option<usize> {
        let same = |tab: &OpenTab| tab.content.path(cx).as_deref() == Some(path);
        self.tabs.iter().position(same)
    }

    fn move_tab(&mut self, from: usize, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        let active = match self.active {
            active if active == from => to,
            active => {
                let active = if active > from { active - 1 } else { active };
                if active >= to { active + 1 } else { active }
            }
        };
        self.activate(active, window, cx);
    }

    fn confirm(
        &self,
        title: String,
        ok_text: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_ok: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let on_ok = std::rc::Rc::new(on_ok);
        let view = cx.entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let view = view.clone();
            let on_ok = on_ok.clone();
            dialog
                .title(title.clone())
                .description("This cannot be undone.")
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(ok_text)
                        .ok_variant(ButtonVariant::Danger)
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    view.update(cx, |this, cx| on_ok(this, window, cx));
                    true
                })
        });
    }

    // ----- Open -----

    fn open_paths(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        for path in paths {
            if let Err(error) = self.open_path(path, window, cx) {
                self.show_error(format!("{error:#}"), window, cx);
            }
        }
    }

    fn open_path(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        // `dunce` avoids paths like \\?\C:\logs on Windows.
        let path = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if path.is_dir() {
            self.show_folder(path, window, cx);
            return Ok(());
        }
        if let Some(ix) = self.tab_of(&path, cx) {
            self.activate(ix, window, cx);
        } else {
            let as_log = text_file::wants_viewer(&path)?;
            let content = Self::load(&path, as_log, window, cx)?;
            self.add_tab(content, window, cx);
        }
        self.settings.add_recent(path);
        Ok(())
    }

    fn load_logs(
        paths: Vec<PathBuf>,
        bookmarks: Vec<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Content> {
        let source = log_source::open(&paths)?;
        Ok(Content::Log(cx.new(|cx| {
            let mut log = LogView::new(paths, source, window, cx);
            log.set_bookmarks(bookmarks);
            log
        })))
    }

    fn load(
        path: &Path,
        as_log: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Content> {
        if as_log {
            Self::load_logs(vec![path.to_path_buf()], Vec::new(), window, cx)
        } else {
            let file = text_file::load(path)?;
            let path = Some(path.to_path_buf());
            Ok(Content::Editor(cx.new(|cx| {
                EditorView::new(path, String::new(), file, window, cx)
            })))
        }
    }

    fn open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = paths.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(paths))) => this.open_paths(&paths, window, cx),
                Ok(Err(error)) => this.show_error(error, window, cx),
                _ => {} // The user closed the dialog.
            })
            .ok();
        })
        .detach();
    }

    // ----- Folder panel -----

    fn show_folder(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.folder
            .update(cx, |folder, cx| folder.set_root(path, window, cx));
        self.folder_visible = true;
        self.needs_backup = true;
        cx.notify();
    }

    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = paths.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(paths))) => this.open_paths(&paths, window, cx),
                Ok(Err(error)) => this.show_error(error, window, cx),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    fn toggle_folder(&mut self, _: &ToggleFolder, window: &mut Window, cx: &mut Context<Self>) {
        self.folder_visible = !self.folder_visible;
        self.needs_backup = true;
        if self.folder_visible {
            self.use_folder_of_file(window, cx);
        } else {
            // The panel can have the focus, and it is hidden now.
            self.activate(self.active, window, cx);
        }
        cx.notify();
    }

    /// The first time, show the folder of the active file.
    fn use_folder_of_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.folder.read(cx).root().is_none()
            && let Some(path) = self.active().and_then(|content| content.path(cx))
            && let Some(parent) = path.parent()
        {
            self.show_folder(parent.to_path_buf(), window, cx);
        }
    }

    fn find_file_name(&mut self, _: &FindFileName, window: &mut Window, cx: &mut Context<Self>) {
        self.folder_visible = true;
        self.use_folder_of_file(window, cx);
        self.folder
            .update(cx, |folder, cx| folder.focus_name(window, cx));
        cx.notify();
    }

    fn new_file(&mut self, _: &NewFile, window: &mut Window, cx: &mut Context<Self>) {
        let file = TextFile {
            text: String::new(),
            format: TextFormat::default(),
            modified: None,
        };
        let used = |name: &str| self.tabs.iter().any(|tab| tab.content.title(cx) == name);
        let name = (1..)
            .map(|n| format!("Untitled {n}"))
            .find(|name| !used(name))
            .unwrap_or_default();
        let editor = cx.new(|cx| EditorView::new(None, name, file, window, cx));
        self.add_tab(Content::Editor(editor), window, cx);
    }

    /// Show the same file in the other view: editor or log viewer.
    fn switch_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(content) = self.active() else {
            return;
        };
        let Some(path) = content.path(cx) else {
            return;
        };
        if content.is_dirty(cx) {
            self.show_error("Save the file first", window, cx);
            return;
        }
        let as_log = matches!(content, Content::Editor(_));
        let result = if as_log {
            Self::load(&path, true, window, cx)
        } else {
            Self::check_editable(&path).and_then(|()| Self::load(&path, false, window, cx))
        };
        match result {
            Ok(content) => {
                self.tabs[self.active] = self.make_tab(content, cx);
                self.activate(self.active, window, cx);
            }
            Err(error) => self.show_error(format!("{error:#}"), window, cx),
        }
    }

    /// Use other colors for this tab, or the log viewer.
    fn choose_kind(&mut self, kind: FileKind, window: &mut Window, cx: &mut Context<Self>) {
        let in_log_viewer = matches!(self.active(), Some(Content::Log(_)));
        if in_log_viewer != (kind == FileKind::Log) {
            self.switch_view(window, cx);
        }
        // If the view did not change, `switch_view` already said why.
        if kind != FileKind::Log
            && let Some(editor) = self.active_editor()
        {
            editor.update(cx, |editor, cx| editor.choose_kind(kind, window, cx));
        }
    }

    /// The kind of file in the status bar. Click it to choose another one.
    fn render_kind(&self, content: &Content, cx: &Context<Self>) -> impl IntoElement + use<> {
        let current = match content {
            Content::Log(_) => FileKind::Log,
            // In the menu, "Log" is the log viewer.
            _ => match content.document(cx).map(|document| document.kind(cx)) {
                None | Some(FileKind::Log) => FileKind::Text,
                Some(kind) => kind,
            },
        };
        let has_path = content.path(cx).is_some();
        let open = cx.listener(|this, open: &bool, window, cx| {
            this.kind_list = open.then(|| cx.new(|cx| CommandState::new(window, cx)));
            match &this.kind_list {
                // Now the keyboard writes in the search box.
                Some(list) => list.focus_handle(cx).focus(window, cx),
                None => this.focus_active(window, cx),
            }
            cx.notify();
        });
        let popover = Popover::new("kind-list")
            .anchor(Anchor::BottomRight)
            .p_0()
            .trigger(
                Button::new("kind")
                    .ghost()
                    .xsmall()
                    .label(current.label())
                    .tooltip("Choose the type of file"),
            )
            .open(self.kind_list.is_some())
            .on_open_change(open);
        let Some(list) = self.kind_list.clone() else {
            return popover;
        };
        let view = cx.weak_entity();
        popover.content(move |_, _, _| {
            let view = view.clone();
            let items = FileKind::all().map(|kind| {
                let is_log = kind == FileKind::Log;
                CommandItem::new()
                    .label(if is_log {
                        "Log (read only)"
                    } else {
                        kind.label()
                    })
                    .keywords(kind.extensions().iter().map(|ext| format!(".{ext}")))
                    .checked(kind == current)
                    // The log viewer reads from the disk.
                    .disabled(is_log && !has_path)
            });
            Command::new(&list)
                .items(items)
                .placeholder("Type or extension")
                .empty(|_, _, _| "No type with this name")
                .bordered(false)
                .small()
                .w(px(230.))
                .on_confirm(move |ix, window, cx| {
                    view.update(cx, |this, cx| {
                        this.kind_list = None;
                        this.focus_active(window, cx);
                        if let Some(kind) = FileKind::all().nth(ix.row) {
                            this.choose_kind(kind, window, cx);
                        }
                        cx.notify();
                    })
                    .ok();
                })
        })
    }

    fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(content) = self.active() {
            content.focus(window, cx);
        }
    }

    fn check_editable(path: &Path) -> Result<()> {
        if std::fs::metadata(path)?.len() > text_file::MAX_EDITOR_BYTES {
            anyhow::bail!("This file is too big for the editor");
        }
        if log_source::is_gzip(path) {
            anyhow::bail!("This file is compressed, so it is read only");
        }
        Ok(())
    }

    // ----- Join logs -----

    /// Show several logs in one tab. First, ask which ones.
    fn join_logs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let logs = self.tabs.iter().enumerate().filter_map(|(ix, tab)| {
            let Content::Log(log) = &tab.content else {
                return None;
            };
            Some((log.read(cx).path()?.to_path_buf(), ix == self.active))
        });
        let logs: Vec<_> = logs.collect();
        if logs.len() < 2 {
            self.join_other_files(logs.into_iter().map(|(path, _)| path).collect(), window, cx);
            return;
        }
        let chosen = std::rc::Rc::new(std::cell::RefCell::new(logs));
        let view = cx.entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (view, other_view) = (view.clone(), view.clone());
            let (on_ok, on_other) = (chosen.clone(), chosen.clone());
            let paths = |chosen: &[(PathBuf, bool)]| -> Vec<PathBuf> {
                let chosen = chosen.iter().filter(|(_, chosen)| *chosen);
                chosen.map(|(path, _)| path.clone()).collect()
            };
            let logs = chosen.borrow();
            let boxes = logs.iter().enumerate().map(|(ix, (path, on))| {
                let chosen = chosen.clone();
                Checkbox::new(("log", ix))
                    .label(path.display().to_string())
                    .checked(*on)
                    .on_change(move |on, window, _| {
                        chosen.borrow_mut()[ix].1 = *on;
                        window.refresh();
                    })
            });
            let boxes: Vec<_> = boxes.collect();
            drop(logs);
            dialog
                .title("Join logs in time order")
                .width(px(560.))
                .child(
                    v_flex().gap_2().children(boxes).child(
                        Button::new("other-files")
                            .ghost()
                            .small()
                            .label("Add other files…")
                            .on_click(move |_, window, cx| {
                                let paths = paths(&on_other.borrow());
                                window.close_dialog(cx);
                                other_view.update(cx, |this, cx| {
                                    this.join_other_files(paths, window, cx)
                                });
                            }),
                    ),
                )
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Join")
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    let paths = paths(&on_ok.borrow());
                    if paths.len() < 2 {
                        window.push_notification("Choose two logs or more.", cx);
                        return false;
                    }
                    view.update(cx, |this, cx| this.open_joined(paths, window, cx));
                    true
                })
        });
    }

    fn join_other_files(
        &mut self,
        mut logs: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Join".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = paths.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(paths))) => {
                    for path in paths {
                        let path = dunce::canonicalize(&path).unwrap_or(path);
                        if !logs.contains(&path) {
                            logs.push(path);
                        }
                    }
                    if logs.len() < 2 {
                        this.show_error("Choose two logs or more", window, cx);
                    } else {
                        this.open_joined(logs, window, cx);
                    }
                }
                Ok(Err(error)) => this.show_error(error, window, cx),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    fn open_joined(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        match Self::load_logs(paths, Vec::new(), window, cx) {
            Ok(content) => self.add_tab(content, window, cx),
            Err(error) => self.show_error(format!("{error:#}"), window, cx),
        }
    }

    // ----- Search and compare -----

    /// All the open files. The search tab uses this.
    pub fn documents(&self, cx: &App) -> Vec<Document> {
        let tabs = self.tabs.iter();
        tabs.filter_map(|tab| tab.content.document(cx)).collect()
    }

    fn find_in_files(&mut self, _: &FindInFiles, window: &mut Window, cx: &mut Context<Self>) {
        let words = (self.active_editor()).and_then(|editor| editor.read(cx).selected_words(cx));
        let panel = self.folder.read(cx).root().filter(|_| self.folder_visible);
        let folder = (panel.map(Path::to_path_buf))
            .or_else(|| Some(self.active()?.path(cx)?.parent()?.to_path_buf()))
            .or_else(|| std::env::current_dir().ok());
        let existing = self.tabs.iter().position(|tab| {
            // One search tab is enough.
            matches!(tab.content, Content::Search(_))
        });
        let ix = existing.unwrap_or_else(|| {
            let workspace = cx.weak_entity();
            let search = cx.new(|cx| SearchView::new(workspace, folder.as_deref(), window, cx));
            cx.subscribe_in(&search, window, |this, _, hit: &OpenHit, window, cx| {
                this.open_hit(hit, window, cx);
            })
            .detach();
            cx.subscribe_in(
                &search,
                window,
                |this, _, files: &FilesChanged, window, cx| {
                    this.reload_logs(&files.0, window, cx);
                },
            )
            .detach();
            let tab = self.make_tab(Content::Search(search), cx);
            self.tabs.push(tab);
            self.tabs.len() - 1
        });
        if let (Some(words), Content::Search(search)) = (words, &self.tabs[ix].content) {
            search.update(cx, |search, cx| search.set_text(words, window, cx));
        }
        self.activate(ix, window, cx);
        if let Content::Search(search) = &self.tabs[ix].content {
            search.update(cx, |search, cx| search.focus_text(window, cx));
        }
    }

    /// The search tab changed these files, so the lines are in other places.
    fn reload_logs(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        for ix in 0..self.tabs.len() {
            let Content::Log(log) = &self.tabs[ix].content else {
                continue;
            };
            let log = log.read(cx);
            let Some(path) = log.path().filter(|path| paths.iter().any(|p| p == path)) else {
                continue;
            };
            let (path, bookmarks) = (path.to_path_buf(), log.bookmarks());
            match Self::load_logs(vec![path], bookmarks, window, cx) {
                Ok(content) => self.tabs[ix] = self.make_tab(content, cx),
                Err(error) => self.show_error(format!("{error:#}"), window, cx),
            }
        }
    }

    fn open_hit(&mut self, hit: &OpenHit, window: &mut Window, cx: &mut Context<Self>) {
        let editor = hit.document.editor.as_ref().and_then(|e| e.upgrade());
        let tab = editor.and_then(|editor| {
            let same = |tab: &OpenTab| matches!(&tab.content, Content::Editor(e) if *e == editor);
            self.tabs.iter().position(same)
        });
        let opened = match (tab, &hit.document.path) {
            (Some(ix), _) => {
                self.activate(ix, window, cx);
                Ok(())
            }
            (None, Some(path)) => self.open_path(path, window, cx),
            (None, None) => Err(anyhow::anyhow!("This tab was closed")),
        };
        if let Err(error) = opened {
            self.show_error(format!("{error:#}"), window, cx);
            return;
        }
        match self.active() {
            Some(Content::Editor(editor)) => editor.update(cx, |editor, cx| {
                editor.go_to(hit.line, hit.column, window, cx)
            }),
            Some(Content::Log(log)) => {
                log.update(cx, |log, cx| log.show_line(hit.line as usize, window, cx))
            }
            _ => {}
        }
    }

    fn compare(
        &mut self,
        left: Document,
        right: Document,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let compare = cx.new(|cx| CompareView::new(left, right, cx));
        self.add_tab(Content::Compare(compare), window, cx);
    }

    fn compare_with_file(&mut self, left: Document, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Compare".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = paths.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(mut paths))) => {
                    if let Some(path) = paths.pop() {
                        this.compare(left, Document::from_path(path), window, cx);
                    }
                }
                Ok(Err(error)) => this.show_error(error, window, cx),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    fn render_compare_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let content = self.active()?;
        let current = content.document(cx)?;
        let dirty = content.is_dirty(cx);
        let active = self.active;
        let view = cx.weak_entity();
        let button = Button::new("compare")
            .ghost()
            .small()
            .label("Compare")
            .tooltip("Compare this file with another one");
        Some(button.dropdown_menu(move |mut menu, _, cx| {
            let item = |label: String, left: Document, right: Document| {
                let view = view.clone();
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    let (left, right) = (left.clone(), right.clone());
                    view.update(cx, |this, cx| this.compare(left, right, window, cx))
                        .ok();
                })
            };
            if let Some(path) = current.path.clone().filter(|_| dirty) {
                // The old text is on the left, like in most compare tools.
                let mut saved = Document::from_path(path);
                saved.title = format!("{} (saved)", saved.title).into();
                menu = menu.item(item("With the saved file".into(), saved, current.clone()));
            }
            let others = view.read_with(cx, |this, cx| {
                let tabs = this.tabs.iter().enumerate().filter(|(ix, _)| *ix != active);
                tabs.filter_map(|(_, tab)| tab.content.document(cx))
                    .collect::<Vec<_>>()
            });
            for other in others.unwrap_or_default() {
                // Two folders can have files with the same name.
                let name = match &other.path {
                    Some(path) if other.title == current.title => path.display().to_string(),
                    _ => other.title.to_string(),
                };
                menu = menu.item(item(format!("With {name}"), current.clone(), other));
            }
            let (view, current) = (view.clone(), current.clone());
            menu.item(
                PopupMenuItem::new("With another file…").on_click(move |_, window, cx| {
                    let current = current.clone();
                    view.update(cx, |this, cx| this.compare_with_file(current, window, cx))
                        .ok();
                }),
            )
        }))
    }

    // ----- Save -----

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor() else {
            return;
        };
        let Some(path) = editor.read(cx).path().map(Path::to_path_buf) else {
            self.save_as(&SaveAs, window, cx);
            return;
        };
        if editor.read(cx).changed_on_disk() {
            let title = "Another program changed this file. Replace it with your text?";
            self.confirm(
                title.into(),
                "Replace",
                window,
                cx,
                move |this, window, cx| {
                    this.save_editor(&editor, &path, window, cx);
                },
            );
        } else {
            self.save_editor(&editor, &path, window, cx);
        }
    }

    fn save_as(&mut self, _: &SaveAs, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor() else {
            return;
        };
        let path = editor.read(cx).path().map(Path::to_path_buf);
        let folder = path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let name = path.as_deref().and_then(Path::file_name);
        let name = match name {
            Some(name) => name.to_string_lossy().into_owned(),
            None => editor.read(cx).kind().suggested_name(),
        };
        let new_path = cx.prompt_for_new_path(&folder, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let result = new_path.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(path))) => this.save_editor(&editor, &path, window, cx),
                Ok(Err(error)) => this.show_error(error, window, cx),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    fn save_editor(
        &mut self,
        editor: &Entity<EditorView>,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = editor.update(cx, |editor, cx| editor.save_to(path, cx));
        if let Err(error) = result {
            self.show_error(format!("{error:#}"), window, cx);
        }
        self.update_title(window, cx);
    }

    // ----- Other actions -----

    fn reformat(&mut self, style: FormatStyle, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.active_editor() {
            let result = editor.update(cx, |editor, cx| editor.reformat(style, window, cx));
            if let Err(error) = result {
                self.show_error(error, window, cx);
            }
        }
    }

    fn go_to_line(&mut self, _: &GoToLine, window: &mut Window, cx: &mut Context<Self>) {
        let Some(content) = self.active() else {
            return;
        };
        if content.document(cx).is_none() || window.has_active_dialog(cx) {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Line, or line:column"));
        let first_time = std::cell::Cell::new(true);
        window.open_alert_dialog(cx, move |dialog, window, cx| {
            if first_time.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            let content = content.clone();
            let target = input.clone();
            dialog
                .title("Go to line")
                .child(Input::new(&input).aria_label("Line number"))
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    let Some((line, column)) = parse_line(&target.read(cx).value()) else {
                        return false; // Not a number: keep the dialog open.
                    };
                    let content = content.clone();
                    // Wait until the dialog is closed, because it moves the focus.
                    window.defer(cx, move |window, cx| {
                        content.focus(window, cx);
                        match &content {
                            Content::Editor(editor) => editor
                                .update(cx, |editor, cx| editor.go_to(line, column, window, cx)),
                            Content::Log(log) => {
                                log.update(cx, |log, cx| log.go_to_line(line as usize, window, cx))
                            }
                            Content::Search(_) | Content::Compare(_) => {}
                        }
                    });
                    true
                })
        });
    }

    fn toggle_tree(&mut self, _: &ToggleTree, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.active_editor()
            && let Err(error) = editor.update(cx, |editor, cx| editor.toggle_tree(window, cx))
        {
            self.show_error(error, window, cx);
        }
    }

    fn toggle_theme(&mut self, _: &ToggleTheme, window: &mut Window, cx: &mut Context<Self>) {
        let dark = !cx.theme().is_dark();
        self.set_dark(dark, window, cx);
        self.settings.dark = Some(dark);
        self.needs_backup = true;
        cx.notify();
    }

    fn set_dark(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mode = if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        // A new theme can bring its own size.
        let size = zoom::size(cx);
        Theme::change(mode, Some(window), cx);
        zoom::set_size(size, cx);
    }

    fn zoom(&mut self, change: impl FnOnce(&mut App), cx: &mut Context<Self>) {
        change(cx);
        self.settings.font_size = Some(zoom::size(cx));
        self.needs_backup = true;
        cx.notify();
    }

    /// Ctrl and the mouse wheel change the size of the text.
    fn zoom_with_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        self.zoom_scroll += event.delta.pixel_delta(px(ZOOM_SCROLL)).y.as_f32();
        let steps = (self.zoom_scroll / ZOOM_SCROLL).trunc();
        if steps != 0. {
            self.zoom_scroll -= steps * ZOOM_SCROLL;
            self.zoom(|cx| zoom::change(steps.signum(), cx), cx);
        }
    }

    fn quit(&mut self, _: &Quit, window: &mut Window, cx: &mut Context<Self>) {
        // Unsaved text comes back at the next start, so there is no question.
        // If the backup fails, ask as usual.
        if let Some(write) = self.prepare_backup(cx) {
            match write() {
                Ok(()) => {
                    cx.quit();
                    return;
                }
                Err(error) => self.show_error(format!("{error:#}"), window, cx),
            }
        }
        let dirty = self.tabs.iter().filter(|t| t.content.is_dirty(cx)).count();
        if dirty == 0 {
            cx.quit();
            return;
        }
        let title = match dirty {
            1 => "1 file is not saved. Quit anyway?".to_string(),
            n => format!("{n} files are not saved. Quit anyway?"),
        };
        self.confirm(title, "Quit", window, cx, |_, _, cx| cx.quit());
    }

    // ----- Drawing -----

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let editor = self.active_editor();
        let editing = editor.is_some();
        let tree = editor.is_some_and(|editor| editor.read(cx).has_tree());
        let button = |id: &'static str, icon: Icon, tooltip: &'static str| {
            Button::new(id).ghost().small().icon(icon).tooltip(tooltip)
        };
        let is_dark = cx.theme().is_dark();
        TitleBar::new()
            .on_close_window(cx.listener(|this, _, window, cx| this.quit(&Quit, window, cx)))
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        button(
                            "folder",
                            IconName::PanelLeft.into(),
                            "Show or hide the folder",
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_folder(&ToggleFolder, window, cx)
                        })),
                    )
                    .child(button("new", IconName::Plus.into(), "New file").on_click(
                        cx.listener(|this, _, window, cx| this.new_file(&NewFile, window, cx)),
                    ))
                    .child(
                        button("open", IconName::FolderOpen.into(), "Open a file")
                            .label("Open")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_file(&OpenFile, window, cx)
                            })),
                    )
                    .child(self.render_recent_button(cx))
                    .child(
                        button("search", IconName::Search.into(), "Find in files")
                            .label("Search")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.find_in_files(&FindInFiles, window, cx)
                            })),
                    )
                    .children(self.render_compare_button(cx))
                    .when(matches!(self.active(), Some(Content::Log(_))), |this| {
                        this.child(
                            button(
                                "join",
                                Lucide::Merge.into(),
                                "Show several logs in time order",
                            )
                            .label("Join")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.join_logs(window, cx)),
                            ),
                        )
                    })
                    .when(editing, |this| {
                        this.child(Button::new("save").ghost().small().label("Save").on_click(
                            cx.listener(|this, _, window, cx| this.save(&Save, window, cx)),
                        ))
                        .child(
                            Button::new("format")
                                .ghost()
                                .small()
                                .label("Format")
                                .tooltip("Format JSON or XML")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reformat(FormatStyle::Pretty, window, cx)
                                })),
                        )
                        .child(
                            Button::new("tree")
                                .ghost()
                                .small()
                                .label("Tree")
                                .tooltip("Show the structure of JSON or XML")
                                .selected(tree)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_tree(&ToggleTree, window, cx)
                                })),
                        )
                        .child(
                            Button::new("minify")
                                .ghost()
                                .small()
                                .label("Minify")
                                .tooltip("Remove spaces from JSON")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reformat(FormatStyle::Minified, window, cx)
                                })),
                        )
                    }),
            )
            .child(
                h_flex().pr_2().child(
                    button(
                        "theme",
                        if is_dark {
                            IconName::Sun.into()
                        } else {
                            IconName::Moon.into()
                        },
                        "Light or dark theme",
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_theme(&ToggleTheme, window, cx)
                    })),
                ),
            )
    }

    fn render_recent_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let recent = self.settings.recent.clone();
        let view = cx.weak_entity();
        Button::new("recent")
            .ghost()
            .small()
            .icon(Lucide::Clock)
            .tooltip("Last files")
            .disabled(recent.is_empty())
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.max_w(px(700.));
                for path in &recent {
                    let (view, path) = (view.clone(), path.clone());
                    menu = menu.item(PopupMenuItem::new(path.display().to_string()).on_click(
                        move |_, window, cx| {
                            view.update(cx, |this, cx| this.open_recent(&path, window, cx))
                                .ok();
                        },
                    ));
                }
                let view = view.clone();
                menu.separator()
                    .item(
                        PopupMenuItem::new("Clear this list").on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.settings.recent.clear();
                                this.needs_backup = true;
                                cx.notify();
                            })
                            .ok();
                        }),
                    )
            })
    }

    fn open_recent(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if path.exists() {
            self.open_paths(&[path.to_path_buf()], window, cx);
            return;
        }
        self.show_error(format!("{} does not exist", path.display()), window, cx);
        self.settings.recent.retain(|recent| recent != path);
        self.needs_backup = true;
        cx.notify();
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.tabs.iter().enumerate().map(|(ix, tab)| {
            let mut title = tab.content.title(cx).to_string();
            if tab.content.is_dirty(cx) {
                title.insert_str(0, "● ");
            }
            let dragged = tab.content.title(cx);
            let tab = Tab::new()
                .label(title)
                .on_drag(ix, move |_, _, _, cx| {
                    let title = dragged.clone();
                    cx.new(|_| DraggedTab { title })
                })
                .drag_over::<usize>(|style, _, _, cx| style.bg(cx.theme().accent))
                .on_drop(cx.listener(move |this, from: &usize, window, cx| {
                    this.move_tab(*from, ix, window, cx)
                }));
            tab.suffix(
                Button::new(("close-tab", ix))
                    .ghost()
                    .xsmall()
                    .mr_1()
                    .icon(IconName::Close)
                    .tooltip("Close")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_tab(ix, window, cx);
                    })),
            )
        });
        TabBar::new("tabs")
            .selected_index(self.active)
            .on_click(cx.listener(|this, ix: &usize, window, cx| this.activate(*ix, window, cx)))
            .children(tabs.collect::<Vec<_>>())
    }

    fn render_status(&self, content: &Content, cx: &mut Context<Self>) -> impl IntoElement {
        let item = |id: &'static str, label: String| Button::new(id).ghost().xsmall().label(label);
        let switch = |label: &str| {
            item("switch-view", label.to_string())
                .on_click(cx.listener(|this, _, window, cx| this.switch_view(window, cx)))
        };
        let zoomed = zoom::percent(cx) != "100%";
        let zoom = || {
            item("zoom", zoom::percent(cx))
                .tooltip("Normal size")
                .on_click(cx.listener(|this, _, _, cx| this.zoom(zoom::reset, cx)))
        };
        match content {
            Content::Search(search) => StatusBar::new().left(search.read(cx).status()),
            Content::Compare(compare) => StatusBar::new().left(compare.read(cx).status()),
            Content::Log(log) => StatusBar::new()
                .left(log.read(cx).status())
                .when(zoomed, |this| this.right(zoom()))
                .right("Read only")
                .when(log.read(cx).is_plain_file(), |this| {
                    this.right(switch("Open in editor"))
                        .right(self.render_kind(content, cx))
                }),
            Content::Editor(editor) => {
                let view = editor.read(cx);
                let (line, column) = view.cursor(cx);
                let format = view.format();
                let mut encoding = format.encoding.name().to_string();
                if format.bom {
                    encoding.push_str(" BOM");
                }
                let wrap = if view.soft_wrap() { "on" } else { "off" };
                let has_path = view.path().is_some();
                StatusBar::new()
                    .when_some(view.issue().cloned(), |this, issue| {
                        let editor = editor.clone();
                        this.left(item("issue", issue.to_string()).danger().on_click(
                            move |_, window, cx| {
                                let (line, column) = (issue.line - 1, issue.column - 1);
                                editor.update(cx, |editor, cx| {
                                    editor.go_to(line as u32, column as u32, window, cx)
                                });
                            },
                        ))
                    })
                    .when(zoomed, |this| this.right(zoom()))
                    .when(has_path, |this| this.right(switch("Open in log viewer")))
                    .right(
                        item("position", format!("Ln {line}, Col {column}"))
                            .tooltip("Go to line")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.go_to_line(&GoToLine, window, cx)
                            })),
                    )
                    .right(item("wrap", format!("Wrap: {wrap}")).on_click({
                        let editor = editor.clone();
                        move |_, window, cx| {
                            editor.update(cx, |editor, cx| editor.toggle_soft_wrap(window, cx))
                        }
                    }))
                    .right(if format.crlf { "CRLF" } else { "LF" })
                    .right(
                        item("encoding", encoding)
                            .tooltip("Click to save as UTF-8")
                            .on_click({
                                let editor = editor.clone();
                                move |_, _, cx| editor.update(cx, |editor, cx| editor.use_utf8(cx))
                            }),
                    )
                    .right(self.render_kind(content, cx))
            }
        }
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let key = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        let recent = self.settings.recent.iter().take(8).enumerate();
        let recent = recent.map(|(ix, path)| {
            let path = path.clone();
            Button::new(("recent-file", ix))
                .link()
                .small()
                .label(path.display().to_string())
                .on_click(
                    cx.listener(move |this, _, window, cx| this.open_recent(&path, window, cx)),
                )
        });
        let recent: Vec<_> = recent.collect();
        static ICON: LazyLock<Arc<Image>> = LazyLock::new(|| {
            let icon = Image::from_bytes(ImageFormat::Png, crate::ICON.to_vec());
            Arc::new(icon)
        });
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(img(ICON.clone()).size(px(96.)))
            .text_color(cx.theme().muted_foreground)
            .child(
                div()
                    .text_xl()
                    .text_color(cx.theme().foreground)
                    .child("Evertpad"),
            )
            .child("Drop a file or a folder here to open it")
            .child(format!("{key}+O to open a file, {key}+N for a new file"))
            .child(format!("{key}+B to show a folder"))
            .children((!recent.is_empty()).then(|| {
                v_flex()
                    .mt_4()
                    .items_center()
                    .child("Last files")
                    .children(recent)
            }))
    }
}

/// Read "12" or "12:5". The result starts at 0.
fn parse_line(text: &str) -> Option<(u32, u32)> {
    let (line, column) = text.split_once(':').unwrap_or((text, "1"));
    let line = line.trim().parse::<u32>().ok()?;
    let column = column.trim().parse::<u32>().ok()?;
    Some((line.saturating_sub(1), column.saturating_sub(1)))
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.needs_backup) {
            self.schedule_backup(window, cx);
        }
        // A click on an empty part of the window moves the focus here. Give it
        // back to the tab, so its shortcuts (like Ctrl+F) still work.
        if self.focus_handle.is_focused(window)
            && let Some(content) = self.active()
        {
            window.defer(cx, move |window, cx| content.focus(window, cx));
        }
        let body = match self.active() {
            None => self.render_welcome(cx).into_any_element(),
            Some(content) => v_flex()
                .size_full()
                .child(self.render_tabs(cx))
                .child(div().flex_1().min_h_0().w_full().child(match &content {
                    Content::Editor(editor) => editor.clone().into_any_element(),
                    Content::Log(log) => log.clone().into_any_element(),
                    Content::Search(search) => search.clone().into_any_element(),
                    Content::Compare(compare) => compare.clone().into_any_element(),
                }))
                .child(self.render_status(&content, cx))
                .into_any_element(),
        };
        let body = if self.folder_visible {
            let view = cx.weak_entity();
            h_resizable("panels")
                .with_state(&self.panels)
                .on_resize(move |_, _, cx| {
                    view.update(cx, |this, cx| {
                        this.needs_backup = true;
                        cx.notify();
                    })
                    .ok();
                })
                .child(
                    resizable_panel()
                        .size(px(self.folder_width))
                        .size_range(px(140.)..px(600.))
                        .fixed()
                        .child(self.folder.clone()),
                )
                .child(resizable_panel().child(body))
                .into_any_element()
        } else {
            body
        };

        let view = cx.weak_entity();
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::new_file))
            .on_action(cx.listener(Self::open_file))
            .on_action(cx.listener(Self::find_in_files))
            .on_action(cx.listener(Self::find_file_name))
            .on_action(cx.listener(Self::toggle_folder))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_as))
            .on_action(cx.listener(Self::go_to_line))
            .on_action(cx.listener(Self::toggle_theme))
            .on_action(cx.listener(Self::toggle_tree))
            .on_action(cx.listener(Self::reopen_tab))
            .on_action(
                cx.listener(|this, _: &BiggerText, _, cx| this.zoom(|cx| zoom::change(1., cx), cx)),
            )
            .on_action(
                cx.listener(|this, _: &SmallerText, _, cx| {
                    this.zoom(|cx| zoom::change(-1., cx), cx)
                }),
            )
            .on_action(cx.listener(|this, _: &NormalText, _, cx| this.zoom(zoom::reset, cx)))
            .on_action(cx.listener(Self::quit))
            .on_action(
                cx.listener(|this, _: &CloseTab, window, cx| {
                    this.close_tab(this.active, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                let count = this.tabs.len().max(1);
                this.activate((this.active + 1) % count, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                let count = this.tabs.len().max(1);
                this.activate((this.active + count - 1) % count, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FormatText, window, cx| {
                this.reformat(FormatStyle::Pretty, window, cx)
            }))
            .on_action(cx.listener(|this, _: &MinifyText, window, cx| {
                this.reformat(FormatStyle::Minified, window, cx)
            }))
            .on_drop(cx.listener(|this, files: &ExternalPaths, window, cx| {
                this.open_paths(files.paths(), window, cx)
            }))
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().w_full().child(body))
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        // "Capture" gets the event before the list or the editor.
                        window.on_mouse_event(move |event: &ScrollEvent, phase, _, cx| {
                            if phase.capture() && event.modifiers.secondary(cx) {
                                cx.stop_propagation();
                                view.update(cx, |this, cx| this.zoom_with_wheel(event, cx))
                                    .ok();
                            }
                        });
                    },
                )
                .absolute()
                .size_0(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::parse_line;

    #[test]
    fn reads_line_numbers() {
        assert_eq!(parse_line("12"), Some((11, 0)));
        assert_eq!(parse_line(" 3 : 5 "), Some((2, 4)));
        assert_eq!(parse_line("0"), Some((0, 0)));
        assert_eq!(parse_line("abc"), None);
        assert_eq!(parse_line(""), None);
    }
}
