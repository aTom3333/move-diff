use std::{collections::HashMap, num::NonZeroUsize, ops::Range};

use itertools::Itertools;

pub mod render;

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
    /// Empty for pure additions, pure deletions, or when the algorithm has
    /// not (yet) computed a word-level diff.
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
    /// contain to count as "representative".  Blocks with no representative
    /// line are not eligible to form a move on their own.
    pub min_alphanumeric: usize,

    /// Whitespace lenience used by the base line diff.
    pub base_whitespace: WhitespaceMode,

    /// Whitespace lenience used by move detection.
    /// Must be at least as lenient as `base_whitespace`; if it is set
    /// stricter, [`Self::effective_move_whitespace`] silently coerces it
    /// back up to `base_whitespace`. Going stricter than the base diff
    /// would be useless: imara-diff has already declared those lines
    /// equal (so they are not in the delete/add pool to begin with).
    pub move_whitespace: WhitespaceMode,
}

impl Default for MoveConfig {
    fn default() -> Self {
        Self {
            min_alphanumeric: 3,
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

/// Per-line classification used by the slider phase. After the base
/// diff, every source line on each side is either matched against a
/// line on the other side ([`Tag::Unchanged`]) or unmatched
/// ([`Tag::Changed`]). The later move-detection phase promotes some
/// [`Tag::Changed`] entries to [`Tag::Moved`] on both sides in lockstep
/// pairs. Sliders run before move detection, so they only see
/// [`Tag::Unchanged`] and [`Tag::Changed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // `Moved` is reserved for the upcoming move-detection refactor.
enum Tag {
    Unchanged,
    Changed,
    Moved,
}

/// One source line with its current classification. The slider phase
/// works on a /dense/ array (one [`TaggedLine`] per source line, in
/// file order). `content` is the move-mode-normalised form (a slice
/// of the original input).
///
/// Sliding redistributes [`Tag`]s within an array while preserving the
/// cardinality of [`Tag::Changed`] on that side. See
/// `algorithm-spec.org` ("Slider mechanics, per side") for the model.
#[derive(Clone, Copy, Debug)]
struct TaggedLine<'a> {
    tag: Tag,
    content: &'a str,
}

/// Sparse view of one side's [`Tag::Changed`] entries: a line's
/// position in the source file paired with its content. Downstream of
/// the slider phase (candidate enumeration, output assembly) finds
/// this shape easier to work with than the dense [`TaggedLine`] array.
#[derive(Clone, Copy, Debug)]
struct IndexedLine<'a> {
    file_idx: usize,
    content: &'a str,
}

/// Slider direction.
#[derive(Clone, Copy)]
enum SlideDir {
    Down,
    Up,
}

/// A half-open range `[start, end)` of positions in a [`TaggedLine`]
/// array covering one slider hunk -- a maximal run of [`Tag::Changed`]
/// entries.
#[derive(Clone, Copy)]
struct Hunk {
    start: usize,
    end: usize,
}

/// A candidate slide: a hunk and the direction it would shift by one.
#[derive(Clone, Copy)]
struct SlideOp {
    hunk: Hunk,
    direction: SlideDir,
}

/// Longest run of content-equal lines that, on the `other` side, is
/// also a run of [`Tag::Changed`] entries. This is the metric a slide
/// is judged by: it directly reflects the longest move candidate that
/// move detection would find for this hunk's slice.
///
/// `other_by_content` maps each content string to the positions in
/// `other` where a [`Tag::Changed`] entry has that content. Lets the
/// inner loop skip every position whose content can't match.
fn longest_consecutive_match(
    subject: &[TaggedLine],
    hunk: Hunk,
    other: &[TaggedLine],
    other_by_content: &HashMap<&str, Vec<usize>>,
) -> usize {
    let mut best = 0;
    for i in hunk.start..hunk.end {
        let Some(candidates) = other_by_content.get(subject[i].content) else {
            continue;
        };
        for &j in candidates {
            let mut k = 0;
            while i + k < hunk.end
                && j + k < other.len()
                && other[j + k].tag == Tag::Changed
                && subject[i + k].content == other[j + k].content
            {
                k += 1;
            }
            if k > best {
                best = k;
            }
        }
    }
    best
}

/// Return the slide on `hunk` in `direction` if it is legal: the
/// LCS-kept neighbour just outside the run must have the same content
/// as the boundary record being released. Pure -- no mutation, no
/// scoring.
fn propose_slide(subject: &[TaggedLine], hunk: Hunk, direction: SlideDir) -> Option<SlideOp> {
    match direction {
        SlideDir::Down => {
            if hunk.end >= subject.len() || subject[hunk.end].tag != Tag::Unchanged {
                return None;
            }
            if subject[hunk.start].content != subject[hunk.end].content {
                return None;
            }
        }
        SlideDir::Up => {
            if hunk.start == 0 || subject[hunk.start - 1].tag != Tag::Unchanged {
                return None;
            }
            if subject[hunk.start - 1].content != subject[hunk.end - 1].content {
                return None;
            }
        }
    }
    Some(SlideOp { hunk, direction })
}

/// Where the hunk would land after `op` is applied, accounting for a
/// possible merge with an adjacent [`Tag::Changed`] run. Pure -- no
/// mutation.
fn hunk_after_slide(subject: &[TaggedLine], op: &SlideOp) -> Hunk {
    match op.direction {
        SlideDir::Down => {
            let start = op.hunk.start + 1;
            let mut end = op.hunk.end + 1;
            while end < subject.len() && subject[end].tag == Tag::Changed {
                end += 1;
            }
            Hunk { start, end }
        }
        SlideDir::Up => {
            let end = op.hunk.end - 1;
            let mut start = op.hunk.start - 1;
            while start > 0 && subject[start - 1].tag == Tag::Changed {
                start -= 1;
            }
            Hunk { start, end }
        }
    }
}

/// Apply `op` in place: flip the two boundary tags. The boundary
/// record on this side becomes [`Tag::Unchanged`] (joins the LCS in
/// its identical-content neighbour's place), and the neighbour just
/// outside the run becomes [`Tag::Changed`]. Cardinality of
/// [`Tag::Changed`] on this side is preserved.
fn apply_slide(subject: &mut [TaggedLine], op: &SlideOp) {
    match op.direction {
        SlideDir::Down => {
            subject[op.hunk.start].tag = Tag::Unchanged;
            subject[op.hunk.end].tag = Tag::Changed;
        }
        SlideDir::Up => {
            subject[op.hunk.start - 1].tag = Tag::Changed;
            subject[op.hunk.end - 1].tag = Tag::Unchanged;
        }
    }
}

/// Build a content index: map each line's content to the positions in
/// `subject` where a [`Tag::Changed`] entry has that content.
fn build_content_index<'a>(subject: &[TaggedLine<'a>]) -> HashMap<&'a str, Vec<usize>> {
    let mut idx: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, t) in subject.iter().enumerate() {
        if t.tag == Tag::Changed {
            idx.entry(t.content).or_default().push(i);
        }
    }
    idx
}

