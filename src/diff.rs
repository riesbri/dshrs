//! Applied file changes as transcript lines: the hunks Harness reports on a
//! `tool/result` (each with three context lines on both sides), diffed line
//! by line once when the result arrives, so layout never diffs text.
use crate::transport::{AppliedDiffs, FileDiff};

/// What one diff line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Context,
    Removed,
    Added,
}

impl Mark {
    /// The marker drawn in front of the line, readable without colour.
    pub fn symbol(self) -> &'static str {
        match self {
            Mark::Context => " ",
            Mark::Removed => "-",
            Mark::Added => "+",
        }
    }
}

/// One hunk of one file, as lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub path: String,
    pub lines: Vec<(Mark, String)>,
}

/// Diff lines one call keeps for layout. An expanded call shows at most
/// 400 rows, so more lines would only hold memory; the rest are counted.
pub const STORED_LINES: usize = 2000;

/// The change a tool call applied, ready to lay out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub hunks: Vec<Hunk>,
    /// Lines added and removed across every kept hunk, stored or not.
    pub added: usize,
    pub removed: usize,
    /// Hunks the translator left out as too large.
    pub omitted: usize,
    /// Diff lines past `STORED_LINES`, counted but not kept.
    pub unstored: usize,
    /// Distinct file paths, in first-seen order.
    pub paths: Vec<String>,
}

impl Applied {
    /// Lines of every hunk, from validated hunks. `clean` makes each stored
    /// line (and path) safe to draw only after the diff is computed from the
    /// raw text, so tabs or control characters cannot collapse a real change;
    /// paths are flattened to one line through the canonical display preset.
    /// `None` when nothing is left to show.
    pub fn new(diffs: &AppliedDiffs, clean: impl Fn(&str) -> String) -> Option<Self> {
        if diffs.hunks.is_empty() && diffs.omitted == 0 {
            return None;
        }
        let mut applied = Applied {
            omitted: diffs.omitted,
            ..Applied::default()
        };
        let mut stored = 0;
        for FileDiff { path, old, new } in &diffs.hunks {
            let all = lines(old.as_deref(), new);
            for (mark, _) in &all {
                match mark {
                    Mark::Added => applied.added += 1,
                    Mark::Removed => applied.removed += 1,
                    Mark::Context => {}
                }
            }
            let keep = all.len().min(STORED_LINES - stored);
            stored += keep;
            applied.unstored += all.len() - keep;
            let path = crate::display::single_line(&clean(path));
            if !applied.paths.contains(&path) {
                applied.paths.push(path.clone());
            }
            if keep > 0 {
                applied.hunks.push(Hunk {
                    path,
                    lines: all[..keep]
                        .iter()
                        .map(|(mark, text)| (*mark, clean(text)))
                        .collect(),
                });
            }
        }
        Some(applied)
    }

    /// Lines added and removed, when every hunk was kept: a partial count
    /// would understate the change, so the caller keeps its estimate.
    pub fn counts(&self) -> Option<(usize, usize)> {
        (self.omitted == 0 && !self.paths.is_empty()).then_some((self.added, self.removed))
    }

    /// `Added 3 lines, removed 1 line`.
    pub fn summary(&self) -> String {
        let mut text = match (self.added, self.removed) {
            (0, 0) if self.paths.is_empty() => "Diff too large to show".to_owned(),
            (0, 0) => "No lines changed".to_owned(),
            (added, 0) => format!("Added {}", line_count(added)),
            (0, removed) => format!("Removed {}", line_count(removed)),
            (added, removed) => {
                format!(
                    "Added {}, removed {}",
                    line_count(added),
                    line_count(removed)
                )
            }
        };
        if self.omitted > 0 && !self.paths.is_empty() {
            text.push_str(&format!(
                " · {} more hunk{} too large to show",
                self.omitted,
                if self.omitted == 1 { "" } else { "s" }
            ));
        }
        text
    }

    /// Every diff line, stored or not, for counting what a bounded layout
    /// left out.
    pub fn line_count(&self) -> usize {
        self.hunks
            .iter()
            .map(|hunk| hunk.lines.len())
            .sum::<usize>()
            + self.unstored
    }
}

