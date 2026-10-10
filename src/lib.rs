use std::{collections::HashMap, ops::Range};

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

    /// Minimum number of matched (anchor) lines a move block must contain,
    /// checked after candidate merging. Merged blocks with fewer anchors are
    /// discarded and their lines fall through to additions/deletions like any
    /// other unclaimed delete/add lines.
    pub min_move_lines: usize,

    /// Minimum per-line similarity, in [0.0, 1.0], for a pair of lines
    /// to be considered part of the same modified-move candidate. 1.0
    /// means strict equality; lower values allow lines that have been
    /// slightly edited during the move to still pair.
    pub min_similarity: f32,

    /// Anchor density required to merge two adjacent candidate blocks
    /// into one larger block during the merge pass. Computed as
    /// `2 * total_anchors / (merged_old_span + merged_new_span)`.
    /// Range [0.0, 1.0]; 1.0 means every line of the merged block on
    /// either side must be an anchor. Lower values allow more
    /// unanchored lines (additions/deletions inside the moved block).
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

/// Token set for one line: a maximal run of alphanumeric characters
/// is one token; punctuation and whitespace are separators only.
type TokenSet<'a> = std::collections::HashSet<&'a str>;

fn tokenize_line(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
}

/// Token-Jaccard similarity between two lines, given their
/// pre-computed token sets, in [0.0, 1.0]. Identical-content fast
/// path returns 1.0 without consulting the sets. Length pre-filter:
/// if `min(|a|, |b|) / max(|a|, |b|) < min_similarity` the result
/// cannot reach the threshold, so we short-circuit to 0.0.
fn line_similarity(
    a_content: &str,
    b_content: &str,
    a_tokens: &TokenSet,
    b_tokens: &TokenSet,
    min_similarity: f32,
) -> f32 {
    if a_content == b_content {
        return 1.0;
    }
    let (lo, hi) = if a_tokens.len() <= b_tokens.len() {
        (a_tokens.len(), b_tokens.len())
    } else {
        (b_tokens.len(), a_tokens.len())
    };
    if (hi as f32) * min_similarity > lo as f32 {
        return 0.0;
    }
    let union = a_tokens.union(b_tokens).count();
    if union == 0 {
        return 0.0;
    }
    let intersection = a_tokens.intersection(b_tokens).count();
    intersection as f32 / union as f32
}

/// One [`TokenSet`] per source line, indexed by file position.
/// `None` at positions where the line is not [`Tag::Changed`] (no
/// need to tokenize lines that can't participate in a candidate).
type TokenIndex<'a> = Vec<Option<TokenSet<'a>>>;

fn precompute_tokens<'a>(tagged: &[TaggedLine<'a>]) -> TokenIndex<'a> {
    tagged
        .iter()
        .map(|t| (t.tag == Tag::Changed).then(|| tokenize_line(t.move_content).collect()))
        .collect()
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
enum Tag {
    Unchanged,
    Changed,
    Moved,
}