/// Saturate one hunk: take as many beneficial slides as possible in
/// each direction (saturating one direction before switching to the
/// other). Returns the final hunk position. Multi-line slide chains
/// and merges with adjacent [`Tag::Changed`] runs are absorbed within
/// this call.
fn saturate_hunk(
    subject: &mut [TaggedLine],
    hunk: Hunk,
    other: &[TaggedLine],
    other_by_content: &HashMap<&str, Vec<usize>>,
) -> Hunk {
    let mut current = longest_consecutive_match(subject, hunk, other, other_by_content);
    let mut current_hunk = hunk;

    for direction in [SlideDir::Down, SlideDir::Up] {
        while let Some(op) = propose_slide(subject, current_hunk, direction) {
            let predicted = hunk_after_slide(subject, &op);
            let trial = longest_consecutive_match(subject, predicted, other, other_by_content);
            if trial <= current {
                break;
            }
            apply_slide(subject, &op);
            current_hunk = predicted;
            current = trial;
        }
    }

    current_hunk
}

/// Visit every hunk in `subject` left-to-right and apply its
/// beneficial slides. Returns `true` if any slide was applied.
///
/// Hunks are re-found incrementally as we walk: after each hunk is
/// saturated we resume scanning at the saturated hunk's final `end`,
/// so a hunk that merged with a downstream neighbour during sliding
/// isn't visited again (its lines are now part of the merged hunk's
/// saturated result).
fn try_apply_slides_pass(
    subject: &mut [TaggedLine],
    other: &[TaggedLine],
    other_by_content: &HashMap<&str, Vec<usize>>,
) -> bool {
    let mut any_applied = false;
    let mut cursor = 0;
    while cursor < subject.len() {
        while cursor < subject.len() && subject[cursor].tag != Tag::Changed {
            cursor += 1;
        }
        if cursor >= subject.len() {
            break;
        }
        let mut end = cursor + 1;
        while end < subject.len() && subject[end].tag == Tag::Changed {
            end += 1;
        }
        let hunk = Hunk { start: cursor, end };

        let final_hunk = saturate_hunk(subject, hunk, other, other_by_content);
        if final_hunk.start != hunk.start || final_hunk.end != hunk.end {
            any_applied = true;
        }
        cursor = final_hunk.end;
    }
    any_applied
}

