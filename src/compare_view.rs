//! The compare tab: two texts side by side.

use gpui_kit::{
    component::{
        ActiveTheme as _, IconName, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        diff::{Diff, DiffFile, DiffHunkSeparator, DiffMode, DiffState},
        h_flex, v_flex,
    },
    prelude::*,
    *,
};

use crate::{
    diff,
    document::Document,
    format,
    log_view::count,
    text_file::{FileKind, TextFile},
};

actions!(compare_view, [NextChange, PreviousChange, Refresh]);

const CONTEXT: &str = "CompareView";
/// Unchanged lines to show around each change.
const CONTEXT_LINES: usize = 3;

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("f7", NextChange, Some(CONTEXT)),
        KeyBinding::new("shift-f7", PreviousChange, Some(CONTEXT)),
        KeyBinding::new("f5", Refresh, Some(CONTEXT)),
    ]);
}

enum Status {
    Working,
    Different {
        removed: usize,
        added: usize,
    },
    /// The texts are the same. The message says more.
    Same(&'static str),
    Failed(String),
}

pub struct CompareView {
    left: Document,
    right: Document,
    diff: Entity<DiffState>,
    status: Status,
    ignore_format: bool,
    all_lines: bool,
    /// The window size when the differences were last drawn.
    drawn_size: Option<Size<Pixels>>,
    work: Task<()>,
}

impl CompareView {
    pub fn new(left: Document, right: Document, cx: &mut Context<Self>) -> Self {
        let diff = cx.new(|cx| {
            DiffState::new([], cx)
                .with_mode(DiffMode::Split)
                .with_context_lines(Some(CONTEXT_LINES))
        });
        let mut this = Self {
            left,
            right,
            diff,
            status: Status::Working,
            ignore_format: false,
            all_lines: false,
            drawn_size: None,
            work: Task::ready(()),
        };
        this.compare(cx);
        this
    }

    pub fn title(&self) -> SharedString {
        format!("{} ↔ {}", self.left.title, self.right.title).into()
    }

    pub fn status(&self) -> String {
        match &self.status {
            Status::Working => "Comparing…".into(),
            Status::Different { removed, added } => {
                format!(
                    "{} removed, {} added",
                    count(*removed, "line"),
                    count(*added, "line")
                )
            }
            Status::Same(message) => message.to_string(),
            Status::Failed(message) => message.clone(),
        }
    }

    /// JSON or XML, if both sides are of the same kind.
    fn data_kind(&self, cx: &App) -> Option<FileKind> {
        let kind = self.left.kind(cx);
        let is_data = matches!(kind, FileKind::Json | FileKind::Xml);
        (is_data && kind == self.right.kind(cx)).then_some(kind)
    }

