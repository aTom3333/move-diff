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

/// A line that the base diff classified as deleted or added, tagged
/// with its 0-based position in the source file. `content` is the
/// move-mode-normalised form (a slice of the original input).
#[derive(Clone, Copy, Debug)]
struct IndexedLine<'a> {
    file_idx: usize,
    content: &'a str,
}

/// Slider direction. A hunk can shift down (its first entry leaves, a
/// new entry appears just below) or up (its last entry leaves, a new
/// entry appears just above), provided the boundary line has the same
/// content as the line it's trading with.
#[derive(Clone, Copy)]
enum SlideDir {
    Down,
    Up,
}

/// A half-open range `[start, end)` of positions in `subject` covered by
/// one slider hunk -- a maximal run with consecutive file indices.
#[derive(Clone, Copy)]
struct Hunk {
    start: usize,
    end: usize,
}

impl Hunk {
    fn len(&self) -> usize {
        self.end - self.start
    }
}

/// A legal slide on a hunk. Produced by [`propose_slide`] (pure), then
/// scored by [`metric_after_slide`] and (if it improves the metric)
/// committed by [`apply_slide`].
#[derive(Clone, Copy)]
struct SlideOp<'a> {
    hunk: Hunk,
    direction: SlideDir,
    /// The line being traded in: replaces the boundary entry that the
    /// slide moves out of the hunk.
    new_entry: IndexedLine<'a>,
}

/// Longest run of consecutive content-equal lines that, on the `other`
/// side, also have consecutive file indices. This is the metric a slide
/// is judged by: it directly reflects the longest move candidate that
/// move detection would find on this hunk's slice.
///
/// **Invariant:** `subject` must be a single hunk -- a slice whose file
/// indices already increment by 1. Callers pass `&full_subject[hunk.start..hunk.end]`.
/// Because of that, the subject-side file-idx consecutiveness check is
/// implicit and only the `other` side needs the explicit check (its
/// slice spans multiple hunks, separated by gaps).
///
/// `other_by_content` is a precomputed index from content -> positions in
/// `other`. It lets us skip every `j` whose content can't match
/// `subject[i]` -- a huge speedup when most lines are unique (typical for
/// source code).
fn longest_consecutive_match(
    subject: &[IndexedLine],
    other: &[IndexedLine],
    other_by_content: &HashMap<&str, Vec<usize>>,
) -> usize {
    longest_consecutive_match_with(subject.len(), |i| subject[i], other, other_by_content)
}

