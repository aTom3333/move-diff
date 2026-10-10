use std::ops::Range;

#[cfg(feature = "git")]
pub mod git;
mod moves;
pub mod render;
mod word_diff;

// ---------------------------------------------------------------------------
// Public types -- see algorithm-spec.org for the full data model.
// ---------------------------------------------------------------------------

/// A half-open range of 1-indexed line numbers `[start, end)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineRange {
    pub start: usize,
    pub end: usize,
}

impl LineRange {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
    pub fn len(&self) -> usize {
        self.end - self.start
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A word-level (token-level) change inside a `LineHunk`.  Ranges are byte
/// offsets into the *joined* `old_content` / `new_content` of the parent
/// hunk (lines joined with `\n`).  Leaf node: no further nesting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordHunk {
    pub old_range: Range<usize>,
    pub new_range: Range<usize>,
}

/// A line-level hunk.  Used at level 1 (top-level non-moved changes) and at
/// level 2 (inside a `MoveHunk.inner_line_diff`).
///
/// `old_content` and `new_content` hold ONLY the changed lines on each side.
/// Unchanged context lines surrounding the hunk are implicit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineHunk {
    pub old_range: LineRange,
    pub new_range: LineRange,
    pub old_content: Vec<String>,
    pub new_content: Vec<String>,
    /// Level-3 word-level diff over the joined content of this hunk.
    /// Empty for pure additions and pure deletions. Sorted, and never overlapping on either side.
    pub inner_word_diff: Vec<WordHunk>,
}

impl LineHunk {
    /// Byte ranges, relative to the start of line `i` in `old_content`, that
    /// fall inside an `inner_word_diff` entry.  Empty if `i` is out of range
    /// or the inner word diff is empty.  Word hunks that span a line
    /// boundary contribute a clipped range to each line they cross.
    pub fn old_highlights_for_line(&self, i: usize) -> Vec<Range<usize>> {
        if i >= self.old_content.len() {
            return Vec::new();
        }
        highlights_for_line(
            &self.old_content,
            i,
            self.inner_word_diff.iter().map(|w| w.old_range.clone()),
        )
    }

    /// Mirror of [`old_highlights_for_line`] for the new side.
    pub fn new_highlights_for_line(&self, i: usize) -> Vec<Range<usize>> {
        if i >= self.new_content.len() {
            return Vec::new();
        }
        highlights_for_line(
            &self.new_content,
            i,
            self.inner_word_diff.iter().map(|w| w.new_range.clone()),
        )
    }

    /// The highlights of every line of `old_content`, computed in one pass.
    pub fn old_highlights_by_line(&self) -> Vec<Vec<Range<usize>>> {
        highlights_by_line(
            &self.old_content,
            self.inner_word_diff.iter().map(|w| w.old_range.clone()),
        )
    }

    /// Mirror of [`old_highlights_by_line`] for the new side.
    pub fn new_highlights_by_line(&self) -> Vec<Vec<Range<usize>>> {
        highlights_by_line(
            &self.new_content,
            self.inner_word_diff.iter().map(|w| w.new_range.clone()),
        )
    }
}

/// Clip the sorted `word_ranges` to each line of `content`, walking both once.
fn highlights_by_line(
    content: &[String],
    word_ranges: impl Iterator<Item = Range<usize>>,
) -> Vec<Vec<Range<usize>>> {
    let mut word_ranges = word_ranges.peekable();
    let mut line_start = 0;
    content
        .iter()
        .map(|line| {
            let line_end = line_start + line.len();
            let mut highlights = Vec::new();
            while let Some(range) = word_ranges.peek() {
                if range.start > line_end {
                    break;
                }
                let (start, end) = (range.start.max(line_start), range.end.min(line_end));
                if start < end {
                    highlights.push(start - line_start..end - line_start);
                }
                // A range reaching past the line break goes on to the next line too.
                if range.end > line_end + 1 {
                    break;
                }
                word_ranges.next();
            }
            line_start = line_end + 1;
            highlights
        })
        .collect()
}

