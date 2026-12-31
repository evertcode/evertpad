//! The search tab: find a text in a folder or in all the open tabs.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _,
        WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        dialog::DialogButtonProps,
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::*,
    *,
};

use crate::{
    document::Document,
    log_view::{build_pattern, count, with_commas},
    search::{self, Hit, Message, Replace, Search},
    workspace::Workspace,
    zoom,
};

actions!(search_view, [SelectUp, SelectDown, OpenSelected]);

const CONTEXT: &str = "SearchResults";
/// How often new results are shown while the search is running.
const REFRESH: Duration = Duration::from_millis(80);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", SelectUp, Some(CONTEXT)),
        KeyBinding::new("down", SelectDown, Some(CONTEXT)),
        KeyBinding::new("enter", OpenSelected, Some(CONTEXT)),
    ]);
}

/// The user chose a result. `line` and `column` start at 0.
pub struct OpenHit {
    pub document: Document,
    pub line: u32,
    pub column: u32,
}

/// These files have a new text on the disk.
pub struct FilesChanged(pub Vec<PathBuf>);

impl EventEmitter<FilesChanged> for SearchView {}

struct FileResult {
    document: Document,
    /// The path to show: short, from the folder of the search.
    label: SharedString,
    hits: Vec<Hit>,
    collapsed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    File(usize),
    Hit(usize, usize),
}

#[derive(Default)]
struct Summary {
    files: usize,
    failed: usize,
    too_many: bool,
}

