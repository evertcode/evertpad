//! Finds the differences between two texts.

use std::time::Duration;

use similar::{Algorithm, ChangeTag, TextDiff};

/// After this time, stop looking for the *smallest* list of differences. The
/// result is still correct, but it can show more changed lines than needed.
const TIME_LIMIT: Duration = Duration::from_secs(3);

/// Returns a patch with all the lines of both texts, or `None` if the texts
/// are the same.
pub fn patch(left: &str, right: &str) -> Option<String> {
    if left == right {
        return None;
    }
    let old: Vec<&str> = left.split_inclusive('\n').collect();
    let new: Vec<&str> = right.split_inclusive('\n').collect();
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .timeout(TIME_LIMIT)
        .diff_slices(&old, &new);

    let mut out = String::with_capacity(left.len() + right.len());
    out.push_str("--- file\n+++ file\n");
    // An empty side starts at line 0. This is how the patch format works.
    out.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        usize::from(!old.is_empty()),
        old.len(),
        usize::from(!new.is_empty()),
        new.len()
    ));
    for change in diff.iter_all_changes() {
        out.push(match change.tag() {
            ChangeTag::Equal => ' ',
            ChangeTag::Delete => '-',
            ChangeTag::Insert => '+',
        });
        out.push_str(change.value());
        if !change.value().ends_with('\n') {
            out.push_str("\n\\ No newline at end of file\n");
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::diff::DiffFile;

    fn changes(left: &str, right: &str) -> (usize, usize) {
        let patch = patch(left, right).unwrap();
        let files = DiffFile::parse(&patch).unwrap_or_else(|error| panic!("{error}\n{patch}"));
        (files[0].deletions(), files[0].additions())
    }

    #[test]
    fn counts_the_changes() {
        assert_eq!(patch("a\nb\n", "a\nb\n"), None);
        assert_eq!(patch("", ""), None);
        assert_eq!(changes("a\nb\nc\n", "a\nx\nc\nd\n"), (1, 2));
    }

    /// The texts can contain anything, even lines that look like a patch.
    #[test]
    fn unusual_texts_make_a_valid_patch() {
        assert_eq!(changes("", "a\n"), (0, 1));
        assert_eq!(changes("a", ""), (1, 0));
        assert_eq!(changes("a", "a\n"), (1, 1));
        assert_eq!(changes("a\r\n", "a\n"), (1, 1));
        assert_eq!(
            changes("--- x\n+++ y\n@@ -1 +1 @@\n", "--- x\n@@ -1 +1 @@\n"),
            (1, 0)
        );
        assert_eq!(changes("ñ\n\n\n", "ñ\n\n"), (1, 0));
    }

    #[test]
    fn very_different_texts_do_not_take_forever() {
        let text = |step: usize| -> String {
            (0..60_000)
                .map(|n| format!("line {}\n", n * step % 7919))
                .collect()
        };
        let start = std::time::Instant::now();
        assert!(patch(&text(3), &text(5)).is_some());
        assert!(start.elapsed() < Duration::from_secs(20));
    }
}