fn highlights_for_line(
    content: &[String],
    i: usize,
    word_ranges: impl Iterator<Item = Range<usize>>,
) -> Vec<Range<usize>> {
    let line_start: usize = content.iter().take(i).map(|l| l.len() + 1).sum();
    let line_end = line_start + content[i].len();
    word_ranges
        .filter_map(|w| {
            let s = w.start.max(line_start);
            let e = w.end.min(line_end);
            if s < e {
                Some((s - line_start)..(e - line_start))
            } else {
                None
            }
        })
        .collect()
}

/// A moved block.  Carries the FULL block content on both sides (including
/// lines unchanged within the move) plus a level-2 inner line diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveHunk {
    pub old_range: LineRange,
    pub new_range: LineRange,
    pub old_lines: Vec<String>,
    pub new_lines: Vec<String>,
    /// Level-2 line-level diff within the moved block.  Empty for an
    /// unmodified move.
    pub inner_line_diff: Vec<LineHunk>,
}

/// Top-level entry in the result of [`diff_with_moves`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffEntry {
    Hunk(LineHunk),
    Move(MoveHunk),
}

/// One file of a change set, with its contents before and after the change.
/// An added file has an empty `old`, a deleted one an empty `new`.
#[derive(Debug, Clone, Copy)]
pub struct FilePair<'a> {
    pub path: &'a str,
    pub old: &'a str,
    pub new: &'a str,
}

/// The changes of one file outside moves, in file order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub hunks: Vec<LineHunk>,
}

/// A moved block, from a file of the change set to the same or another one.
/// `old_file` and `new_file` index [`ChangeSetDiff::files`]; the ranges of
/// `hunk` are local to each file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMove {
    pub old_file: usize,
    pub new_file: usize,
    pub hunk: MoveHunk,
}

/// Result of [`diff_files`]: the changes of each file, in input order, and the moves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeSetDiff {
    pub files: Vec<FileDiff>,
    pub moves: Vec<FileMove>,
}

/// How leniently lines should be compared. Three points on a strictness
/// scale, ordered by lenience: `Exact < IgnoreLineEndings < IgnoreSurrounding`.
///
/// `Exact` is byte-for-byte (CRLF differs from LF, spaces differ from tabs).
/// `IgnoreLineEndings` strips trailing `\r` and `\n` so CRLF/LF are
/// transparent. `IgnoreSurrounding` also trims leading and trailing
/// whitespace from each line, so an indentation change (or a formatter
/// switching spaces and tabs) does not register.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WhitespaceMode {
    Exact,
    IgnoreLineEndings,
    IgnoreSurrounding,
}

/// Configuration for the move-detection algorithm.
#[derive(Debug, Clone)]
pub struct MoveConfig {
    /// Minimum number of alphanumeric characters a normalized line must
    /// contain to count as "representative". Only representative lines seed
    /// a move or rank one move against another.
    pub min_alphanumeric: usize,

    /// Minimum number of matched (anchor) lines a move must contain, gaps
    /// excluded. A shorter one is discarded and its lines fall through to
    /// additions/deletions like any other unclaimed delete/add lines.
    pub min_move_lines: usize,

    /// Minimum per-line similarity, in [0.0, 1.0], for a pair of lines
    /// to be considered part of the same modified-move candidate. 1.0
    /// means strict equality; lower values allow lines that have been
    /// slightly edited during the move to still pair.
    pub min_similarity: f32,

    /// Anchor density a move with gaps must keep, computed as
    /// `2 * anchors / (old_span + new_span)`. Range [0.0, 1.0]; 1.0 means
    /// every line of the move on either side must be an anchor. Lower values
    /// allow more unanchored lines (additions/deletions inside the moved block).
    pub min_block_anchor_ratio: f32,

    /// Whitespace lenience used by the base line diff.
    pub base_whitespace: WhitespaceMode,

