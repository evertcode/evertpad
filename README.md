# Evertpad

[![Build](https://github.com/evertcode/evertpad/actions/workflows/build.yml/badge.svg?branch=main)](https://github.com/evertcode/evertpad/actions/workflows/build.yml)

A fast text editor and log viewer, built with Rust and
[GPUI](https://gpui.rs) (through [GPUI Kit](https://gpui-kit.com)).

> **About this project:** I made Evertpad to learn. Its features are the ones that
> are useful to me in my day-to-day life.

![A log in Evertpad: colors for each level, a time filter, hidden lines and the folder panel](docs/log-viewer.png)

![A JSON file in the dark theme, with its tree on the right](docs/json-tree.png)

## Install

### Download it

The *Releases* page of the GitHub project has a package for each system:

- **Windows**: unpack the `.zip` and open `evertpad.exe`. The program has no paid
  signature, so Windows can show a warning: *More info*, then *Run anyway*.
- **macOS**: unpack the `.zip` and move *Evertpad* to *Applications*. macOS blocks it
  the first time: go to *System Settings → Privacy & Security* and press *Open Anyway*.
- **Linux**: unpack the `.tar.gz` and run `./install.sh`.

### Build it from the code

You need [Rust](https://rustup.rs) 1.100 or later (`rustup update` gets the
newest one) and some tools for your system:

- **Windows 10 or later**: *Build Tools for Visual Studio*, with "Desktop
  development with C++", and [CMake](https://cmake.org/download/). Use the
  normal (`msvc`) Rust, not `gnu`.
- **macOS 15 or later**: run `xcode-select --install`.
- **Linux** (Ubuntu/Debian), with a working Vulkan graphics driver:

  ```sh
  sudo apt install build-essential pkg-config cmake libxkbcommon-dev \
    libxkbcommon-x11-dev libwayland-dev libxcb1-dev libfontconfig-dev
  ```

Then, in this folder:

- **Windows**: `powershell -ExecutionPolicy Bypass -File install.ps1`
- **macOS and Linux**: `./install.sh`

This takes several minutes. After that, Evertpad and its icon are in the Start menu
(Windows), in `~/Applications` (macOS) or in the applications menu (Linux). You can
also use the `evertpad` command:

```sh
evertpad                      # empty window, or your last tabs
evertpad app.log data.json    # open files
evertpad /var/log             # open a folder
```

If you only want the command, use `cargo install --path . --locked`.

To try it without installing: `cargo run --release`.

## What it does

**Your text is safe, like in Notepad++.** Unsaved text gets a backup about one
second after an edit. Close Evertpad (or lose power) and your tabs come back.
Only closing a tab discards its unsaved text, and Evertpad asks first.

**Logs** (`.log`, `.log.1`, `.jsonl`, `.out`, `.gz`, and any file over 16 MB)

- Opens very big files: only the visible lines are read.
- Filter by text or regular expression, and by level. Alt+click a level to see only that one.
- Hide the lines with a text. For several texts, use a regular expression: `ping|health`.
- Show only a time range: `10:00` to `10:15`, or `2026-01-31 10:00`. Right-click a
  line to start or end at its time. Evertpad reads the common date formats. A line
  with no time, like a stack trace, uses the time of the line above it.
- Bookmarks: click next to the line number, or press Ctrl+F2. Evertpad remembers them.
- *Export* saves the visible lines in a new file.
- *Join* shows several logs in one tab, in time order. The files are read once: new
  lines do not appear until you open the tab again. This is also true for `.gz`.
- Click a line to see it complete. JSON or XML inside the line is formatted.
- *Follow* stays at the end of a file that grows. Rotated logs are reopened.

**JSON and XML**: colors, errors while you type, *Format*, and *Minify* (JSON).
Formatting never changes the values. JSON can also fold. *Tree* (Ctrl+T) shows the
structure: open and close each part, and copy its path, like `user.address.city`
or `/project/dependency[2]/@id`.

The type of a file comes from its extension. Click the type at the bottom right to
choose another one: for example, for JSON in a `.txt` file or in a new tab. This
does not change the file. *Log* opens the log viewer.

**Colors** also for YAML, TOML, SQL, INI (`.ini`, `.cfg`, `.conf`…), `.properties`,
`.env`, Markdown, shell scripts, Makefile, diff, HTML, CSS, JavaScript, TypeScript,
PHP, Java, Python, C#, C, C++, Go, Rust, Kotlin and Ruby. In CSV, each column has its
own color.

**Folder panel** (Ctrl+B): see the files of a folder and click to open them.
Ctrl+P finds a file by its name. Hidden files are in the list, but the search
by name skips them.

**Search in many files** (Ctrl+Shift+F): in a folder and its subfolders, or in
the open tabs. Unsaved text is searched too. Click a result to open that line.
Hidden and binary files are skipped, and the search stops at 10,000 lines.

**Replace in many files**: search first, then *Replace all*, or *Replace* next to one
file. Evertpad asks before it changes anything. Files on the disk change immediately,
and there is no undo for them. Files that are open in the editor are not saved: you
can check them and undo. With a regular expression, `$1` is the first group. Files
over 16 MB and `.gz` files do not change.

**Compare** two tabs, a tab with its saved file, or a tab with another file (up
to 16 MB each). For JSON and XML, *Ignore format* shows only the real changes.

Drag a tab to move it. The clock button has the last files. Evertpad remembers the
theme and the size of the text.

**All text files**: keeps the encoding (UTF-8, UTF-16, Windows-1252), the BOM
and the line endings.

## Shortcuts (use Cmd on macOS)

| Keys | Action |
| --- | --- |
| Ctrl+N / Ctrl+O | New file / open |
| Ctrl+S / Ctrl+Shift+S | Save / save as |
| Ctrl+W, Ctrl+Tab | Close tab, next tab |
| Ctrl+Shift+T | Open the closed tab again |
| Ctrl and + / − / 0, or Ctrl+wheel | Bigger, smaller or normal text |
| Ctrl+F | Find (editor) or filter (log) |
| Ctrl+B / Ctrl+P | Show or hide the folder / find a file by name |
| Ctrl+Shift+F | Search in many files |
| Ctrl+G | Go to line |
| Alt+Shift+F | Format JSON or XML |
| Ctrl+T | Show or hide the tree of JSON or XML |
| Ctrl+F2, F2 / Shift+F2 | Log: add a bookmark, go to the next / previous one |
| F7 / Shift+F7, F5 | Next / previous change, compare again |
| Esc | Clear the log filter and stay on the selected line |
| Shift+click, Ctrl+C | Select and copy log lines |

## The code

| File | Job |
| --- | --- |
| `workspace.rs` | Window, tabs, open, save, status bar |
| `session.rs` | Backups and the list of open tabs |
| `editor_view.rs` | Editor tab |
| `log_view.rs`, `log_scroll.rs` | Log tab and its scrolling |
| `log_file.rs` | Line index, levels, search and export (no UI) |
| `log_time.rs` | Finds the time in a line, and the time filter (no UI) |
| `log_source.rs` | `.gz` and joined logs (no UI) |
| `tree_view.rs`, `tree.rs` | Tree panel, and the structure of JSON and XML (no UI) |
| `csv_colors.rs` | Colors for the columns of a CSV |
| `zoom.rs` | Size of the text |
| `folder_panel.rs`, `folder.rs` | Folder panel, and the search by file name (no UI) |
| `search_view.rs`, `search.rs` | Search tab, and the search and replace (no UI) |
| `compare_view.rs`, `diff.rs` | Compare tab, and the differences (no UI) |
| `document.rs` | A file or tab to search or compare |
| `format.rs` | Check and format JSON and XML (no UI) |
| `text_file.rs` | Encodings, load and save (no UI) |

Run the tests with `cargo test`. Backups are in `~/.local/share/evertpad` (Linux),
`~/Library/Application Support/Evertpad` (macOS) or `%APPDATA%\Evertpad` (Windows).
Tabs from Logpad, the old name of this program, move there the first time.
Set `EVERTPAD_HOME` to use another folder.

## New versions

GitHub tests the code after each change. To make packages for the three systems,
change `version` in `Cargo.toml`, write the changes in `CHANGELOG.md`, run
`cargo check` and commit. Then push a tag:

```sh
git tag v0.1.0
git push origin v0.1.0
```

After some minutes, the packages are on the *Releases* page. To get packages with no
release, open *Actions → Build* and press *Run workflow*.

## License

[MIT](LICENSE). The packages also have the licenses of the libraries that Evertpad uses,
in `THIRD-PARTY-LICENSES.txt`.
