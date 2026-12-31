//! The panel on the left: a folder with its files, and a box to find a file
//! by its name.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::*,
    *,
};

use crate::folder::{self, Entry, Found};

actions!(
    folder_panel,
    [SelectUp, SelectDown, OpenSelected, Expand, Collapse]
);

const CONTEXT: &str = "FolderPanel";
/// Wait until the user stops typing.
const FIND_DELAY: Duration = Duration::from_millis(150);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", SelectUp, Some(CONTEXT)),
        KeyBinding::new("down", SelectDown, Some(CONTEXT)),
        KeyBinding::new("enter", OpenSelected, Some(CONTEXT)),
        KeyBinding::new("right", Expand, Some(CONTEXT)),
        KeyBinding::new("left", Collapse, Some(CONTEXT)),
    ]);
}

pub enum FolderEvent {
    OpenFile(PathBuf),
    /// The user wants to choose another folder.
    ChooseFolder,
}

#[derive(Clone, PartialEq)]
enum Row {
    Entry {
        entry: Entry,
        depth: usize,
    },
    /// "Empty", or why a folder could not be read.
    Message {
        text: SharedString,
        depth: usize,
    },
}

/// Stops the walk through the folders when it is dropped.
struct Finding {
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for Finding {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub struct FolderPanel {
    root: Option<PathBuf>,
    /// The content of the folders that were opened at least once.
    folders: HashMap<PathBuf, std::result::Result<Vec<Entry>, String>>,
    expanded: HashSet<PathBuf>,
    /// The file in the active tab.
    current: Option<PathBuf>,

    name: Entity<InputState>,
    finding: Option<Finding>,
    /// `None` if the box is empty: then we show the folders.
    found: Option<Found>,
    open_when_found: bool,

    rows: Vec<Row>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
    _events: Vec<Subscription>,
}

impl EventEmitter<FolderEvent> for FolderPanel {}

impl FolderPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Find a file by name"));
        let _events = vec![
            cx.subscribe(&name, |this, _, event, cx| match event {
                InputEvent::Change => this.find(FIND_DELAY, cx),
                // The results are still for the old text: open the best one
                // when they are ready.
                InputEvent::PressEnter { .. } if this.finding.is_some() => {
                    this.open_when_found = true;
                }
                InputEvent::PressEnter { .. } => this.open_selected(cx),
                _ => {}
            }),
            // Other programs can add files while Evertpad is in the background.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.refresh(cx);
                }
            }),
        ];
        Self {
            root: None,
            folders: HashMap::new(),
            expanded: HashSet::new(),
            current: None,
            name,
            finding: None,
            found: None,
            open_when_found: false,
            rows: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _events,
        }
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn set_root(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.finding = None;
        self.found = None;
        self.folders.clear();
        self.expanded.clear();
        self.selected = None;
        self.name
            .update(cx, |name, cx| name.set_value("", window, cx));
        self.root = Some(root.clone());
        self.read_folder(root, cx);
        self.update_rows(cx);
    }

    pub fn set_current(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.current != path {
            self.current = path;
            cx.notify();
        }
    }

    pub fn focus_name(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.name.focus_handle(cx).focus(window, cx);
    }

    // ----- Folders -----

    fn read_folder(&self, path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let folder = path.clone();
            let content = cx
                .background_spawn(async move { folder::list(&folder) })
                .await
                .map_err(|error| error.to_string());
            this.update(cx, |this, cx| {
                // The user can choose another folder while we read.
                let is_inside = this.root.as_ref().is_some_and(|r| path.starts_with(r));
                if is_inside && this.folders.get(&path) != Some(&content) {
                    this.folders.insert(path, content);
                    this.update_rows(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Read the visible folders again.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        for path in self.root.iter().chain(&self.expanded) {
            self.read_folder(path.clone(), cx);
        }
        if self.found.is_some() {
            self.find(Duration::ZERO, cx);
        }
    }

    fn set_expanded(&mut self, path: &Path, expanded: bool, cx: &mut Context<Self>) {
        if expanded {
            self.expanded.insert(path.to_path_buf());
            self.read_folder(path.to_path_buf(), cx);
        } else {
            self.expanded.remove(path);
        }
        self.update_rows(cx);
    }

    fn find(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.finding = None;
        self.open_when_found = false;
        let query = self.name.read(cx).value().trim().to_string();
        let Some(root) = self.root.clone().filter(|_| !query.is_empty()) else {
            if self.found.take().is_some() {
                self.selected = None;
                self.update_rows(cx);
            }
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let _task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let found = cx
                .background_spawn(async move { folder::find(&root, &query, &stop) })
                .await;
            this.update(cx, |this, cx| {
                this.finding = None;
                if this.found.as_ref() != Some(&found) {
                    // Enter opens the best result.
                    this.selected = (!found.files.is_empty()).then_some(0);
                    this.found = Some(found);
                    this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    this.update_rows(cx);
                }
                if std::mem::take(&mut this.open_when_found) {
                    this.open_selected(cx);
                }
            })
            .ok();
        });
        self.finding = Some(Finding { cancel, _task });
        cx.notify();
    }

    fn update_rows(&mut self, cx: &mut Context<Self>) {
        let selected = self.selected.and_then(|ix| self.rows.get(ix)).cloned();
        let first_result = self.selected == Some(0) && self.found.is_some();
        let mut rows = Vec::new();
        match (&self.root, &self.found) {
            (Some(root), Some(found)) => {
                rows.extend(found.files.iter().map(|path| Row::Entry {
                    entry: Entry {
                        name: path.display().to_string(),
                        path: root.join(path),
                        is_folder: false,
                    },
                    depth: 0,
                }));
                let text = match (rows.is_empty(), found.too_many) {
                    (true, _) => Some("No files with this name".to_string()),
                    (_, true) => Some(format!("Only the first {} files", folder::MAX_FOUND)),
                    _ => None,
                };
                rows.extend(text.map(|text| Row::Message {
                    text: text.into(),
                    depth: 0,
                }));
            }
            (Some(root), None) => self.add_folder(root, 0, &mut rows),
            (None, _) => {}
        }
        self.rows = rows;
        // The same file stays selected, also when its row moves.
        if !first_result {
            self.selected = selected.and_then(|row| self.rows.iter().position(|r| *r == row));
        }
        cx.notify();
    }

    fn add_folder(&self, path: &Path, depth: usize, rows: &mut Vec<Row>) {
        let message = |text: &str| Row::Message {
            text: text.to_string().into(),
            depth,
        };
        match self.folders.get(path) {
            None => rows.push(message("Reading…")),
            Some(Err(error)) => rows.push(message(&format!("Cannot read: {error}"))),
            Some(Ok(entries)) if entries.is_empty() => rows.push(message("Empty")),
            Some(Ok(entries)) => {
                for entry in entries {
                    rows.push(Row::Entry {
                        entry: entry.clone(),
                        depth,
                    });
                    if self.is_expanded(entry) {
                        self.add_folder(&entry.path, depth + 1, rows);
                    }
                }
            }
        }
    }

    fn is_expanded(&self, entry: &Entry) -> bool {
        entry.is_folder && self.expanded.contains(&entry.path)
    }

    // ----- Selection -----

    fn selected_entry(&self) -> Option<Entry> {
        match self.rows.get(self.selected?)? {
            Row::Entry { entry, .. } => Some(entry.clone()),
            Row::Message { .. } => None,
        }
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        match self.selected_entry() {
            Some(entry) if entry.is_folder => {
                self.set_expanded(&entry.path, !self.is_expanded(&entry), cx)
            }
            Some(entry) => cx.emit(FolderEvent::OpenFile(entry.path)),
            None => {}
        }
    }

    fn select(&mut self, row: usize, cx: &mut Context<Self>) {
        if row < self.rows.len() {
            self.selected = Some(row);
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    /// Go to the next or previous file or folder. Messages are skipped.
    fn move_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        let is_entry = |row: &usize| matches!(self.rows[*row], Row::Entry { .. });
        let row = match self.selected {
            Some(row) if down => (row + 1..self.rows.len()).find(is_entry),
            Some(row) => (0..row).rev().find(is_entry),
            None => (0..self.rows.len()).find(is_entry),
        };
        if let Some(row) = row {
            self.select(row, cx);
        }
    }

    fn expand(&mut self, _: &Expand, _: &mut Window, cx: &mut Context<Self>) {
        match self.selected_entry() {
            Some(entry) if self.is_expanded(&entry) => self.move_selection(true, cx),
            Some(entry) if entry.is_folder => self.set_expanded(&entry.path, true, cx),
            _ => {}
        }
    }

    /// Close the folder. If it is closed, or this is a file, go to its parent.
    fn collapse(&mut self, _: &Collapse, _: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if self.is_expanded(&entry) {
            self.set_expanded(&entry.path, false, cx);
            return;
        }
        let parent = self.rows.iter().position(|row| {
            matches!(row, Row::Entry { entry: other, .. } if Some(&*other.path) == entry.path.parent())
        });
        if let Some(row) = parent {
            self.select(row, cx);
        }
    }

    // ----- Drawing -----

    fn render_header(&self, root: &Path, cx: &mut Context<Self>) -> impl IntoElement {
        let name = root.file_name().unwrap_or(root.as_os_str());
        let button = |id: &'static str, icon: IconName, tooltip: &'static str| {
            Button::new(id).ghost().xsmall().icon(icon).tooltip(tooltip)
        };
        v_flex()
            .flex_none()
            .w_full()
            .gap_1()
            .px_2()
            .py_1()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_semibold()
                            .child(name.to_string_lossy().into_owned()),
                    )
                    .child(
                        button(
                            "refresh-folder",
                            IconName::RefreshCw,
                            "Read the folder again",
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .child(
                        button("change-folder", IconName::FolderOpen, "Open another folder")
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(FolderEvent::ChooseFolder)),
                            ),
                    ),
            )
            .child(
                Input::new(&self.name)
                    .small()
                    .prefix(IconName::Search)
                    .cleanable(true)
                    .aria_label("Find a file by name"),
            )
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let row = h_flex()
            .id(("entry", ix))
            .w_full()
            .h(px(24.))
            .gap_1()
            .pr_2()
            .text_sm()
            .whitespace_nowrap();
        let indent = |depth: usize| px(8. + 14. * depth as f32);
        let (entry, depth) = match &self.rows[ix] {
            Row::Message { text, depth } => {
                return row
                    .pl(indent(*depth) + px(20.))
                    .text_color(theme.muted_foreground)
                    .child(div().min_w_0().truncate().child(text.clone()))
                    .into_any_element();
            }
            Row::Entry { entry, depth } => (entry, *depth),
        };
        let icon = match (entry.is_folder, self.is_expanded(entry)) {
            (true, true) => IconName::ChevronDown,
            (true, false) => IconName::ChevronRight,
            (false, _) => IconName::File,
        };
        let is_current = self.current.as_ref() == Some(&entry.path);
        let full_path = SharedString::from(entry.path.display().to_string());
        row.pl(indent(depth))
            .cursor_pointer()
            .when(is_current, |this| this.font_semibold().bg(theme.accent))
            .when(self.selected == Some(ix), |this| this.bg(theme.selection))
            .hover(|this| this.bg(theme.accent))
            .aria_label(full_path)
            .child(
                div()
                    .flex_none()
                    .text_color(theme.muted_foreground)
                    .child(icon),
            )
            .child(div().min_w_0().truncate().child(entry.name.clone()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus_handle.focus(window, cx);
                this.select(ix, cx);
                this.open_selected(cx);
            }))
            .into_any_element()
    }
}

impl Focusable for FolderPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FolderPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = v_flex()
            .size_full()
            .border_r_1()
            .border_color(cx.theme().border);
        let Some(root) = self.root.clone() else {
            return panel.p_4().items_center().child(
                Button::new("choose-first-folder")
                    .small()
                    .icon(IconName::FolderOpen)
                    .label("Open a folder")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FolderEvent::ChooseFolder))),
            );
        };
        panel.child(self.render_header(&root, cx)).child(
            div()
                .id("folder-files")
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .key_context(CONTEXT)
                .track_focus(&self.focus_handle)
                .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.move_selection(false, cx)))
                .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.move_selection(true, cx)))
                .on_action(cx.listener(|this, _: &OpenSelected, _, cx| this.open_selected(cx)))
                .on_action(cx.listener(Self::expand))
                .on_action(cx.listener(Self::collapse))
                .child(
                    uniform_list(
                        "entries",
                        self.rows.len(),
                        cx.processor(|this, range: Range<usize>, _, cx| {
                            range.map(|ix| this.render_row(ix, cx)).collect()
                        }),
                    )
                    .size_full()
                    .track_scroll(&self.scroll),
                )
                .vertical_scrollbar(&self.scroll),
        )
    }
}