/// Stops the threads of a search when it is dropped.
struct Running {
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub struct SearchView {
    workspace: WeakEntity<Workspace>,
    text: Entity<InputState>,
    replace: Entity<InputState>,
    folder: Entity<InputState>,
    file_filter: Entity<InputState>,
    use_regex: bool,
    match_case: bool,
    open_tabs_only: bool,

    running: Option<Running>,
    /// The text and the options of the last search.
    searched: Option<(SharedString, bool, bool)>,
    /// Some while files are being changed.
    replacing: Option<Task<()>>,
    /// The result of the last replace.
    message: Option<String>,
    /// Sorted by label.
    results: Vec<FileResult>,
    rows: Vec<Row>,
    selected: Option<usize>,
    /// `None` before the first search.
    summary: Option<Summary>,
    error: Option<SharedString>,

    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
    _events: Vec<Subscription>,
}

impl EventEmitter<OpenHit> for SearchView {}

impl SearchView {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        folder: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = cx.new(|cx| InputState::new(window, cx).placeholder("Text to find"));
        let replace = cx.new(|cx| InputState::new(window, cx).placeholder("Replace with"));
        let folder = folder.map(|f| f.display().to_string()).unwrap_or_default();
        let folder = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Folder")
                .default_value(folder)
        });
        let file_filter = cx
            .new(|cx| InputState::new(window, cx).placeholder("All files. Example: *.log, *.xml"));
        let _events = [&text, &folder, &file_filter]
            .map(|input| {
                cx.subscribe(input, |this, _, event, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.start(cx);
                    }
                })
            })
            .into();
        Self {
            workspace,
            text,
            replace,
            folder,
            file_filter,
            use_regex: false,
            match_case: false,
            open_tabs_only: false,
            running: None,
            searched: None,
            replacing: None,
            message: None,
            results: Vec::new(),
            rows: Vec::new(),
            selected: None,
            summary: None,
            error: None,
            scroll: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _events,
        }
    }

    pub fn set_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.text
            .update(cx, |input, cx| input.set_value(text, window, cx));
    }

    pub fn focus_text(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.text.focus_handle(cx).focus(window, cx);
    }

    pub fn status(&self) -> String {
        if let Some(error) = &self.error {
            return error.to_string();
        }
        if self.replacing.is_some() {
            return "Replacing…".into();
        }
        if let Some(message) = &self.message {
            return message.clone();
        }
        let lines: usize = self.results.iter().map(|result| result.hits.len()).sum();
        let found = format!(
            "{} in {}",
            count(lines, "line"),
            count(self.results.len(), "file")
        );
        if self.running.is_some() {
            return format!("{found} — searching…");
        }
        let Some(summary) = &self.summary else {
            return "Press Enter to search".into();
        };
        let mut text = format!("{found} ({} searched)", with_commas(summary.files));
        if summary.too_many {
            text.push_str(" — too many results, the search stopped");
        }
        if summary.failed > 0 {
            text.push_str(&format!(" — {} could not be read", summary.failed));
        }
        text
    }

    // ----- Search -----

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.replacing.is_some() {
            return;
        }
        self.message = None;
        self.running = None;
        self.results.clear();
        self.rows.clear();
        self.selected = None;
        self.summary = None;
        self.error = None;
        if let Err(error) = self.try_start(cx) {
            self.error = Some(format!("{error:#}").into());
        }
        cx.notify();
    }

    fn try_start(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let text = self.text.read(cx).value();
        if text.is_empty() {
            anyhow::bail!("Type a text to find");
        }
        let pattern = build_pattern(&text, self.use_regex, self.match_case)
            .map_err(|_| anyhow::anyhow!("This regular expression is not valid"))?;
        self.searched = Some(self.options(cx));
        let open = self
            .workspace
            .read_with(cx, |workspace, cx| workspace.documents(cx))?;

        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        let search = Search::new(pattern, cancel.clone(), sender);
        let mut base = None;

        // The threads cannot use tabs directly. They use `Source`, and we find
        // the tab again when a result arrives.
        if self.open_tabs_only {
            let list = open
                .iter()
                .enumerate()
                .map(|(ix, document)| {
                    let text = document.open_text(cx);
                    (Source::Tab(ix), document.path.clone(), text)
                })
                .collect();
            std::thread::spawn(move || search.run_list(list));
        } else {
            let folder = self.folder.read(cx).value();
            let folder = dunce::canonicalize(folder.trim())
                .ok()
                .filter(|folder| folder.is_dir())
                .ok_or_else(|| anyhow::anyhow!("This folder does not exist"))?;
            let filter = search::parse_file_filter(&self.file_filter.read(cx).value())
                .map_err(|_| anyhow::anyhow!("The file names are not valid. Example: *.log"))?;
            let open = open
                .iter()
                .filter_map(|document| Some((document.path.clone()?, document.open_text(cx)?)))
                .collect();
            base = Some(folder.clone());
            std::thread::spawn(move || {
                search.run_folder(&folder, filter.as_ref(), &open, |path| {
                    Source::File(path.to_path_buf())
                })
            });
        }

        let _task = cx.spawn(async move |this, cx| {
            let mut summary = Summary::default();
            loop {
                cx.background_executor().timer(REFRESH).await;
                let mut done = false;
                let mut found = Vec::new();
                loop {
                    match receiver.try_recv() {
                        Ok(Message::Found { source, hits }) => {
                            let document = match source {
                                Source::Tab(ix) => open[ix].clone(),
                                Source::File(path) => (open.iter())
                                    .find(|open| open.path.as_ref() == Some(&path))
                                    .cloned()
                                    .unwrap_or_else(|| Document::from_path(path)),
                            };
                            found.push((document, hits));
                        }
                        Ok(Message::Failed) => summary.failed += 1,
                        Ok(Message::Done { files, too_many }) => {
                            summary.files = files;
                            summary.too_many = too_many;
                            done = true;
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            done = true;
                            break;
                        }
                    }
                }
                if found.is_empty() && !done {
                    continue;
                }
                let updated = this.update(cx, |this, cx| {
                    this.add_results(found, base.as_deref());
                    if done {
                        this.summary = Some(std::mem::take(&mut summary));
                        this.running = None;
                    }
                    cx.notify();
                });
                if done || updated.is_err() {
                    return;
                }
            }
        });
        self.running = Some(Running { cancel, _task });
        Ok(())
    }

    fn add_results(&mut self, found: Vec<(Document, Vec<Hit>)>, base: Option<&Path>) {
        let selected = self.selected.and_then(|row| self.rows.get(row)).copied();
        // New files can move the selected one, so remember it by its label.
        let selected = selected.map(|row| match row {
            Row::File(file) => (self.results[file].label.clone(), None),
            Row::Hit(file, hit) => (self.results[file].label.clone(), Some(hit)),
        });
        for (document, hits) in found {
            let short = match (&document.path, base) {
                (Some(path), Some(base)) => path.strip_prefix(base).unwrap_or(path),
                (Some(path), None) => path,
                (None, _) => Path::new(document.title.as_ref()),
            };
            self.results.push(FileResult {
                label: short.display().to_string().into(),
                document,
                hits,
                collapsed: false,
            });
        }
        self.results.sort_by(|a, b| a.label.cmp(&b.label));
        self.update_rows();
        self.selected = selected.and_then(|(label, hit)| {
            let file = self.results.iter().position(|r| r.label == label)?;
            let row = hit.map_or(Row::File(file), |hit| Row::Hit(file, hit));
            self.rows.iter().position(|other| *other == row)
        });
    }

    fn update_rows(&mut self) {
        self.rows.clear();
        for (file, result) in self.results.iter().enumerate() {
            self.rows.push(Row::File(file));
            if !result.collapsed {
                let hits = 0..result.hits.len();
                self.rows.extend(hits.map(|hit| Row::Hit(file, hit)));
            }
        }
    }

    fn options(&self, cx: &App) -> (SharedString, bool, bool) {
        let text = self.text.read(cx).value();
        (text, self.use_regex, self.match_case)
    }

    // ----- Replace -----

    fn show_error(&mut self, error: &str, window: &mut Window, cx: &mut Context<Self>) {
        window.push_notification(error.to_string(), cx);
    }

    /// Replace in all the results, or only in one file.
    fn ask_to_replace(&mut self, file: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.searched.as_ref() != Some(&self.options(cx)) {
            self.show_error("The text is different now. Search again first.", window, cx);
            return;
        }
        let results = match file {
            Some(file) => &self.results[file..=file],
            None => &self.results[..],
        };
        let lines = results.iter().map(|result| result.hits.len()).sum();
        let documents: Vec<_> = (results.iter())
            .map(|result| result.document.clone())
            .collect();
        let with = self.replace.read(cx).value();
        let place = match file {
            Some(file) => self.results[file].label.to_string(),
            None => count(documents.len(), "file"),
        };
        let (text, _, _) = self.options(cx);
        let title = format!("Replace in {} of {place}?", count(lines, "line"));
        let change = if with.is_empty() {
            format!("“{text}” will be deleted.")
        } else {
            format!("“{text}” will be “{with}”.")
        };
        let too_many = self.summary.as_ref().is_some_and(|s| s.too_many) && file.is_none();
        let note = if too_many {
            " There are more files with this text, but only the files in this list will change."
        } else {
            ""
        };
        let description = format!(
            "{change} Files are saved immediately, and this cannot be undone. In files that are \
             open in the editor, you can use Undo, and you must save them.{note}"
        );
        let view = cx.entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (view, documents) = (view.clone(), documents.clone());
            dialog
                .title(title.clone())
                .description(description.clone())
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Replace")
                        .ok_variant(ButtonVariant::Danger)
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    let documents = documents.clone();
                    view.update(cx, |this, cx| this.replace(documents, window, cx));
                    true
                })
        });
    }

    fn replace(&mut self, documents: Vec<Document>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((text, use_regex, match_case)) = self.searched.clone() else {
            return;
        };
        let Ok(pattern) = build_pattern(&text, use_regex, match_case) else {
            return;
        };
        let replace = Replace {
            pattern,
            with: self.replace.read(cx).value().to_string(),
            use_groups: use_regex,
        };
        let open = (self.workspace).read_with(cx, |workspace, cx| workspace.documents(cx));
        let open = open.unwrap_or_default();

        let (mut lines, mut in_editor) = (0, 0);
        let mut errors = Vec::new();
        let mut paths = Vec::new();
        for document in documents {
            // Maybe the file was opened in the editor after the search.
            let same = |other: &&Document| other.path.is_some() && other.path == document.path;
            let editor = document.editor.clone();
            let editor = editor.or_else(|| open.iter().find(same)?.editor.clone());
            match (editor.and_then(|editor| editor.upgrade()), document.path) {
                (Some(editor), _) => {
                    let text = editor.read(cx).text_reader(cx)().text;
                    match replace.apply(&text) {
                        Ok((_, 0)) => {}
                        Ok((text, changed)) => {
                            lines += changed;
                            in_editor += 1;
                            editor.update(cx, |editor, cx| editor.replace_text(text, window, cx));
                        }
                        Err(error) => errors.push(format!("{}: {error:#}", document.title)),
                    }
                }
                (None, Some(path)) => paths.push(path),
                (None, None) => errors.push(format!("{} was closed", document.title)),
            }
        }
        self.replacing = Some(cx.spawn(async move |this, cx| {
            let (changed, disk_lines, disk_errors) = cx
                .background_spawn(async move {
                    let (mut changed, mut lines, mut errors) = (Vec::new(), 0, Vec::new());
                    for path in paths {
                        match search::replace_in_file(&path, &replace) {
                            Ok(0) => {}
                            Ok(count) => {
                                lines += count;
                                changed.push(path);
                            }
                            Err(error) => errors.push(format!("{error:#}")),
                        }
                    }
                    (changed, lines, errors)
                })
                .await;
            errors.extend(disk_errors);
            this.update(cx, |this, cx| {
                let files = changed.len() + in_editor;
                let mut message = format!(
                    "Replaced in {} of {}",
                    count(lines + disk_lines, "line"),
                    count(files, "file")
                );
                if in_editor > 0 {
                    message.push_str(&format!(" ({in_editor} in the editor, not saved yet)"));
                }
                if let Some(first) = errors.first() {
                    let problems = count(errors.len(), "problem");
                    message.push_str(&format!(". {problems}: {first}"));
                }
                this.replacing = None;
                this.results.clear();
                this.update_rows();
                this.selected = None;
                this.message = Some(message);
                cx.emit(FilesChanged(changed));
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    // ----- Results -----

    fn activate_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.selected = Some(row);
        match self.rows.get(row) {
            Some(&Row::File(file)) => {
                let result = &mut self.results[file];
                result.collapsed = !result.collapsed;
                self.update_rows();
            }
            Some(&Row::Hit(file, hit)) => {
                let result = &self.results[file];
                let hit = &result.hits[hit];
                cx.emit(OpenHit {
                    document: result.document.clone(),
                    line: hit.line,
                    column: hit.column,
                });
            }
            None => {}
        }
        cx.notify();
    }

    fn move_by(&mut self, rows: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let row = match self.selected {
            Some(row) => row.saturating_add_signed(rows).min(self.rows.len() - 1),
            None => 0,
        };
        self.selected = Some(row);
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = paths.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.first() {
                        let path = path.display().to_string();
                        this.folder
                            .update(cx, |folder, cx| folder.set_value(path, window, cx));
                    }
                }
                Ok(Err(error)) => {
                    this.error = Some(error.to_string().into());
                    cx.notify();
                }
                _ => {} // The user closed the dialog.
            })
            .ok();
        })
        .detach();
    }

    // ----- Drawing -----

    fn render_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let option = |id: &'static str, label: &'static str, selected: bool| {
            Button::new(id)
                .ghost()
                .small()
                .label(label)
                .selected(selected)
        };
        let first_line = h_flex()
            .gap_1()
            .child(
                div().flex_1().child(
                    Input::new(&self.text)
                        .small()
                        .prefix(IconName::Search)
                        .cleanable(true)
                        .aria_label("Text to find"),
                ),
            )
            .child(
                Button::new("match-case")
                    .ghost()
                    .small()
                    .icon(IconName::CaseSensitive)
                    .tooltip("Match upper and lower case")
                    .selected(self.match_case)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.match_case = !this.match_case;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("use-regex")
                    .ghost()
                    .small()
                    .icon(IconName::Regex)
                    .tooltip("Use a regular expression")
                    .selected(self.use_regex)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.use_regex = !this.use_regex;
                        cx.notify();
                    })),
            )
            .child(if self.running.is_some() {
                Button::new("stop")
                    .small()
                    .label("Stop")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.running = None;
                        this.summary = None;
                        cx.notify();
                    }))
            } else {
                Button::new("start")
                    .primary()
                    .small()
                    .label("Search")
                    .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
            });
        let ready = self.running.is_none() && self.replacing.is_none() && !self.results.is_empty();
        let replace_line = h_flex()
            .gap_1()
            .child(
                div().flex_1().child(
                    Input::new(&self.replace)
                        .small()
                        .prefix(IconName::Replace)
                        .aria_label("Replace with"),
                ),
            )
            .child(
                Button::new("replace-all")
                    .small()
                    .label("Replace all")
                    .disabled(!ready)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.ask_to_replace(None, window, cx)),
                    ),
            );
        let second_line = h_flex()
            .gap_1()
            .child(
                option("in-folder", "In a folder", !self.open_tabs_only).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.open_tabs_only = false;
                        cx.notify();
                    },
                )),
            )
            .child(
                option("in-tabs", "In open tabs", self.open_tabs_only).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.open_tabs_only = true;
                        cx.notify();
                    },
                )),
            )
            .when(!self.open_tabs_only, |this| {
                this.child(
                    div()
                        .flex_1()
                        .child(Input::new(&self.folder).small().aria_label("Folder")),
                )
                .child(
                    Button::new("choose-folder")
                        .ghost()
                        .small()
                        .icon(IconName::FolderOpen)
                        .tooltip("Choose a folder")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.choose_folder(window, cx)),
                        ),
                )
                .child(
                    div().w(px(260.)).child(
                        Input::new(&self.file_filter)
                            .small()
                            .aria_label("File names"),
                    ),
                )
            });
        v_flex()
            .flex_none()
            .w_full()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(first_line)
            .child(replace_line)
            .child(second_line)
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let row = h_flex()
            .id(("result", ix))
            .w_full()
            .h(px(22.).max(zoom::row_height(cx)))
            .px_2()
            .gap_2()
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(|this| this.bg(cx.theme().accent))
            .when(self.selected == Some(ix), |this| {
                this.bg(cx.theme().selection)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus_handle.focus(window, cx);
                this.activate_row(ix, cx)
            }));
        match self.rows[ix] {
            Row::File(file) => {
                let result = &self.results[file];
                let icon = match result.collapsed {
                    true => IconName::ChevronRight,
                    false => IconName::ChevronDown,
                };
                row.text_sm()
                    .child(icon)
                    .child(result.label.clone())
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(with_commas(result.hits.len())),
                    )
                    .child(div().flex_1())
                    .when(self.running.is_none(), |this| {
                        this.child(
                            Button::new(("replace-file", file))
                                .ghost()
                                .xsmall()
                                .label("Replace")
                                .tooltip("Replace in this file")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.ask_to_replace(Some(file), window, cx)
                                })),
                        )
                    })
                    .into_any_element()
            }
            Row::Hit(file, hit) => {
                let hit = &self.results[file].hits[hit];
                let style = HighlightStyle {
                    background_color: Some(cx.theme().warning.opacity(0.35)),
                    ..Default::default()
                };
                let highlights = hit.ranges.iter().map(|range| (range.clone(), style));
                row.font_family(cx.theme().mono_font_family.clone())
                    .text_size(cx.theme().mono_font_size)
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(64.))
                            .text_right()
                            .text_color(muted)
                            .child((hit.line + 1).to_string()),
                    )
                    .child(
                        div().flex_1().min_w_0().overflow_hidden().child(
                            StyledText::new(hit.preview.clone()).with_highlights(highlights),
                        ),
                    )
                    .into_any_element()
            }
        }
    }
}