/// Slider redistribution on one side: shift hunk boundaries to improve
/// per-hunk alignment with `other`. The metric is per-hunk -- comparing
/// the longest aligned run between this hunk and `other`, before vs
/// after each candidate slide -- so smaller hunks aren't starved by a
/// much larger move elsewhere in the file. A slide is applied only
/// when it strictly improves the metric, which also kills oscillation:
/// a `}`-boundary hunk can usually slide in either direction, and
/// without the strict guard the algorithm would loop.
///
/// Runs on ONE side (the `subject`); `other` is read-only here. The
/// caller is expected to invoke this twice with the sides swapped.
/// See `algorithm-spec.org` ("Slider mechanics, per side").
fn apply_sliders(subject: &mut [TaggedLine], other: &[TaggedLine]) {
    let other_by_content = build_content_index(other);

    // Most files converge in one pass: multi-line chains and merges
    // with adjacent runs are absorbed as a hunk slides. The outer cap
    // defends against the edge case where a slide on hunk A brings its
    // boundary flush against hunk B without merging -- they're an
    // adjacent pair that would parse as one Changed run on a fresh
    // scan, opening up new slide opportunities not visible on the
    // first pass.
    const MAX_SLIDER_PASSES: usize = 8;
    for _ in 0..MAX_SLIDER_PASSES {
        if !try_apply_slides_pass(subject, other, &other_by_content) {
            break;
        }
    }
}