    /// Whitespace lenience used by move detection.
    /// Must be at least as lenient as `base_whitespace`; if it is set
    /// stricter, [`Self::effective_move_whitespace`] silently coerces it
    /// back up to `base_whitespace`. Going stricter than the base diff
    /// would be useless: the base diff has already declared those lines
    /// equal (so they are not in the delete/add pool to begin with).
    pub move_whitespace: WhitespaceMode,
}

impl Default for MoveConfig {
    fn default() -> Self {
        Self {
            min_alphanumeric: 3,
            min_move_lines: 3,
            min_similarity: 0.5,
            min_block_anchor_ratio: 0.5,
            // CRLF/LF transparent at the base level -- almost always what a
            // reviewer wants.
            base_whitespace: WhitespaceMode::IgnoreLineEndings,
            // Move detection tolerates indentation changes by default
            // (refactor that re-nests code is the canonical example).
            move_whitespace: WhitespaceMode::IgnoreSurrounding,
        }
    }
}

impl MoveConfig {
    /// The whitespace mode actually applied during move detection. Always
    /// `>= base_whitespace`.
    pub fn effective_move_whitespace(&self) -> WhitespaceMode {
        self.move_whitespace.max(self.base_whitespace)
    }
}

/// Apply a [`WhitespaceMode`] to a line yielded by `str::lines`. The
/// returned slice borrows from `line`; nothing is copied.
fn normalise_line(line: &str, mode: WhitespaceMode) -> &str {
    match mode {
        WhitespaceMode::Exact => line,
        // `str::lines` already strips `\n` and `\r\n` cleanly; this defends
        // against a lone trailing `\r` (or other oddball line ending).
        WhitespaceMode::IgnoreLineEndings => line.trim_end_matches('\r'),
        WhitespaceMode::IgnoreSurrounding => line.trim(),
    }
}

/// Per-line classification. After the base diff, every source line on each
/// side is either matched against a line on the other side ([`Tag::Unchanged`])
/// or unmatched ([`Tag::Changed`]). Move detection promotes some
/// [`Tag::Changed`] lines to [`Tag::Moved`] on both sides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tag {
    Unchanged,
    Changed,
    Moved,
}

/// One source line with its classification and two normalised forms:
/// `base_content` under the base diff's whitespace mode, and `move_content`
/// under the move-detection mode (at least as lenient).
#[derive(Clone, Copy, Debug)]
pub(crate) struct TaggedLine<'a> {
    pub(crate) tag: Tag,
    pub(crate) base_content: &'a str,
    pub(crate) move_content: &'a str,
}

/// Base-diff token source that emits lines with a chosen
/// [`WhitespaceMode`] applied. Tokens are `&str` slices of the original
/// input (no copying).
#[derive(Clone, Copy)]
struct NormalisedLines<'a> {
    rest: &'a str,
    mode: WhitespaceMode,
}

impl<'a> NormalisedLines<'a> {
    fn new(text: &'a str, mode: WhitespaceMode) -> Self {
        Self { rest: text, mode }
    }
}

impl<'a> Iterator for NormalisedLines<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        if self.rest.is_empty() {
            return None;
        }
        let end = self
            .rest
            .find('\n')
            .map(|i| i + 1)
            .unwrap_or(self.rest.len());
        let (raw, rem) = self.rest.split_at(end);
        self.rest = rem;
        Some(match self.mode {
            // Standard line-token convention: include the trailing
            // newline so CRLF and LF differ.
            WhitespaceMode::Exact => raw,
            WhitespaceMode::IgnoreLineEndings => {
                raw.strip_suffix('\n').unwrap_or(raw).trim_end_matches('\r')
            }
            WhitespaceMode::IgnoreSurrounding => raw.trim(),
        })
    }
}

impl<'a> imara_diff::TokenSource for NormalisedLines<'a> {
    type Token = &'a str;
    type Tokenizer = Self;
    fn tokenize(&self) -> Self::Tokenizer {
        *self
    }
    fn estimate_tokens(&self) -> u32 {
        // Take a small sample and extrapolate.
        let sample: usize = self.take(20).map(|line| line.len()).sum();
        if sample == 0 {
            100
        } else {
            (self.rest.len() * 20 / sample.max(1)) as u32
        }
    }
}