/// `1 line`, `12 lines`.
pub(crate) fn line_count(count: usize) -> String {
    format!("{count} line{}", if count == 1 { "" } else { "s" })
}

/// A hunk's lines: `""` has none; Harness joins lines with `\n`.
fn split(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').collect()
    }
}

/// The longest middle section (removed × added lines) diffed exactly. A
/// larger one is shown as all of its old lines removed, then all of its new
/// lines added: still correct, only less minimal, and bounded in work.
const LCS_CELLS: usize = 256 * 1024;

/// A line-level diff of one hunk. Common leading and trailing lines (the
/// context Harness includes) are context; the middle is a longest common
/// subsequence, so unchanged lines inside a hunk stay context too.
pub fn lines<'a>(old: Option<&'a str>, new: &'a str) -> Vec<(Mark, &'a str)> {
    let old = old.map(split).unwrap_or_default();
    let new = split(new);
    let prefix = old
        .iter()
        .zip(&new)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let (removed, added) = (
        &old[prefix..old.len() - suffix],
        &new[prefix..new.len() - suffix],
    );
    let mut out: Vec<(Mark, &str)> = new[..prefix]
        .iter()
        .map(|line| (Mark::Context, *line))
        .collect();
    if removed.len().saturating_mul(added.len()) > LCS_CELLS {
        out.extend(removed.iter().map(|line| (Mark::Removed, *line)));
        out.extend(added.iter().map(|line| (Mark::Added, *line)));
    } else {
        middle(removed, added, &mut out);
    }
    out.extend(
        new[new.len() - suffix..]
            .iter()
            .map(|line| (Mark::Context, *line)),
    );
    out
}