/// [`imara_diff::TokenSource`] that emits lines with a chosen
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
            // Same as `imara_diff::sources::lines`: token includes the
            // trailing newline so CRLF and LF differ.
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
        // Match what `imara_diff::sources::ByteLines::estimate_tokens`
        // does: take a small sample and extrapolate.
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
    use imara_diff::{Algorithm, Diff, InternedInput};

    // Base line diff. Lines are interned under the configured
    // `base_whitespace` mode so CRLF/LF or indentation differences only
    // surface as a diff when the user actually wants them to.
    let input = InternedInput::new(
        NormalisedLines::new(old, config.base_whitespace),
        NormalisedLines::new(new, config.base_whitespace),
    );
    let diff = Diff::compute(Algorithm::Histogram, &input);

    let old_lines_raw: Vec<&str> = old.lines().collect();
    let new_lines_raw: Vec<&str> = new.lines().collect();

    // Move-detection normalisation. Move detection normalises at least
    // as leniently as the base diff.
    let move_mode = config.effective_move_whitespace();

    // Dense per-line classification for the slider phase. One
    // `TaggedLine` per source line on each side: `Tag::Changed` for
    // lines imara classified as delete/add, `Tag::Unchanged` for LCS-
    // kept lines. Sliders mutate these arrays in place.
    let tag_for = |is_changed: bool| {
        if is_changed {
            Tag::Changed
        } else {
            Tag::Unchanged
        }
    };
    let mut tagged_old: Vec<TaggedLine> = old_lines_raw
        .iter()
        .enumerate()
        .map(|(idx, line)| TaggedLine {
            tag: tag_for(diff.is_removed(idx as u32)),
            content: normalise_line(line, move_mode),
        })
        .collect();
    let mut tagged_new: Vec<TaggedLine> = new_lines_raw
        .iter()
        .enumerate()
        .map(|(idx, line)| TaggedLine {
            tag: tag_for(diff.is_added(idx as u32)),
            content: normalise_line(line, move_mode),
        })
        .collect();

    // Slider redistribution. Where imara left a slidable boundary --
    // the boundary record on this side is identical (under the
    // equivalence relation) to its LCS-kept neighbour just outside the
    // run -- shift the hunk by one if that brings its boundary content
    // to a file position where the OTHER side has a matching entry.
    // Run once per side: each call only mutates `subject`, and the
    // pair of calls between them redistribute boundaries on both
    // sides.
    apply_sliders(&mut tagged_new, &tagged_old);
    apply_sliders(&mut tagged_old, &tagged_new);

    // Project the slid dense arrays to sparse `IndexedLine` vectors
    // for the downstream pipeline (candidate enumeration, output
    // assembly) which still consumes that shape.
    let deleted: Vec<IndexedLine> = tagged_old
        .iter()
        .enumerate()
        .filter(|(_, t)| t.tag == Tag::Changed)
        .map(|(idx, t)| IndexedLine {
            file_idx: idx,
            content: t.content,
        })
        .collect();
    let added: Vec<IndexedLine> = tagged_new
        .iter()
        .enumerate()
        .filter(|(_, t)| t.tag == Tag::Changed)
        .map(|(idx, t)| IndexedLine {
            file_idx: idx,
            content: t.content,
        })
        .collect();

    // Content-to-position index over added lines.
    let content_to_added_pos: HashMap<&str, Vec<usize>> = {
        let mut map: HashMap<&str, Vec<usize>> = HashMap::new();
        for (added_idx, entry) in added.iter().enumerate() {
            map.entry(entry.content).or_default().push(added_idx);
        }
        map
    };

    let mut block_candidates =
        enumerate_candidate_blocks(&deleted, &added, &content_to_added_pos, config);
    block_candidates.sort_by(|lhs, rhs| rhs.len.cmp(&lhs.len));

    let mut deleted_used = vec![false; deleted.len()];
    let mut added_used = vec![false; added.len()];

    let mut results: Vec<DiffEntry> = Vec::new();

    for candidate in block_candidates.iter() {
        let free = deleted_used[candidate.deleted_start..]
            .iter()
            .zip(added_used[candidate.added_start..].iter())
            .take(candidate.len.into())
            .all(|(du, au)| !du && !au);

        if !free {
            continue;
        }

        // Skip blocks with no representative line at all.
        let has_representative = deleted[candidate.deleted_start..]
            .iter()
            .take(candidate.len.into())
            .any(|entry| {
                entry
                    .content
                    .chars()
                    .filter(|c| c.is_alphanumeric())
                    .count()
                    >= config.min_alphanumeric
            });
        if !has_representative {
            continue;
        }

        // Mark lines used.
        deleted_used[candidate.deleted_start..]
            .iter_mut()
            .zip(added_used[candidate.added_start..].iter_mut())
            .take(candidate.len.into())
            .for_each(|(du, au)| {
                *du = true;
                *au = true;
            });

        let old_line_idx = deleted[candidate.deleted_start].file_idx;
        let new_line_idx = added[candidate.added_start].file_idx;
        let line_count: usize = candidate.len.into();

        let old_block: Vec<String> = old_lines_raw
            .iter()
            .skip(old_line_idx)
            .take(line_count)
            .map(|s| s.to_string())
            .collect();
        let new_block: Vec<String> = new_lines_raw
            .iter()
            .skip(new_line_idx)
            .take(line_count)
            .map(|s| s.to_string())
            .collect();

        results.push(DiffEntry::Move(MoveHunk {
            old_range: LineRange::new(old_line_idx + 1, old_line_idx + line_count + 1),
            new_range: LineRange::new(new_line_idx + 1, new_line_idx + line_count + 1),
            old_lines: old_block,
            new_lines: new_block,
            inner_line_diff: Vec::new(),
        }));
    }

    // Remaining unused deleted lines become deletion hunks, grouped by
    // file-line consecutiveness.  Filter MUST come before enumerate so
    // that `idx` counts only unused entries; otherwise the chunk_by key
    // collapses non-adjacent file lines into a single hunk.
    for chunk in deleted
        .iter()
        .zip(deleted_used.iter())
        .filter(|(_, used)| !**used)
        .map(|(entry, _)| entry)
        .enumerate()
        .chunk_by(|(idx, entry)| entry.file_idx as isize - *idx as isize)
        .into_iter()
        .map(|(_, group)| group.collect::<Vec<_>>())
    {
        let start_idx = chunk.first().unwrap().1.file_idx;
        let end_idx = chunk.last().unwrap().1.file_idx + 1;
        let lines: Vec<String> = chunk
            .iter()
            .map(|(_, entry)| old_lines_raw[entry.file_idx].to_string())
            .collect();
        // new_range is the placeholder (0..0): the current algorithm does
        // not compute the insertion point for a pure deletion.
        results.push(DiffEntry::Hunk(LineHunk {
            old_range: LineRange::new(start_idx + 1, end_idx + 1),
            new_range: LineRange::new(0, 0),
            old_content: lines,
            new_content: Vec::new(),
            inner_word_diff: Vec::new(),
        }));
    }

    // Remaining unused added lines become addition hunks.  Same shape as
    // the deleted side above.
    for chunk in added
        .iter()
        .zip(added_used.iter())
        .filter(|(_, used)| !**used)
        .map(|(entry, _)| entry)
        .enumerate()
        .chunk_by(|(idx, entry)| entry.file_idx as isize - *idx as isize)
        .into_iter()
        .map(|(_, group)| group.collect::<Vec<_>>())
    {
        let start_idx = chunk.first().unwrap().1.file_idx;
        let end_idx = chunk.last().unwrap().1.file_idx + 1;
        let lines: Vec<String> = chunk
            .iter()
            .map(|(_, entry)| new_lines_raw[entry.file_idx].to_string())
            .collect();
        results.push(DiffEntry::Hunk(LineHunk {
            old_range: LineRange::new(0, 0),
            new_range: LineRange::new(start_idx + 1, end_idx + 1),
            old_content: Vec::new(),
            new_content: lines,
            inner_word_diff: Vec::new(),
        }));
    }

    results
}