// ---------------------------------------------------------------------------
// Top-level entry points
// ---------------------------------------------------------------------------

/// Compute a diff between `old` and `new`, detecting moved line blocks.
/// Uses [`MoveConfig::default`]: CRLF/LF transparent at the base diff,
/// indentation changes ignored by move detection. See [`WhitespaceMode`]
/// to tune either.
///
/// Returned `DiffEntry` order is unspecified but deterministic.
pub fn diff_with_moves(old: &str, new: &str) -> Vec<DiffEntry> {
    diff_with_moves_config(old, new, &MoveConfig::default())
}

/// Like [`diff_with_moves`] but with explicit configuration.
pub fn diff_with_moves_config(old: &str, new: &str, config: &MoveConfig) -> Vec<DiffEntry> {
    let mut diff = diff_files(&[FilePair { path: "", old, new }], config);
    let hunks = diff.files.pop().map_or_else(Vec::new, |file| file.hunks);
    diff.moves
        .into_iter()
        .map(|m| DiffEntry::Move(m.hunk))
        .chain(hunks.into_iter().map(DiffEntry::Hunk))
        .collect()
}

/// The lines of one side of a change set, all files back to back with a
/// separator line between two files.
struct Joined<'a> {
    raw: Vec<&'a str>,
    tagged: Vec<TaggedLine<'a>>,
    /// Index in `raw` of the first line of each file.
    starts: Vec<usize>,
}

impl<'a> Joined<'a> {
    fn new(file_count: usize) -> Self {
        Self {
            raw: Vec::new(),
            tagged: Vec::new(),
            starts: Vec::with_capacity(file_count),
        }
    }

    fn push_file(
        &mut self,
        separator: Option<&'a str>,
        raw: Vec<&'a str>,
        tagged: Vec<TaggedLine<'a>>,
    ) {
        if let Some(separator) = separator {
            self.raw.push("");
            self.tagged.push(TaggedLine {
                tag: Tag::Unchanged,
                base_content: separator,
                move_content: separator,
            });
        }
        self.starts.push(self.raw.len());
        self.raw.extend(raw);
        self.tagged.extend(tagged);
    }

    /// The file holding line `index`, and the index of its first line.
    fn file_of(&self, index: usize) -> (usize, usize) {
        let file = self.starts.partition_point(|&start| start <= index) - 1;
        (file, self.starts[file])
    }
}

/// `range` of a joined side made local to the file starting at line `start`
/// (0-indexed); the empty range at 0 stays as it is.
fn local_range(range: &LineRange, start: usize) -> LineRange {
    if range.start == 0 && range.end == 0 {
        return range.clone();
    }
    LineRange::new(range.start - start, range.end - start)
}

/// One `TaggedLine` per source line: `Tag::Changed` for lines the base diff
/// classified as deleted or added, `Tag::Unchanged` for LCS-kept lines.
fn tag_lines<'l>(
    lines: &[&'l str],
    is_changed: impl Fn(u32) -> bool,
    config: &MoveConfig,
) -> Vec<TaggedLine<'l>> {
    lines
        .iter()
        .enumerate()
        .map(|(idx, line)| TaggedLine {
            tag: if is_changed(idx as u32) {
                Tag::Changed
            } else {
                Tag::Unchanged
            },
            base_content: normalise_line(line, config.base_whitespace),
            move_content: normalise_line(line, config.effective_move_whitespace()),
        })
        .collect()
}