    fn compare(&mut self, cx: &mut Context<Self>) {
        self.status = Status::Working;
        cx.notify();
        let (left, right) = (self.left.loader(cx), self.right.loader(cx));
        let titles = [self.left.title.clone(), self.right.title.clone()];
        let format_as = self.data_kind(cx).filter(|_| self.ignore_format);
        let language = self.right.kind(cx).language();
        self.work = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    compare_texts(left()?, right()?, titles, format_as, language)
                })
                .await;
            this.update(cx, |this, cx| {
                let (status, files) = match result {
                    Ok((status, file)) => (status, file),
                    Err(error) => (Status::Failed(format!("{error:#}")), None),
                };
                this.status = status;
                this.drawn_size = None;
                this.diff.update(cx, |diff, cx| diff.set_files(files, cx));
                cx.notify();
            })
            .ok();
        });
    }

    fn swap(&mut self, cx: &mut Context<Self>) {
        std::mem::swap(&mut self.left, &mut self.right);
        self.compare(cx);
    }

    fn move_change(&self, next: bool, cx: &mut Context<Self>) {
        self.diff.update(cx, |diff, cx| match next {
            true => diff.next_change(cx),
            false => diff.previous_change(cx),
        });
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let split = self.diff.read(cx).mode() == DiffMode::Split;
        let muted = cx.theme().muted_foreground;
        let name = |document: &Document| {
            let from = match (&document.path, &document.editor) {
                (Some(path), Some(_)) => format!("{} (in the editor)", path.display()),
                (Some(path), None) => format!("{} (saved file)", path.display()),
                (None, _) => document.title.to_string(),
            };
            div().min_w_0().truncate().child(from)
        };
        let button =
            |id: &'static str, label: &'static str| Button::new(id).ghost().small().label(label);
        h_flex()
            .w_full()
            .flex_none()
            .gap_1()
            .px_2()
            .py_1()
            .text_xs()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .text_color(muted)
                    .child(name(&self.left))
                    .child("↔")
                    .child(name(&self.right)),
            )
            .child(
                Button::new("previous-change")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowUp)
                    .tooltip("Previous change (Shift+F7)")
                    .on_click(cx.listener(|this, _, _, cx| this.move_change(false, cx))),
            )
            .child(
                Button::new("next-change")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowDown)
                    .tooltip("Next change (F7)")
                    .on_click(cx.listener(|this, _, _, cx| this.move_change(true, cx))),
            )
            .when(self.data_kind(cx).is_some(), |this| {
                this.child(
                    button("ignore-format", "Ignore format")
                        .tooltip("Format both sides first, so spaces do not count")
                        .selected(self.ignore_format)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ignore_format = !this.ignore_format;
                            this.compare(cx);
                        })),
                )
            })
            .child(
                button("all-lines", "All lines")
                    .tooltip("Also show the lines that did not change")
                    .selected(self.all_lines)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.all_lines = !this.all_lines;
                        let lines = (!this.all_lines).then_some(CONTEXT_LINES);
                        this.diff
                            .update(cx, |diff, cx| diff.set_context_lines(lines, cx));
                        cx.notify();
                    })),
            )
            .child(
                button("side-by-side", "Side by side")
                    .selected(split)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let mode = match split {
                            true => DiffMode::Unified,
                            false => DiffMode::Split,
                        };
                        this.diff.update(cx, |diff, cx| diff.set_mode(mode, cx));
                        cx.notify();
                    })),
            )
            .child(
                button("swap", "Swap")
                    .tooltip("Change left and right")
                    .on_click(cx.listener(|this, _, _, cx| this.swap(cx))),
            )
            .child(
                Button::new("refresh")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .tooltip("Compare again (F5)")
                    .on_click(cx.listener(|this, _, _, cx| this.compare(cx))),
            )
    }
}

fn compare_texts(
    mut left: TextFile,
    mut right: TextFile,
    titles: [SharedString; 2],
    format_as: Option<FileKind>,
    language: &'static str,
) -> Result<(Status, Option<DiffFile>)> {
    if let Some(kind) = format_as {
        for (file, title) in [&mut left, &mut right].into_iter().zip(titles) {
            let pretty = match kind {
                FileKind::Json => format::pretty_json(&file.text),
                _ => format::pretty_xml(&file.text),
            };
            file.text = pretty.map_err(|issue| anyhow::anyhow!("{title}: {issue}"))?;
        }
    }
    let Some(patch) = diff::patch(&left.text, &right.text) else {
        let message = if left.format.crlf != right.format.crlf {
            "The text is the same. Only the line endings are different"
        } else if left.format != right.format {
            "The text is the same. Only the encoding is different"
        } else {
            "There are no differences"
        };
        return Ok((Status::Same(message), None));
    };
    let file = DiffFile::parse(&patch)?
        .pop()
        .ok_or_else(|| anyhow::anyhow!("The differences could not be shown"))?
        .with_language(language);
    let status = Status::Different {
        removed: file.deletions(),
        added: file.additions(),
    };
    Ok((status, Some(file)))
}

impl Focusable for CompareView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.diff.focus_handle(cx)
    }
}

impl Render for CompareView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // `Diff` uses the width from the last time it was drawn. So when it is
        // new, or the window has another size, draw it twice.
        let size = Some(window.viewport_size());
        if matches!(self.status, Status::Different { .. }) && self.drawn_size != size {
            self.drawn_size = size;
            cx.on_next_frame(window, |_, _, cx| cx.notify());
        }
        let body = match &self.status {
            Status::Different { .. } => Diff::new(&self.diff)
                .header_visible(false)
                .hunk_separator(DiffHunkSeparator::None)
                .size_full()
                .into_any_element(),
            _ => div()
                .size_full()
                // Keep the focus here, so F5 still works.
                .track_focus(&self.diff.focus_handle(cx))
                .pt_8()
                .text_center()
                .text_color(cx.theme().muted_foreground)
                .child(self.status())
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .key_context(CONTEXT)
            .on_action(cx.listener(|this, _: &NextChange, _, cx| this.move_change(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousChange, _, cx| this.move_change(false, cx)))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.compare(cx)))
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().w_full().child(body))
    }
}