/// One source line with its current classification. The slider phase
/// works on a /dense/ array (one [`TaggedLine`] per source line, in
/// file order). Each line carries two normalised forms:
/// `base_content` is normalised under the base diff's whitespace mode
/// and matches the equivalence relation the base diff used;
/// `move_content` is normalised under the move-detection whitespace
/// mode (at least as lenient as the base mode). The slider's
/// boundary check uses `base_content` -- a slide is only legal
/// between records the base diff would have considered
/// interchangeable -- while the slider's
/// per-hunk metric and move-detection candidate enumeration use
/// `move_content`.
///
/// Sliding redistributes [`Tag`]s within an array while preserving the
/// cardinality of [`Tag::Changed`] on that side. See
/// `algorithm-spec.org` ("Slider mechanics, per side") for the model.
#[derive(Clone, Copy, Debug)]
struct TaggedLine<'a> {
    tag: Tag,
    base_content: &'a str,
    move_content: &'a str,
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
        let Some(candidates) = other_by_content.get(subject[i].move_content) else {
            continue;
        };
        for &j in candidates {
            let mut k = 0;
            while i + k < hunk.end
                && j + k < other.len()
                && other[j + k].tag == Tag::Changed
                && subject[i + k].move_content == other[j + k].move_content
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

/// Number of lines of `hunk` that match, in order, [`Tag::Changed`] lines of
/// `other` with the same content: the length of their longest common subsequence.
fn ordered_match_count(
    subject: &[TaggedLine],
    hunk: Hunk,
    other: &[TaggedLine],
    other_by_content: &HashMap<&str, Vec<usize>>,
) -> usize {
    use imara_diff::{Algorithm, Diff, InternedInput};

    // Lines of `other` whose content is nowhere in the hunk cannot be part
    // of the common subsequence, so we leave them out.
    let hunk_lines = &subject[hunk.start..hunk.end];
    let mut positions: Vec<usize> = hunk_lines
        .iter()
        .filter_map(|t| other_by_content.get(t.move_content))
        .flatten()
        .copied()
        .collect();
    positions.sort_unstable();
    positions.dedup();

    let mut input = InternedInput::default();
    input.update_before(hunk_lines.iter().map(|t| t.move_content));
    input.update_after(positions.iter().map(|&j| other[j].move_content));
    let diff = Diff::compute(Algorithm::Myers, &input);
    hunk_lines.len() - diff.count_removals() as usize
}

/// How well `hunk` lines up with `other`: its longest run of consecutive
/// matching lines, then its number of lines matching in order.
fn hunk_score(
    subject: &[TaggedLine],
    hunk: Hunk,
    other: &[TaggedLine],
    other_by_content: &HashMap<&str, Vec<usize>>,
) -> (usize, usize) {
    (
        longest_consecutive_match(subject, hunk, other, other_by_content),
        ordered_match_count(subject, hunk, other, other_by_content),
    )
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
            if subject[hunk.start].base_content != subject[hunk.end].base_content {
                return None;
            }
        }
        SlideDir::Up => {
            if hunk.start == 0 || subject[hunk.start - 1].tag != Tag::Unchanged {
                return None;
            }
            if subject[hunk.start - 1].base_content != subject[hunk.end - 1].base_content {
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

/// Build a content index over `subject`'s [`Tag::Changed`] entries,
/// keyed by `move_content`. Used by the slider metric and move-
/// detection candidate enumeration.
fn build_content_index<'a>(subject: &[TaggedLine<'a>]) -> HashMap<&'a str, Vec<usize>> {
    let mut idx: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, t) in subject.iter().enumerate() {
        if t.tag == Tag::Changed {
            idx.entry(t.move_content).or_default().push(i);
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
    let mut current = hunk_score(subject, hunk, other, other_by_content);
    let mut current_hunk = hunk;

    for direction in [SlideDir::Down, SlideDir::Up] {
        while let Some(op) = propose_slide(subject, current_hunk, direction) {
            let predicted = hunk_after_slide(subject, &op);
            let trial = hunk_score(subject, predicted, other, other_by_content);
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
/// the [`hunk_score`] of this hunk against `other`, before vs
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
    use imara_diff::{Algorithm, Diff, InternedInput};

    // Base line diff. Lines are interned under the configured
    // `base_whitespace` mode so CRLF/LF or indentation differences only
    // surface as a diff when the user actually wants them to.
    let input = InternedInput::new(
        NormalisedLines::new(old, config.base_whitespace),
        NormalisedLines::new(new, config.base_whitespace),
    );
    let diff = Diff::compute(Algorithm::Histogram, &input);

    // Remember original hunks
    let base_hunks: Vec<BaseHunk> = diff
        .hunks()
        .map(|h| BaseHunk {
            old_range: h.before.start as usize..h.before.end as usize,
            new_range: h.after.start as usize..h.after.end as usize,
        })
        .collect();

    let old_lines_raw: Vec<&str> = old.lines().collect();
    let new_lines_raw: Vec<&str> = new.lines().collect();

    let base_mode = config.base_whitespace;
    let move_mode = config.effective_move_whitespace();

    // Dense per-line classification for the slider phase. One
    // `TaggedLine` per source line on each side: `Tag::Changed` for
    // lines the base diff classified as delete/add, `Tag::Unchanged`
    // for LCS-kept lines. Each line carries both normalisations:
    // `base_content` for the slider boundary check (the base diff's
    // equivalence relation) and `move_content` for move detection.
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
            base_content: normalise_line(line, base_mode),
            move_content: normalise_line(line, move_mode),
        })
        .collect();
    let mut tagged_new: Vec<TaggedLine> = new_lines_raw
        .iter()
        .enumerate()
        .map(|(idx, line)| TaggedLine {
            tag: tag_for(diff.is_added(idx as u32)),
            base_content: normalise_line(line, base_mode),
            move_content: normalise_line(line, move_mode),
        })
        .collect();

    // Slider redistribution. Where the base diff left a slidable boundary --
    // the boundary record on this side is identical (under the
    // equivalence relation) to its LCS-kept neighbour just outside the
    // run -- shift the hunk by one if that brings its boundary content
    // to a file position where the OTHER side has a matching entry.
    // Run once per side: each call only mutates `subject`, and the
    // pair of calls between them redistribute boundaries on both
    // sides.
    apply_sliders(&mut tagged_new, &tagged_old);
    apply_sliders(&mut tagged_old, &tagged_new);

    // Move detection works directly on the slid dense arrays.
    // Brute-force enumeration produces tight candidate blocks where
    // every line on each side is an anchor. The merge pass then walks
    // adjacent candidates and joins them into larger blocks when the
    // anchor density across the merged region clears
    // `min_block_anchor_ratio` -- this is how a relocated function
    // with internal additions/deletions surfaces as one move with
    // gaps rather than several small contiguous moves.
    let initial_candidates = enumerate_candidate_blocks(&tagged_old, &tagged_new, config);
    let mut block_candidates =
        merge_candidates(initial_candidates, &tagged_old, &tagged_new, config);

    // A move must relocate at least `min_move_lines` matched lines. Applied
    // after merging so short runs can first combine into a larger block; a
    // block that stays small (e.g. a lone swapped line) is dropped and its
    // lines fall through to additions/deletions.
    block_candidates.retain(|c| c.anchor_count >= config.min_move_lines);

    block_candidates.sort_by(|lhs, rhs| {
        rhs.content_anchor_count
            .cmp(&lhs.content_anchor_count)
            .then_with(|| {
                rhs.similarity_sum
                    .partial_cmp(&lhs.similarity_sum)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    // A candidate with both sides in the same base hunk is a change in
    // place, not a move.
    let (in_place_candidates, move_candidates): (Vec<CandidateBlock>, Vec<CandidateBlock>) =
        block_candidates
            .into_iter()
            .partition(|c| within_single_base_hunk(c, &base_hunks));

    let mut results: Vec<DiffEntry> = Vec::new();

    // Lines that a change in place holds: they stay ordinary changes.
    let mut held_old = vec![false; tagged_old.len()];
    let mut held_new = vec![false; tagged_new.len()];

    // Greedy acceptance. A candidate is accepted if every line in
    // both its old and new ranges is still `Tag::Changed` and not held
    // (not yet claimed by a higher-priority candidate). Accepted
    // candidates flip their lines to `Tag::Moved` on both sides; the
    // ranges can differ in length when the candidate is a merged block.
    for candidate in move_candidates.iter() {
        let old_range = candidate.old_start..candidate.old_end;
        let new_range = candidate.new_start..candidate.new_end;

        if !is_free(candidate, &tagged_old, &tagged_new, &held_old, &held_new) {
            continue;
        }
        // A change in place that shares lines with the move and pairs its
        // own lines at least as closely holds them, so the move loses them.
        for local in &in_place_candidates {
            if overlaps(local, candidate)
                && local.average_similarity() >= candidate.average_similarity()
                && is_free(local, &tagged_old, &tagged_new, &held_old, &held_new)
            {
                held_old[local.old_start..local.old_end].fill(true);
                held_new[local.new_start..local.new_end].fill(true);
            }
        }
        if !is_free(candidate, &tagged_old, &tagged_new, &held_old, &held_new) {
            continue;
        }

        for i in old_range.clone() {
            tagged_old[i].tag = Tag::Moved;
        }
        for j in new_range.clone() {
            tagged_new[j].tag = Tag::Moved;
        }

        let old_block: Vec<String> = old_lines_raw[old_range.clone()]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let new_block: Vec<String> = new_lines_raw[new_range.clone()]
            .iter()
            .map(|s| s.to_string())
            .collect();

        let inner_line_diff = line_diff(&old_block, &new_block, move_mode);

        results.push(DiffEntry::Move(MoveHunk {
            old_range: LineRange::new(old_range.start + 1, old_range.end + 1),
            new_range: LineRange::new(new_range.start + 1, new_range.end + 1),
            old_lines: old_block,
            new_lines: new_block,
            inner_line_diff,
        }));
    }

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
                &old_lines_raw,
                &new_lines_raw,
                base_mode,
                &mut results,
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
            &old_lines_raw,
            &new_lines_raw,
            base_mode,
            &mut results,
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

    results
}

/// Group the pending changed lines into hunks, push them, and clear both buffers.
fn emit_pending_hunk(
    del_indices: &mut Vec<usize>,
    add_indices: &mut Vec<usize>,
    old_lines_raw: &[&str],
    new_lines_raw: &[&str],
    mode: WhitespaceMode,
    results: &mut Vec<DiffEntry>,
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
        results.push(DiffEntry::Hunk(hunk));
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

// ---------------------------------------------------------------------------
// Internal: candidate enumeration
// ---------------------------------------------------------------------------

/// Original hunks. Ranges of lines, 0 indexed half open
struct BaseHunk {
    old_range: Range<usize>,
    new_range: Range<usize>,
}

#[derive(Clone, Copy)]
struct CandidateBlock {
    old_start: usize,
    old_end: usize, // exclusive
    new_start: usize,
    new_end: usize, // exclusive
    /// Number of anchor pairs in the block (lines that scored
    /// `>= min_similarity` against their counterpart). For initial
    /// candidates this equals `old_end - old_start` and
    /// `new_end - new_start`. After merging, those spans can exceed
    /// `anchor_count` (extra unanchored lines on either side).
    anchor_count: usize,
    /// The anchor pairs whose line is representative. Candidates are ranked by
    /// them, so lines such as `}` do not make a candidate win.
    content_anchor_count: usize,
    /// Sum of per-line similarities across the representative anchor pairs.
    similarity_sum: f32,
}

/// Similarity at file positions `(i, j)`, using the pre-computed
/// token sets. Returns 0.0 if either position is not [`Tag::Changed`]
/// (the token entry is `None`).
fn similarity_at(
    tagged_old: &[TaggedLine],
    tagged_new: &[TaggedLine],
    tokens_old: &TokenIndex,
    tokens_new: &TokenIndex,
    i: usize,
    j: usize,
    min_similarity: f32,
) -> f32 {
    let (Some(toks_i), Some(toks_j)) = (tokens_old[i].as_ref(), tokens_new[j].as_ref()) else {
        return 0.0;
    };
    line_similarity(
        tagged_old[i].move_content,
        tagged_new[j].move_content,
        toks_i,
        toks_j,
        min_similarity,
    )
}

/// Extend a candidate block forward as long as both sides remain
/// `Tag::Changed` and each pair scores at least `config.min_similarity`.
/// Returns `None` if the block has no representative line (every line has
/// fewer alphanumeric characters than `min_alphanumeric`).
fn compute_candidate_block(
    tagged_old: &[TaggedLine],
    tagged_new: &[TaggedLine],
    tokens_old: &TokenIndex,
    tokens_new: &TokenIndex,
    old_start: usize,
    new_start: usize,
    config: &MoveConfig,
) -> Option<CandidateBlock> {
    let is_representative = |i: usize| {
        tagged_old[i]
            .move_content
            .chars()
            .filter(|c| c.is_alphanumeric())
            .count()
            >= config.min_alphanumeric
    };
    let mut len = 0;
    let mut content_anchor_count = 0;
    let mut similarity_sum: f32 = 0.0;
    loop {
        let i = old_start + len;
        let j = new_start + len;
        if i >= tagged_old.len() || j >= tagged_new.len() {
            break;
        }
        if tagged_old[i].tag != Tag::Changed || tagged_new[j].tag != Tag::Changed {
            break;
        }
        let sim = similarity_at(
            tagged_old,
            tagged_new,
            tokens_old,
            tokens_new,
            i,
            j,
            config.min_similarity,
        );
        if sim < config.min_similarity {
            break;
        }
        if is_representative(i) {
            content_anchor_count += 1;
            similarity_sum += sim;
        }
        len += 1;
    }
    if content_anchor_count == 0 {
        return None;
    }
    Some(CandidateBlock {
        old_start,
        old_end: old_start + len,
        new_start,
        new_end: new_start + len,
        anchor_count: len,
        content_anchor_count,
        similarity_sum,
    })
}

impl CandidateBlock {
    fn average_similarity(&self) -> f32 {
        self.similarity_sum / self.content_anchor_count as f32
    }
}

/// Whether two candidates share a line on either side.
fn overlaps(a: &CandidateBlock, b: &CandidateBlock) -> bool {
    (a.old_start < b.old_end && b.old_start < a.old_end)
        || (a.new_start < b.new_end && b.new_start < a.new_end)
}

/// Whether every line of `candidate` is still [`Tag::Changed`] and not held.
fn is_free(
    candidate: &CandidateBlock,
    tagged_old: &[TaggedLine],
    tagged_new: &[TaggedLine],
    held_old: &[bool],
    held_new: &[bool],
) -> bool {
    (candidate.old_start..candidate.old_end)
        .all(|i| tagged_old[i].tag == Tag::Changed && !held_old[i])
        && (candidate.new_start..candidate.new_end)
            .all(|j| tagged_new[j].tag == Tag::Changed && !held_new[j])
}

/// Check whether a move candidate has both side coming from the same hunk
fn within_single_base_hunk(candidate: &CandidateBlock, hunks: &[BaseHunk]) -> bool {
    hunks.iter().any(|h| {
        h.old_range.start <= candidate.old_start
            && candidate.old_end <= h.old_range.end
            && h.new_range.start <= candidate.new_start
            && candidate.new_end <= h.new_range.end
    })
}

/// Whether two candidates can be merged into one. Conditions: forward
/// order on both sides, no overlap, in-between lines on both sides are
/// only `Tag::Changed` (no `Unchanged` or already-claimed `Moved`),
/// and the merged anchor density reaches `min_block_anchor_ratio`.
fn can_merge(
    a: &CandidateBlock,
    b: &CandidateBlock,
    tagged_old: &[TaggedLine],
    tagged_new: &[TaggedLine],
    config: &MoveConfig,
) -> bool {
    if a.old_end > b.old_start || a.new_end > b.new_start {
        return false;
    }
    if !(a.old_end..b.old_start).all(|i| tagged_old[i].tag == Tag::Changed) {
        return false;
    }
    if !(a.new_end..b.new_start).all(|j| tagged_new[j].tag == Tag::Changed) {
        return false;
    }
    let merged_anchors = a.anchor_count + b.anchor_count;
    let merged_old_span = b.old_end - a.old_start;
    let merged_new_span = b.new_end - a.new_start;
    let ratio = (2.0 * merged_anchors as f32) / (merged_old_span + merged_new_span) as f32;
    ratio >= config.min_block_anchor_ratio
}

/// Try to merge `a` and `b` in whichever direction respects forward
/// order on both sides. Returns the merged block if either direction
/// is legal under `can_merge`; otherwise `None`. The two candidates
/// don't have to be adjacent in any sort order.
fn try_merge_either(
    a: &CandidateBlock,
    b: &CandidateBlock,
    tagged_old: &[TaggedLine],
    tagged_new: &[TaggedLine],
    config: &MoveConfig,
) -> Option<CandidateBlock> {
    if can_merge(a, b, tagged_old, tagged_new, config) {
        return Some(merge_block_pair(*a, *b));
    }
    if can_merge(b, a, tagged_old, tagged_new, config) {
        return Some(merge_block_pair(*b, *a));
    }
    None
}

fn merge_block_pair(a: CandidateBlock, b: CandidateBlock) -> CandidateBlock {
    CandidateBlock {
        old_start: a.old_start,
        old_end: b.old_end,
        new_start: a.new_start,
        new_end: b.new_end,
        anchor_count: a.anchor_count + b.anchor_count,
        content_anchor_count: a.content_anchor_count + b.content_anchor_count,
        similarity_sum: a.similarity_sum + b.similarity_sum,
    }
}

/// Cluster candidates into larger blocks via non-adjacent merging.
/// Higher-quality candidates lead each cluster; the leader iteratively
/// absorbs any non-overlapping candidate it can merge with (in either
/// direction). A candidate that overlaps the leader and so can never
/// merge with it stays unabsorbed and will start (or join) its own
/// cluster later. The pass runs until no more growth happens for the
/// current leader.
fn merge_candidates(
    candidates: Vec<CandidateBlock>,
    tagged_old: &[TaggedLine],
    tagged_new: &[TaggedLine],
    config: &MoveConfig,
) -> Vec<CandidateBlock> {
    let mut sorted = candidates;
    sorted.sort_by(|a, b| {
        b.content_anchor_count
            .cmp(&a.content_anchor_count)
            .then_with(|| {
                b.similarity_sum
                    .partial_cmp(&a.similarity_sum)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let mut absorbed = vec![false; sorted.len()];
    let mut output = Vec::new();

    for i in 0..sorted.len() {
        if absorbed[i] {
            continue;
        }
        absorbed[i] = true;
        let mut current = sorted[i];

        loop {
            let mut grew = false;
            for j in 0..sorted.len() {
                if absorbed[j] {
                    continue;
                }
                if let Some(merged) =
                    try_merge_either(&current, &sorted[j], tagged_old, tagged_new, config)
                {
                    current = merged;
                    absorbed[j] = true;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }

        output.push(current);
    }

    output
}

/// Build the list of candidate move blocks by checking every
/// `Tag::Changed` pair on each side. Only genuine block starts are
/// emitted: pairs whose immediate predecessor on both sides also
/// scores at least `min_similarity` are skipped, since they would
/// produce shorter suffixes of a candidate already found.
fn enumerate_candidate_blocks<'a>(
    tagged_old: &[TaggedLine<'a>],
    tagged_new: &[TaggedLine<'a>],
    config: &MoveConfig,
) -> Vec<CandidateBlock> {
    let tokens_old = precompute_tokens(tagged_old);
    let tokens_new = precompute_tokens(tagged_new);

    let mut candidates = Vec::new();
    for i in 0..tagged_old.len() {
        if tagged_old[i].tag != Tag::Changed {
            continue;
        }
        for j in 0..tagged_new.len() {
            if tagged_new[j].tag != Tag::Changed {
                continue;
            }
            let sim = similarity_at(
                tagged_old,
                tagged_new,
                &tokens_old,
                &tokens_new,
                i,
                j,
                config.min_similarity,
            );
            if sim < config.min_similarity {
                continue;
            }
            let is_interior = i > 0
                && j > 0
                && tagged_old[i - 1].tag == Tag::Changed
                && tagged_new[j - 1].tag == Tag::Changed
                && similarity_at(
                    tagged_old,
                    tagged_new,
                    &tokens_old,
                    &tokens_new,
                    i - 1,
                    j - 1,
                    config.min_similarity,
                ) >= config.min_similarity;
            if is_interior {
                continue;
            }
            if let Some(c) = compute_candidate_block(
                tagged_old,
                tagged_new,
                &tokens_old,
                &tokens_new,
                i,
                j,
                config,
            ) {
                candidates.push(c);
            }
        }
    }
    candidates
}

#[cfg(test)]
mod tests;