enum Source {
    File(PathBuf),
    /// Position in the list of open tabs, when the search started.
    Tab(usize),
}

impl Focusable for SearchView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        // Coming back to the results: the arrow keys must work.
        match self.selected {
            Some(_) => self.focus_handle.clone(),
            None => self.text.focus_handle(cx),
        }
    }
}

impl Render for SearchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.rows.is_empty();
        v_flex().size_full().child(self.render_form(cx)).child(
            div()
                .id("search-results")
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .key_context(CONTEXT)
                .track_focus(&self.focus_handle)
                .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.move_by(-1, cx)))
                .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.move_by(1, cx)))
                .on_action(cx.listener(|this, _: &OpenSelected, _, cx| {
                    if let Some(row) = this.selected {
                        this.activate_row(row, cx);
                    }
                }))
                .when(empty, |this| {
                    this.child(
                        div()
                            .pt_8()
                            .text_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.status()),
                    )
                })
                .when(!empty, |this| {
                    this.child(
                        uniform_list(
                            "results",
                            self.rows.len(),
                            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                range.map(|ix| this.render_row(ix, cx)).collect()
                            }),
                        )
                        .size_full()
                        .track_scroll(&self.scroll),
                    )
                    .vertical_scrollbar(&self.scroll)
                }),
        )
    }
}