/// Compute the diff of a change set, detecting blocks moved inside a file or between files.
///
/// Each file gets its own base diff. Move detection then runs on the changed
/// lines of all files at once, so a block can move to any file of the set.
pub fn diff_files(files: &[FilePair], config: &MoveConfig) -> ChangeSetDiff {
    use imara_diff::{Algorithm, Diff, InternedInput};

    let base_mode = config.base_whitespace;
    let move_mode = config.effective_move_whitespace();

    // A separator matches no real line, so the files never run into each
    // other: hunks, moves and slides all stop at unchanged lines that differ.
    let separators: Vec<String> = (0..files.len())
        .map(|index| format!("\0file\0{index}"))
        .collect();
    let mut old_side = Joined::new(files.len());
    let mut new_side = Joined::new(files.len());
    for (index, file) in files.iter().enumerate() {
        // Base line diff. Lines are interned under the configured
        // `base_whitespace` mode so CRLF/LF or indentation differences only
        // surface as a diff when the user actually wants them to.
        let input = InternedInput::new(
            NormalisedLines::new(file.old, base_mode),
            NormalisedLines::new(file.new, base_mode),
        );
        let diff = Diff::compute(Algorithm::Histogram, &input);

        let old_raw: Vec<&str> = file.old.lines().collect();
        let new_raw: Vec<&str> = file.new.lines().collect();
        let old_tagged = tag_lines(&old_raw, |idx| diff.is_removed(idx), config);
        let new_tagged = tag_lines(&new_raw, |idx| diff.is_added(idx), config);
        let separator = (index > 0).then(|| separators[index].as_str());
        old_side.push_file(separator, old_raw, old_tagged);
        new_side.push_file(separator, new_raw, new_tagged);
    }

    let move_ranges = moves::detect_moves(&mut old_side.tagged, &mut new_side.tagged, config);
    let moves: Vec<FileMove> = move_ranges
        .into_iter()
        .map(|(old_range, new_range)| {
            let old_block: Vec<String> = old_side.raw[old_range.clone()]
                .iter()
                .map(|s| s.to_string())
                .collect();
            let new_block: Vec<String> = new_side.raw[new_range.clone()]
                .iter()
                .map(|s| s.to_string())
                .collect();
            let inner_line_diff = line_diff(&old_block, &new_block, move_mode);
            let (old_file, old_start) = old_side.file_of(old_range.start);
            let (new_file, new_start) = new_side.file_of(new_range.start);
            FileMove {
                old_file,
                new_file,
                hunk: MoveHunk {
                    old_range: LineRange::new(
                        old_range.start - old_start + 1,
                        old_range.end - old_start + 1,
                    ),
                    new_range: LineRange::new(
                        new_range.start - new_start + 1,
                        new_range.end - new_start + 1,
                    ),
                    old_lines: old_block,
                    new_lines: new_block,
                    inner_line_diff,
                },
            }
        })
        .collect();

    let tagged_old = &old_side.tagged;
    let tagged_new = &new_side.tagged;
    let mut hunks: Vec<LineHunk> = Vec::new();

    // Output assembly: walk both `tagged_old` and `tagged_new` in
    // lockstep, gathering runs of `Tag::Changed` lines on each side
    // into hunks. `Tag::Unchanged` lines pair via the LCS and act as
    // sync points; `Tag::Moved` lines act as barriers (the accumulated
    // hunk flushes before we skip past them, so a move splits the
    // surrounding hunks rather than merging them across).
    let mut i = 0;
    let mut j = 0;
    let mut del_indices: Vec<usize> = Vec::new();
    let mut add_indices: Vec<usize> = Vec::new();

    loop {
        let old_tag = tagged_old.get(i).map(|old| old.tag);
        let new_tag = tagged_new.get(j).map(|new| new.tag);

        if old_tag == Some(Tag::Moved) || new_tag == Some(Tag::Moved) {
            emit_pending_hunk(
                &mut del_indices,
                &mut add_indices,
                &old_side.raw,
                &new_side.raw,
                base_mode,
                &mut hunks,
            );
            while i < tagged_old.len() && tagged_old[i].tag == Tag::Moved {
                i += 1;
            }
            while j < tagged_new.len() && tagged_new[j].tag == Tag::Moved {
                j += 1;
            }
            continue;
        }

        if old_tag == Some(Tag::Changed) {
            del_indices.push(i);
            i += 1;
            continue;
        }
        if new_tag == Some(Tag::Changed) {
            add_indices.push(j);
            j += 1;
            continue;
        }

        // Both sides are `Tag::Unchanged` (or both exhausted). This
        // is a sync point: any accumulated changes form one hunk
        // here. When both sides are exhausted, the final emit
        // happens and the loop terminates.
        emit_pending_hunk(
            &mut del_indices,
            &mut add_indices,
            &old_side.raw,
            &new_side.raw,
            base_mode,
            &mut hunks,
        );
        if old_tag.is_none() && new_tag.is_none() {
            break;
        }
        if i < tagged_old.len() {
            i += 1;
        }
        if j < tagged_new.len() {
            j += 1;
        }
    }

    // Separators are synchronisation points on both sides, so both sides of a
    // hunk always lie in the same file.
    let mut file_diffs: Vec<FileDiff> = files
        .iter()
        .map(|file| FileDiff {
            path: file.path.to_string(),
            hunks: Vec::new(),
        })
        .collect();
    for hunk in hunks {
        let (file, old_start, new_start) = if hunk.old_content.is_empty() {
            let (file, new_start) = new_side.file_of(hunk.new_range.start - 1);
            (file, old_side.starts[file], new_start)
        } else {
            let (file, old_start) = old_side.file_of(hunk.old_range.start - 1);
            (file, old_start, new_side.starts[file])
        };
        file_diffs[file].hunks.push(LineHunk {
            old_range: local_range(&hunk.old_range, old_start),
            new_range: local_range(&hunk.new_range, new_start),
            ..hunk
        });
    }

    ChangeSetDiff {
        files: file_diffs,
        moves,
    }
}