/// Variant of [`longest_consecutive_match`] that reads the subject hunk
/// through a closure. Lets the caller score a hypothetical hunk (e.g.
/// the post-slide state) without materialising it -- the closure can
/// substitute the swapped-in entry at the freed slot.
fn longest_consecutive_match_with<'a>(
    subject_len: usize,
    subject_at: impl Fn(usize) -> IndexedLine<'a>,
    other: &[IndexedLine<'a>],
    other_by_content: &HashMap<&str, Vec<usize>>,
) -> usize {
    let mut best = 0;
    for i in 0..subject_len {
        let Some(candidates) = other_by_content.get(subject_at(i).content) else {
            continue;
        };
        for &j in candidates {
            let mut k = 0;
            while i + k < subject_len
                && j + k < other.len()
                && subject_at(i + k).content == other[j + k].content
                && (k == 0 || other[j + k].file_idx == other[j + k - 1].file_idx + 1)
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

/// Pure: examine the boundary of `subject[hunk.start..hunk.end]` in
/// `direction` and return the slide that would happen there if the
/// slider condition (boundary content matches the line being traded in)
/// holds. Reads only; does not consult `other`. Only checks *legality*;
/// whether the slide is *beneficial* is decided elsewhere by comparing
/// [`metric_after_slide`] against the current baseline.
fn propose_slide<'a>(
    subject: &[IndexedLine<'a>],
    hunk: Hunk,
    direction: SlideDir,
    source_lines: &'a [&'a str],
    mode: WhitespaceMode,
) -> Option<SlideOp<'a>> {
    let hunk_slice = &subject[hunk.start..hunk.end];
    let first_fi = hunk_slice.first().unwrap().file_idx;
    let last_fi = hunk_slice.last().unwrap().file_idx;

    let (boundary_content, target_fi) = match direction {
        SlideDir::Down => {
            let target = last_fi
                .checked_add(1)
                .filter(|fi| *fi < source_lines.len())?;
            (hunk_slice.first().unwrap().content, target)
        }
        SlideDir::Up => {
            let target = first_fi.checked_sub(1)?;
            (hunk_slice.last().unwrap().content, target)
        }
    };

    let target_content = normalise_line(source_lines[target_fi], mode);
    if boundary_content != target_content {
        return None;
    }

    Some(SlideOp {
        hunk,
        direction,
        new_entry: IndexedLine {
            file_idx: target_fi,
            content: target_content,
        },
    })
}

/// Pure: score the hunk's slice as it *would* look if `op` were applied.
/// Substitutes the swapped-in entry at the freed slot via a closure --
/// no allocation, no mutation of `subject`.
fn metric_after_slide(
    subject: &[IndexedLine],
    op: &SlideOp,
    other: &[IndexedLine],
    other_by_content: &HashMap<&str, Vec<usize>>,
) -> usize {
    let hunk_len = op.hunk.len();
    let hunk_start = op.hunk.start;
    longest_consecutive_match_with(
        hunk_len,
        |i| match op.direction {
            // Slide-down: trial[hunk] = subject[start+1..end] ++ [new_entry].
            SlideDir::Down => {
                if i + 1 == hunk_len {
                    op.new_entry
                } else {
                    subject[hunk_start + i + 1]
                }
            }
            // Slide-up:   trial[hunk] = [new_entry] ++ subject[start..end-1].
            SlideDir::Up => {
                if i == 0 {
                    op.new_entry
                } else {
                    subject[hunk_start + i - 1]
                }
            }
        },
        other,
        other_by_content,
    )
}

/// Apply `op` in place. Shifts the entries inside the hunk by one slot
/// (`copy_within`) and overwrites the freed slot with `new_entry`.
/// Touches no entry outside the hunk; the length of `subject` is
/// unchanged.
fn apply_slide<'a>(subject: &mut [IndexedLine<'a>], op: &SlideOp<'a>) {
    let Hunk { start, end } = op.hunk;
    match op.direction {
        SlideDir::Down => {
            subject.copy_within(start + 1..end, start);
            subject[end - 1] = op.new_entry;
        }
        SlideDir::Up => {
            subject.copy_within(start..end - 1, start + 1);
            subject[start] = op.new_entry;
        }
    }
}