// ---------------------------------------------------------------------------
// Internal: candidate enumeration (unchanged from the original algorithm)
// ---------------------------------------------------------------------------

struct CandidateBlock {
    deleted_start: usize,
    added_start: usize,
    len: NonZeroUsize,
}

/// Extend a candidate block forward as long as normalised lines match and
/// file line numbers remain consecutive on both sides.
fn compute_candidate_block(
    deleted: &[IndexedLine],
    added: &[IndexedLine],
    deleted_start: usize,
    added_start: usize,
    _config: &MoveConfig,
) -> Option<CandidateBlock> {
    let len = deleted[deleted_start..]
        .iter()
        .zip(added[added_start..].iter())
        .scan(None::<(usize, usize)>, |prev, (del, add)| {
            let is_match = del.content == add.content
                && prev.map_or(true, |(pd, pa)| {
                    del.file_idx == pd + 1 && add.file_idx == pa + 1
                });
            *prev = Some((del.file_idx, add.file_idx));
            Some(is_match)
        })
        .take_while(|&m| m)
        .count();

    NonZeroUsize::new(len).map(|len| CandidateBlock {
        deleted_start,
        added_start,
        len,
    })
}

/// Build the list of candidate move blocks.  Only genuine block starts are
/// emitted (positions whose predecessor on both sides did not also match).
fn enumerate_candidate_blocks<'a>(
    deleted: &[IndexedLine<'a>],
    added: &[IndexedLine<'a>],
    content_to_added_pos: &HashMap<&'a str, Vec<usize>>,
    config: &MoveConfig,
) -> Vec<CandidateBlock> {
    let mut candidates = Vec::new();

    for (deleted_idx, del_entry) in deleted.iter().enumerate() {
        let Some(matching) = content_to_added_pos.get(del_entry.content) else {
            continue;
        };
        for &added_idx in matching {
            let is_interior = deleted_idx > 0 && added_idx > 0 && {
                let prev_del = &deleted[deleted_idx - 1];
                let prev_add = &added[added_idx - 1];
                let curr_add = &added[added_idx];
                prev_del.content == prev_add.content
                    && del_entry.file_idx == prev_del.file_idx + 1
                    && curr_add.file_idx == prev_add.file_idx + 1
            };
            if !is_interior {
                if let Some(c) =
                    compute_candidate_block(deleted, added, deleted_idx, added_idx, config)
                {
                    candidates.push(c);
                }
            }
        }
    }

    candidates
}

#[cfg(test)]
mod tests;