/// Group the pending changed lines into hunks, push them, and clear both buffers.
fn emit_pending_hunk(
    del_indices: &mut Vec<usize>,
    add_indices: &mut Vec<usize>,
    old_lines_raw: &[&str],
    new_lines_raw: &[&str],
    mode: WhitespaceMode,
    results: &mut Vec<LineHunk>,
) {
    if del_indices.is_empty() && add_indices.is_empty() {
        return;
    }
    let old_block: Vec<String> = del_indices
        .iter()
        .map(|&i| old_lines_raw[i].to_string())
        .collect();
    let new_block: Vec<String> = add_indices
        .iter()
        .map(|&j| new_lines_raw[j].to_string())
        .collect();
    // Each buffer is a run of consecutive lines, so its first index is the base.
    let old_base = del_indices.first().map(|&i| i + 1).unwrap_or(0);
    let new_base = add_indices.first().map(|&j| j + 1).unwrap_or(0);
    for hunk in word_diff::grouped_hunks(&old_block, &new_block, old_base, new_base, mode) {
        results.push(hunk);
    }
    del_indices.clear();
    add_indices.clear();
}

/// Line diff of a moved block's two sides, with 1-based ranges inside the block.
fn line_diff(old_lines: &[String], new_lines: &[String], mode: WhitespaceMode) -> Vec<LineHunk> {
    use imara_diff::{Algorithm, Diff, InternedInput};

    let old_joined = old_lines.join("\n");
    let new_joined = new_lines.join("\n");
    let input = InternedInput::new(
        NormalisedLines::new(&old_joined, mode),
        NormalisedLines::new(&new_joined, mode),
    );
    let diff = Diff::compute(Algorithm::Histogram, &input);

    let mut hunks = Vec::new();
    for h in diff.hunks() {
        let (os, oe) = (h.before.start as usize, h.before.end as usize);
        let (ns, ne) = (h.after.start as usize, h.after.end as usize);
        hunks.extend(word_diff::grouped_hunks(
            &old_lines[os..oe],
            &new_lines[ns..ne],
            os + 1,
            ns + 1,
            mode,
        ));
    }
    hunks
}

#[cfg(test)]
mod tests;