/// LCS table walk; removals print before additions at each change.
fn middle<'a>(old: &[&'a str], new: &[&'a str], out: &mut Vec<(Mark, &'a str)>) {
    let (n, m) = (old.len(), new.len());
    // lengths[i][j]: LCS of old[i..] and new[j..].
    let width = m + 1;
    let mut lengths = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lengths[i * width + j] = if old[i] == new[j] {
                lengths[(i + 1) * width + j + 1] + 1
            } else {
                lengths[(i + 1) * width + j].max(lengths[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && old[i] == new[j] {
            out.push((Mark::Context, new[j]));
            i += 1;
            j += 1;
        } else if i < n && (j == m || lengths[(i + 1) * width + j] >= lengths[i * width + j + 1]) {
            out.push((Mark::Removed, old[i]));
            i += 1;
        } else {
            out.push((Mark::Added, new[j]));
            j += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(old: Option<&str>, new: &str) -> Vec<String> {
        lines(old, new)
            .into_iter()
            .map(|(mark, text)| format!("{}{text}", mark.symbol()))
            .collect()
    }

    #[test]
    fn context_lines_on_both_sides_stay_context() {
        assert_eq!(
            marks(Some("a\nb\nc\nold\nd\ne\nf"), "a\nb\nc\nnew\nmore\nd\ne\nf"),
            [" a", " b", " c", "-old", "+new", "+more", " d", " e", " f"]
        );
    }

    #[test]
    fn unchanged_lines_inside_a_hunk_are_context() {
        assert_eq!(
            marks(Some("a\nx\nkeep\ny\nb"), "a\nX\nkeep\nY\nb"),
            [" a", "-x", "+X", " keep", "-y", "+Y", " b"]
        );
    }

    #[test]
    fn a_created_file_is_all_additions_and_empty_text_has_no_lines() {
        assert_eq!(marks(None, "one\ntwo"), ["+one", "+two"]);
        assert_eq!(marks(None, ""), Vec::<String>::new());
        assert_eq!(marks(Some("gone\nalso"), ""), ["-gone", "-also"]);
    }

    #[test]
    fn a_huge_middle_falls_back_to_removed_then_added() {
        let old: String = (0..1000).map(|n| format!("o{n}\n")).collect();
        let new: String = (0..1000).map(|n| format!("n{n}\n")).collect();
        let out = lines(Some(&old), &new);
        let first_added = out
            .iter()
            .position(|(mark, _)| *mark == Mark::Added)
            .unwrap();
        assert!(
            out[..first_added]
                .iter()
                .all(|(mark, _)| *mark != Mark::Added)
        );
        assert_eq!(
            out.iter()
                .filter(|(mark, _)| *mark == Mark::Removed)
                .count(),
            1000
        );
    }

    #[test]
    fn paths_are_flattened_and_lines_capped_in_memory() {
        let many = "x\n".repeat(STORED_LINES * 2);
        let applied = Applied::new(
            &AppliedDiffs {
                hunks: vec![
                    FileDiff {
                        path: "a\nb\u{1b}.rs".into(),
                        old: None,
                        new: many.trim_end().into(),
                    },
                    FileDiff {
                        path: "c.rs".into(),
                        old: None,
                        new: "more".into(),
                    },
                ],
                omitted: 0,
            },
            str::to_owned,
        )
        .unwrap();
        assert_eq!(applied.paths, ["a�b�.rs", "c.rs"]);
        // Counted in full, stored only up to the cap; the second file's
        // hunk has no room left but its path and lines still count.
        assert_eq!(applied.counts(), Some((STORED_LINES * 2 + 1, 0)));
        let stored: usize = applied.hunks.iter().map(|hunk| hunk.lines.len()).sum();
        assert_eq!(stored, STORED_LINES);
        assert_eq!(applied.line_count(), STORED_LINES * 2 + 1);
    }

    #[test]
    fn raw_lines_are_diffed_before_rendering_cleanup() {
        let clean = |text: &str| text.replace('\t', "    ").replace(['\u{1}', '\u{2}'], "�");
        let applied = Applied::new(
            &AppliedDiffs {
                hunks: vec![FileDiff {
                    path: "a.rs".into(),
                    old: Some("keep\na\tb\nx\u{1}y".into()),
                    new: "keep\na    b\nx\u{2}y".into(),
                }],
                omitted: 0,
            },
            clean,
        )
        .unwrap();
        assert_eq!(
            applied.hunks[0].lines,
            [
                (Mark::Context, "keep".to_owned()),
                (Mark::Removed, "a    b".to_owned()),
                (Mark::Removed, "x�y".to_owned()),
                (Mark::Added, "a    b".to_owned()),
                (Mark::Added, "x�y".to_owned()),
            ]
        );
        assert_eq!((applied.added, applied.removed), (2, 2));
    }

    #[test]
    fn applied_counts_and_result_line() {
        let diffs = AppliedDiffs {
            hunks: vec![
                FileDiff {
                    path: "a.rs".into(),
                    old: Some("x\nold\ny".into()),
                    new: "x\nnew\nnewer\ny".into(),
                },
                FileDiff {
                    path: "b.rs".into(),
                    old: None,
                    new: "made".into(),
                },
            ],
            omitted: 0,
        };
        let applied = Applied::new(&diffs, str::to_owned).unwrap();
        assert_eq!((applied.added, applied.removed), (3, 1));
        assert_eq!(applied.summary(), "Added 3 lines, removed 1 line");
        assert_eq!(applied.line_count(), 6);
        let removed_only = Applied::new(
            &AppliedDiffs {
                hunks: vec![FileDiff {
                    path: "a".into(),
                    old: Some("a\nb".into()),
                    new: "a".into(),
                }],
                omitted: 2,
            },
            str::to_owned,
        )
        .unwrap();
        assert_eq!(
            removed_only.summary(),
            "Removed 1 line · 2 more hunks too large to show"
        );
        assert!(Applied::new(&AppliedDiffs::default(), str::to_owned).is_none());
        let none_kept = Applied::new(
            &AppliedDiffs {
                hunks: Vec::new(),
                omitted: 1,
            },
            str::to_owned,
        )
        .unwrap();
        assert_eq!(none_kept.summary(), "Diff too large to show");
        // Without every hunk, the applied count is no count at all.
        assert_eq!(none_kept.counts(), None);
        assert_eq!(removed_only.counts(), None);
        assert_eq!(applied.counts(), Some((3, 1)));
    }
}