/// Iterator over the maximal runs of consecutive file indices in
/// `subject`. Each yielded `Hunk` covers one such run, in left-to-right
/// order.
fn hunk_ranges<'a>(subject: &'a [IndexedLine<'a>]) -> impl Iterator<Item = Hunk> + 'a {
    let mut start = 0;
    std::iter::from_fn(move || {
        if start >= subject.len() {
            return None;
        }
        let mut end = start + 1;
        while end < subject.len() && subject[end - 1].file_idx + 1 == subject[end].file_idx {
            end += 1;
        }
        let hunk = Hunk { start, end };
        start = end;
        Some(hunk)
    })
}

/// Visit every hunk and apply its best beneficial slides. Returns
/// `true` if any slide was applied across the pass.
///
/// Safety of mid-iteration mutation: a slide shifts entries strictly
/// inside the hunk's `[start, end)` vec range and writes one new entry
/// in the freed slot. Length is unchanged, and any vec position outside
/// that range still refers to the same entry it did before. So hunks
/// collected up-front keep pointing at the right entries even after we
/// mutate `subject` for an earlier hunk.
///
/// Two hunks may merge in the file-index sense after a slide (if A's
/// new last_fi becomes contiguous with B's first_fi). The current pass
/// keeps treating them as separate; the merge surfaces on the next
/// outer pass when the hunk walk is redone. That's a missed opportunity
/// within the current pass, not a correctness bug.
fn try_apply_slides_pass<'a>(
    subject: &mut [IndexedLine<'a>],
    other: &[IndexedLine<'a>],
    other_by_content: &HashMap<&str, Vec<usize>>,
    source_lines: &'a [&'a str],
    mode: WhitespaceMode,
) -> bool {
    // Collect first so the immutable borrow on `subject` from
    // `hunk_ranges` is released before we start mutating.
    let hunks: Vec<Hunk> = hunk_ranges(subject).collect();
    let mut any_applied = false;
    for hunk in hunks {
        if saturate_hunk(subject, hunk, other, other_by_content, source_lines, mode) {
            any_applied = true;
        }
    }
    any_applied
}

/// Saturate one hunk: from the current state, take as many beneficial
/// slides as possible in each direction (saturating one direction
/// before switching to the other). Returns `true` if any slide strictly
/// improved the per-hunk metric.
///
/// Multi-line slide chains saturate within their own direction before
/// we switch. The strict-improvement guard (metric bounded by
/// `min(hunk_len, other_len)`) guarantees the inner `while let`
/// terminates. `current > baseline` is equivalent to "at least one
/// slide was applied" because every applied slide strictly increases
/// the metric.
fn saturate_hunk<'a>(
    subject: &mut [IndexedLine<'a>],
    hunk: Hunk,
    other: &[IndexedLine<'a>],
    other_by_content: &HashMap<&str, Vec<usize>>,
    source_lines: &'a [&'a str],
    mode: WhitespaceMode,
) -> bool {
    let baseline =
        longest_consecutive_match(&subject[hunk.start..hunk.end], other, other_by_content);
    let mut current = baseline;

    for direction in [SlideDir::Down, SlideDir::Up] {
        while let Some(op) = propose_slide(subject, hunk, direction, source_lines, mode) {
            let trial = metric_after_slide(subject, &op, other, other_by_content);
            if trial <= current {
                break;
            }
            apply_slide(subject, &op);
            current = trial;
        }
    }

    current > baseline
}

/// Slider redistribution: shift hunk boundaries to improve per-hunk
/// alignment with `other`. The metric is /per hunk/ -- comparing the
/// longest aligned run between this hunk's slice and `other`, before
/// vs after the slide -- so smaller hunks aren't starved by a much
/// larger move elsewhere in the file. A slide is applied only when it
/// strictly improves that metric, which also kills oscillation: a
/// `}`-boundary hunk can usually slide in either direction, and without
/// the strict guard the algorithm would loop applying then reversing
/// one of those slides.
fn apply_sliders<'a>(
    subject: &mut [IndexedLine<'a>],
    other: &[IndexedLine<'a>],
    source_lines: &'a [&'a str],
    mode: WhitespaceMode,
) {
    // Build the content index of `other` once; reused for every
    // slide-attempt's metric check.
    let mut other_by_content: HashMap<&str, Vec<usize>> = HashMap::new();
    for (idx, entry) in other.iter().enumerate() {
        other_by_content.entry(entry.content).or_default().push(idx);
    }

    // Each pass visits every hunk and fully slides it until no further
    // slide improves the per-hunk metric (multi-line slide chains are
    // handled by the inner loop in `try_apply_slides_pass`). The outer
    // cap exists only because slides on one hunk can occasionally merge
    // it with an adjacent hunk in the file-index sense, which exposes
    // the merged hunk for further sliding on the NEXT pass when the
    // hunk walk is redone. In practice this triggers a single
    // additional pass at most; the cap is defensive.
    const MAX_SLIDER_PASSES: usize = 8;
    for _ in 0..MAX_SLIDER_PASSES {
        if !try_apply_slides_pass(subject, other, &other_by_content, source_lines, mode) {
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

    // Move-detection normalisation: flat vectors of deleted / added lines
    // tagged with line index and normalised content. Move detection
    // normalises at least as leniently as the base diff.
    let move_mode = config.effective_move_whitespace();

    let mut deleted: Vec<IndexedLine> = old_lines_raw
        .iter()
        .enumerate()
        .filter(|(idx, _)| diff.is_removed(*idx as u32))
        .map(|(idx, line)| IndexedLine {
            file_idx: idx,
            content: normalise_line(line, move_mode),
        })
        .collect();

    let mut added: Vec<IndexedLine> = new_lines_raw
        .iter()
        .enumerate()
        .filter(|(idx, _)| diff.is_added(*idx as u32))
        .map(|(idx, line)| IndexedLine {
            file_idx: idx,
            content: normalise_line(line, move_mode),
        })
        .collect();

    // Slider redistribution. Where imara left a slidable
    // boundary -- the first line of a hunk shares content with the line
    // just below the hunk, or the last line shares content with the line
    // just above -- shift the hunk by one if that brings its boundary
    // content to a file position where the OTHER side has a matching
    // entry.  This redistributes which specific file lines imara
    // classified as delete/add (the total content set is preserved) and
    // can let move detection align a `}`, blank line, or separator
    // comment with its counterpart on the other side.
    apply_sliders(&mut added, &deleted, new_lines_raw.as_slice(), move_mode);
    apply_sliders(&mut deleted, &added, old_lines_raw.as_slice(), move_mode);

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
