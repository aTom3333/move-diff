//! Word-level diff of a block of changed lines, and the line groups it implies.
//! The block is diffed as one text of word and newline tokens, and the matched tokens decide which
//! old lines go with which new lines (the IntelliJ approach, see `ByWordRt.kt` and `LineFragmentSplitter.kt` in
//! <https://github.com/JetBrains/intellij-community/tree/master/platform/util/diff/src/com/intellij/diff/comparison>).

use std::iter::once;
use std::ops::Range;

use imara_diff::{Algorithm, Diff, Hunk, InternedInput};

use crate::{LineHunk, LineRange, WhitespaceMode, WordHunk};

/// Share of their words the two sides of a group must have in common to be
/// paired line by line when their line counts differ.
const MIN_SHARED_WORDS: f64 = 0.3;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Punctuation,
    Newline,
}

#[derive(Clone)]
struct Token {
    kind: Kind,
    range: Range<usize>,
    line: usize,
}

/// Split `text` into word runs, single punctuation characters and newlines.
/// Other whitespace separates tokens without being one.
fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut line = 0;
    let mut word_start = None;
    for (offset, c) in text.char_indices() {
        let is_punctuation = c.is_ascii_punctuation() && c != '_';
        if !c.is_whitespace() && !is_punctuation {
            word_start.get_or_insert(offset);
            continue;
        }
        if let Some(start) = word_start.take() {
            tokens.push(Token {
                kind: Kind::Word,
                range: start..offset,
                line,
            });
        }
        let kind = match c {
            '\n' => Kind::Newline,
            _ if is_punctuation => Kind::Punctuation,
            _ => continue,
        };
        tokens.push(Token {
            kind,
            range: offset..offset + c.len_utf8(),
            line,
        });
        if c == '\n' {
            line += 1;
        }
    }
    if let Some(start) = word_start {
        tokens.push(Token {
            kind: Kind::Word,
            range: start..text.len(),
            line,
        });
    }
    tokens
}

/// Index pairs of the tokens a Myers diff leaves unchanged, in order.
fn matching_pairs<'a>(
    old: impl Iterator<Item = &'a str>,
    new: impl Iterator<Item = &'a str>,
) -> Vec<(usize, usize)> {
    let mut input = InternedInput::default();
    input.update_before(old);
    input.update_after(new);
    let diff = Diff::compute(Algorithm::Myers, &input);
    let old_len = input.before.len() as u32;
    let new_len = input.after.len() as u32;
    let end = Hunk {
        before: old_len..old_len,
        after: new_len..new_len,
    };

    let mut pairs = Vec::new();
    let mut unchanged_start = (0, 0);
    for hunk in diff.hunks().chain(once(end)) {
        let old_unchanged = unchanged_start.0..hunk.before.start;
        let new_unchanged = unchanged_start.1..hunk.after.start;
        pairs.extend(
            old_unchanged
                .zip(new_unchanged)
                .map(|(i, j)| (i as usize, j as usize)),
        );
        unchanged_start = (hunk.before.end, hunk.after.end);
    }
    pairs
}

/// Largest `old.len() * new.len()` for which matches are placed exactly; above it a
/// plain Myers diff places them.
const MAX_PLACED_CELLS: usize = 4096;

/// Longest common subsequence of `old` and `new`, with each match placed as early as it can go.
fn earliest_matching_pairs(old: &[&str], new: &[&str]) -> Vec<(usize, usize)> {
    if old.len() * new.len() > MAX_PLACED_CELLS {
        return matching_pairs(old.iter().copied(), new.iter().copied());
    }
    // `suffix[i * width + j]` is the length of the longest common subsequence of `old[i..]` and `new[j..]`.
    let width = new.len() + 1;
    let mut suffix = vec![0u16; (old.len() + 1) * width];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            suffix[i * width + j] = if old[i] == new[j] {
                suffix[(i + 1) * width + j + 1] + 1
            } else {
                suffix[(i + 1) * width + j].max(suffix[i * width + j + 1])
            };
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if suffix[(i + 1) * width + j] == suffix[i * width + j] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

/// Longest common subsequence of `old` and `new`, with each match placed as late as it can go.
fn latest_matching_pairs(old: &[&str], new: &[&str]) -> Vec<(usize, usize)> {
    let old_reversed: Vec<&str> = old.iter().rev().copied().collect();
    let new_reversed: Vec<&str> = new.iter().rev().copied().collect();
    let mut pairs: Vec<(usize, usize)> = earliest_matching_pairs(&old_reversed, &new_reversed)
        .into_iter()
        .map(|(i, j)| (old.len() - 1 - i, new.len() - 1 - j))
        .collect();
    pairs.reverse();
    pairs
}

/// One side of a block of changed lines, joined with `\n` and tokenized once.
struct Block {
    text: String,
    tokens: Vec<Token>,
    /// Byte offset of each line in `text`, then one past the end of `text`.
    line_starts: Vec<usize>,
    /// Index of the first token of each line, then the number of tokens.
    first_tokens: Vec<usize>,
    lines_with_words: Vec<bool>,
    /// The lines with their whitespace removed, back to back.
    squashed: String,
    squashed_starts: Vec<usize>,
}

impl Block {
    fn new(lines: &[String]) -> Self {
        let text = lines.join("\n");
        let tokens = tokenize(&text);
        let line_starts = once(0)
            .chain(lines.iter().scan(0, |end, line| {
                *end += line.len() + 1;
                Some(*end)
            }))
            .collect();
        let first_tokens = (0..=lines.len())
            .map(|line| tokens.partition_point(|t| t.line < line))
            .collect();
        let mut lines_with_words = vec![false; lines.len()];
        for token in tokens.iter().filter(|t| t.kind == Kind::Word) {
            lines_with_words[token.line] = true;
        }
        let mut squashed = String::new();
        let mut squashed_starts = vec![0];
        for line in lines {
            squashed.extend(line.chars().filter(|c| !c.is_whitespace()));
            squashed_starts.push(squashed.len());
        }
        Self {
            text,
            tokens,
            line_starts,
            first_tokens,
            lines_with_words,
            squashed,
            squashed_starts,
        }
    }

    /// Length of `lines` joined with `\n`, counting a `\n` after the last one.
    fn joined_length(&self, lines: &Range<usize>) -> usize {
        self.line_starts[lines.end] - self.line_starts[lines.start]
    }

    fn has_words(&self, lines: &Range<usize>) -> bool {
        self.lines_with_words[lines.clone()].iter().any(|&w| w)
    }

    fn squashed_of(&self, lines: &Range<usize>) -> &[u8] {
        &self.squashed.as_bytes()
            [self.squashed_starts[lines.start]..self.squashed_starts[lines.end]]
    }

    /// The text and word and punctuation tokens of the non-empty run `lines`.
    fn view(&self, lines: &Range<usize>) -> View<'_> {
        let start = self.line_starts[lines.start];
        let end = self.line_starts[lines.end] - 1;
        let tokens = self.tokens[self.first_tokens[lines.start]..self.first_tokens[lines.end]]
            .iter()
            .filter(|t| t.kind != Kind::Newline)
            .map(|t| Token {
                range: t.range.start - start..t.range.end - start,
                ..t.clone()
            })
            .collect();
        View {
            text: &self.text[start..end],
            tokens,
        }
    }
}

/// A run of lines of one side, joined with `\n`, with its word and punctuation tokens.
struct View<'a> {
    text: &'a str,
    tokens: Vec<Token>,
}

impl View<'_> {
    fn token_text(&self, index: usize) -> &str {
        &self.text[self.tokens[index].range.clone()]
    }
}

/// A run of old lines and a run of new lines that belong together.
struct Group {
    old: Range<usize>,
    new: Range<usize>,
    has_equal_words: bool,
    has_words: bool,
    /// Bytes the two sides share at the start once whitespace is removed, and
    /// whether they differ before the shorter one ends.
    compared: usize,
    diverged: bool,
}

impl Group {
    fn new(
        old: Range<usize>,
        new: Range<usize>,
        has_equal_words: bool,
        old_block: &Block,
        new_block: &Block,
    ) -> Self {
        let mut group = Self {
            has_words: old_block.has_words(&old) || new_block.has_words(&new),
            old,
            new,
            has_equal_words,
            compared: 0,
            diverged: false,
        };
        group.compare(old_block, new_block);
        group
    }

    fn extend(&mut self, next: Group, old_block: &Block, new_block: &Block) {
        self.old.end = next.old.end;
        self.new.end = next.new.end;
        self.has_equal_words |= next.has_equal_words;
        self.has_words |= next.has_words;
        self.compare(old_block, new_block);
    }

    /// Carry the whitespace-free comparison on to the current ends of the group.
    fn compare(&mut self, old_block: &Block, new_block: &Block) {
        if self.diverged {
            return;
        }
        let old = old_block.squashed_of(&self.old);
        let new = new_block.squashed_of(&self.new);
        let end = old.len().min(new.len());
        self.compared += old[self.compared..end]
            .iter()
            .zip(&new[self.compared..end])
            .take_while(|(a, b)| a == b)
            .count();
        self.diverged = self.compared < end;
    }

    fn is_equal_ignoring_whitespace(&self, old_block: &Block, new_block: &Block) -> bool {
        !self.diverged
            && old_block.squashed_of(&self.old).len() == new_block.squashed_of(&self.new).len()
    }
}

/// Split a block of changed lines into groups whose two sides belong together,
/// each with its word diff, positioned from `old_base` and `new_base`.
pub(crate) fn grouped_hunks(
    old: &[String],
    new: &[String],
    old_base: usize,
    new_base: usize,
    mode: WhitespaceMode,
) -> Vec<LineHunk> {
    let old_block = Block::new(old);
    let new_block = Block::new(new);
    let groups = if old.is_empty() || new.is_empty() {
        vec![Group::new(
            0..old.len(),
            0..new.len(),
            false,
            &old_block,
            &new_block,
        )]
    } else {
        split_into_groups(&old_block, &new_block)
    };

    let mut hunks: Vec<LineHunk> = Vec::new();
    // Joined lengths of the contents of the last hunk, each line with its `\n`.
    let mut last_lengths = (0, 0);
    for group in groups {
        for (old_lines, new_lines, word_hunks) in diff_group(group, &old_block, &new_block, mode) {
            let lengths = (
                old_block.joined_length(&old_lines),
                new_block.joined_length(&new_lines),
            );
            match hunks.last_mut() {
                Some(previous) if have_same_shape(previous, &old_lines, &new_lines) => {
                    previous
                        .inner_word_diff
                        .extend(word_hunks.into_iter().map(|w| WordHunk {
                            old_range: w.old_range.start + last_lengths.0
                                ..w.old_range.end + last_lengths.0,
                            new_range: w.new_range.start + last_lengths.1
                                ..w.new_range.end + last_lengths.1,
                        }));
                    previous.old_range.end = old_base + old_lines.end;
                    previous.new_range.end = new_base + new_lines.end;
                    previous.old_content.extend_from_slice(&old[old_lines]);
                    previous.new_content.extend_from_slice(&new[new_lines]);
                    last_lengths = (last_lengths.0 + lengths.0, last_lengths.1 + lengths.1);
                }
                _ => {
                    hunks.push(LineHunk {
                        old_range: LineRange::new(
                            old_base + old_lines.start,
                            old_base + old_lines.end,
                        ),
                        new_range: LineRange::new(
                            new_base + new_lines.start,
                            new_base + new_lines.end,
                        ),
                        old_content: old[old_lines].to_vec(),
                        new_content: new[new_lines].to_vec(),
                        inner_word_diff: word_hunks,
                    });
                    last_lengths = lengths;
                }
            }
        }
    }
    hunks
}

/// Whether `hunk` and the lines that follow it are both deletions, both additions,
/// or both modifications with as many lines on each side, so their rows line up as one hunk.
fn have_same_shape(hunk: &LineHunk, old: &Range<usize>, new: &Range<usize>) -> bool {
    let (hunk_old, hunk_new) = (hunk.old_content.len(), hunk.new_content.len());
    (hunk_new == 0 && new.is_empty())
        || (hunk_old == 0 && old.is_empty())
        || (hunk_old > 0 && hunk_old == hunk_new && !old.is_empty() && old.len() == new.len())
}

fn split_into_groups(old: &Block, new: &Block) -> Vec<Group> {
    // Each word or newline token, with whether it is the first one of its line.
    let words_and_newlines = |block: &Block| -> Vec<(Token, bool)> {
        block
            .tokens
            .iter()
            .filter(|t| t.kind != Kind::Punctuation)
            .scan(true, |starts_line, token| {
                let first_in_line = *starts_line;
                *starts_line = token.kind == Kind::Newline;
                Some((token.clone(), first_in_line))
            })
            .collect()
    };
    let old_tokens = words_and_newlines(old);
    let new_tokens = words_and_newlines(new);
    let pairs = matching_pairs(
        old_tokens.iter().map(|(t, _)| &old.text[t.range.clone()]),
        new_tokens.iter().map(|(t, _)| &new.text[t.range.clone()]),
    );

    // Cut the block wherever a newline matches a newline, or wherever both
    // sides start a line with the same matched word.
    let mut cuts = Vec::new();
    let mut has_equal_words = false;
    for (i, j) in pairs {
        let ((old_token, old_first), (new_token, new_first)) = (&old_tokens[i], &new_tokens[j]);
        if old_token.kind == Kind::Newline {
            cuts.push((old_token.line + 1, new_token.line + 1, has_equal_words));
            has_equal_words = false;
            continue;
        }
        if *old_first && *new_first {
            cuts.push((old_token.line, new_token.line, has_equal_words));
        }
        has_equal_words = true;
    }
    let old_len = old.lines_with_words.len();
    let new_len = new.lines_with_words.len();
    cuts.push((old_len, new_len, has_equal_words));

    let mut groups: Vec<Group> = Vec::new();
    let mut start = (0, 0);
    for (old_end, new_end, has_equal_words) in cuts {
        if old_end < start.0 || new_end < start.1 || (old_end, new_end) == start {
            continue;
        }
        let group = Group::new(
            start.0..old_end,
            start.1..new_end,
            has_equal_words,
            old,
            new,
        );
        start = (old_end, new_end);
        match groups.last_mut() {
            Some(previous) if should_merge(previous, &group, old, new) => {
                previous.extend(group, old, new)
            }
            _ => groups.push(group),
        }
    }
    groups
}

fn should_merge(first: &Group, second: &Group, old: &Block, new: &Block) -> bool {
    (!first.has_equal_words && !second.has_equal_words)
        || (first.is_equal_ignoring_whitespace(old, new)
            && second.is_equal_ignoring_whitespace(old, new))
        || !first.has_words
        || !second.has_words
}

/// The old lines, new lines and word hunks of the hunks `group` turns into.
type GroupPiece = (Range<usize>, Range<usize>, Vec<WordHunk>);

/// Word-diff `group`, after splitting off as plain deletions and additions the
/// lines at its edges that only one side has, or the whole group when its sides are unrelated.
fn diff_group(group: Group, old: &Block, new: &Block, mode: WhitespaceMode) -> Vec<GroupPiece> {
    if group.old.is_empty() || group.new.is_empty() {
        return vec![(group.old, group.new, Vec::new())];
    }
    let old_view = old.view(&group.old);
    let new_view = new.view(&group.new);
    let anchors = anchors(&old_view, &new_view);

    // Lines before the first and after the last unchanged token are peeled
    // off when only one side has such lines; when both have some, they stay
    // and pair with each other.
    let edge = |before: usize, after: usize| {
        if before > 0 && after > 0 {
            (0, 0)
        } else {
            (before, after)
        }
    };
    let (old_leading, new_leading) = match anchors.first() {
        Some(&(i, j)) => edge(
            old_view.tokens[i].line - group.old.start,
            new_view.tokens[j].line - group.new.start,
        ),
        None => (0, 0),
    };
    let (old_trailing, new_trailing) = match anchors.last() {
        Some(&(i, j)) => edge(
            group.old.end - 1 - old_view.tokens[i].line,
            group.new.end - 1 - new_view.tokens[j].line,
        ),
        None => (0, 0),
    };
    let core_old = group.old.start + old_leading..group.old.end - old_trailing;
    let core_new = group.new.start + new_leading..group.new.end - new_trailing;

    let words_in = |view: &View| view.tokens.iter().filter(|t| t.kind == Kind::Word).count();
    let shared_words = anchors
        .iter()
        .filter(|&&(i, _)| old_view.tokens[i].kind == Kind::Word)
        .count();
    let total_words = words_in(&old_view) + words_in(&new_view);
    if group.old.len() != group.new.len()
        && ((2 * shared_words) as f64) < MIN_SHARED_WORDS * total_words as f64
    {
        return vec![
            (
                group.old.clone(),
                group.new.start..group.new.start,
                Vec::new(),
            ),
            (group.old.end..group.old.end, group.new, Vec::new()),
        ];
    }

    // The anchors all lie in the core, so they keep pointing at the same
    // tokens once the tokens of the peeled lines are dropped.
    let skipped = |view: &View, core: &Range<usize>| {
        view.tokens
            .iter()
            .take_while(|t| t.line < core.start)
            .count()
    };
    let old_skipped = skipped(&old_view, &core_old);
    let new_skipped = skipped(&new_view, &core_new);
    let core_anchors: Vec<(usize, usize)> = anchors
        .iter()
        .map(|&(i, j)| (i - old_skipped, j - new_skipped))
        .collect();
    let word_hunks = word_diff(
        &old.view(&core_old),
        &new.view(&core_new),
        &core_anchors,
        mode,
    );

    [
        (
            group.old.start..core_old.start,
            group.new.start..group.new.start,
            Vec::new(),
        ),
        (
            core_old.start..core_old.start,
            group.new.start..core_new.start,
            Vec::new(),
        ),
        (core_old.clone(), core_new.clone(), word_hunks),
        (
            core_old.end..group.old.end,
            core_new.end..core_new.end,
            Vec::new(),
        ),
        (
            group.old.end..group.old.end,
            core_new.end..group.new.end,
            Vec::new(),
        ),
    ]
    .into_iter()
    .filter(|(old, new, _)| !old.is_empty() || !new.is_empty())
    .collect()
}

/// Token index pairs that stay unchanged: the matched words, then the punctuation matched inside
/// each gap between them, placed as late as it can go before the first word and as early as it
/// can go elsewhere, so it stays on the line of its neighbouring word.
fn anchors(old: &View, new: &View) -> Vec<(usize, usize)> {
    let indices_of = |view: &View, kind: Kind, range: Range<usize>| -> Vec<usize> {
        view.tokens[range]
            .iter()
            .enumerate()
            .filter(|(_, t)| t.kind == kind)
            .map(|(index, _)| index)
            .collect()
    };
    let old_words = indices_of(old, Kind::Word, 0..old.tokens.len());
    let new_words = indices_of(new, Kind::Word, 0..new.tokens.len());
    let word_pairs = matching_pairs(
        old_words.iter().map(|&i| old.token_text(i)),
        new_words.iter().map(|&j| new.token_text(j)),
    )
    .into_iter()
    .map(|(a, b)| (old_words[a], new_words[b]));

    let mut anchors = Vec::new();
    let mut next = (0, 0);
    for (i, j) in word_pairs.chain(once((old.tokens.len(), new.tokens.len()))) {
        let old_punctuation: Vec<usize> = indices_of(old, Kind::Punctuation, next.0..i)
            .into_iter()
            .map(|k| next.0 + k)
            .collect();
        let new_punctuation: Vec<usize> = indices_of(new, Kind::Punctuation, next.1..j)
            .into_iter()
            .map(|k| next.1 + k)
            .collect();
        let old_texts: Vec<&str> = old_punctuation.iter().map(|&k| old.token_text(k)).collect();
        let new_texts: Vec<&str> = new_punctuation.iter().map(|&k| new.token_text(k)).collect();
        let before_first_word = next == (0, 0) && i < old.tokens.len();
        let punctuation_pairs = if before_first_word {
            latest_matching_pairs(&old_texts, &new_texts)
        } else {
            earliest_matching_pairs(&old_texts, &new_texts)
        };
        anchors.extend(
            punctuation_pairs
                .into_iter()
                .map(|(a, b)| (old_punctuation[a], new_punctuation[b])),
        );
        if i < old.tokens.len() {
            anchors.push((i, j));
        }
        next = (i + 1, j + 1);
    }
    anchors
}

/// A changed region of the two texts, as byte ranges.
struct Span {
    old: Range<usize>,
    new: Range<usize>,
    whitespace_only: bool,
}

/// The text between two anchors, or between an anchor and an end of the texts.
struct Gap {
    old: Range<usize>,
    new: Range<usize>,
    starts_text: bool,
    ends_text: bool,
}

/// Word hunks between the two sides of one group, given the token pairs that stay unchanged.
fn word_diff(
    old: &View,
    new: &View,
    anchors: &[(usize, usize)],
    mode: WhitespaceMode,
) -> Vec<WordHunk> {
    let anchor_ranges = anchors
        .iter()
        .map(|&(i, j)| (old.tokens[i].range.clone(), new.tokens[j].range.clone()));
    let mut spans = Vec::new();
    let mut gap_start = (0, 0);
    let mut starts_text = true;
    for anchor in anchor_ranges.map(Some).chain(once(None)) {
        let gap_end = anchor
            .as_ref()
            .map_or((old.text.len(), new.text.len()), |(o, n)| {
                (o.start, n.start)
            });
        let gap = Gap {
            old: gap_start.0..gap_end.0,
            new: gap_start.1..gap_end.1,
            starts_text,
            ends_text: anchor.is_none(),
        };
        spans.extend(gap_spans(old.text, new.text, gap, mode));
        starts_text = false;
        if let Some((old_range, new_range)) = anchor {
            gap_start = (old_range.end, new_range.end);
        }
    }

    absorb_short_equalities(spans, old.text, new.text)
        .into_iter()
        .flat_map(|span| split_at_newlines(span, old.text, new.text))
        .collect()
}

/// The change inside `gap`, trimmed of surrounding whitespace, plus the
/// whitespace changes around it.
fn gap_spans(old: &str, new: &str, gap: Gap, mode: WhitespaceMode) -> Vec<Span> {
    let old_trimmed = trim(old, gap.old.clone());
    let new_trimmed = trim(new, gap.new.clone());
    if old_trimmed.is_empty() && new_trimmed.is_empty() {
        return whitespace_spans(old, new, gap, true, mode);
    }
    let leading = Gap {
        old: gap.old.start..old_trimmed.start,
        new: gap.new.start..new_trimmed.start,
        starts_text: gap.starts_text,
        ends_text: false,
    };
    let trailing = Gap {
        old: old_trimmed.end..gap.old.end,
        new: new_trimmed.end..gap.new.end,
        starts_text: false,
        ends_text: gap.ends_text,
    };
    let mut spans = whitespace_spans(old, new, leading, false, mode);
    spans.push(Span {
        old: old_trimmed,
        new: new_trimmed,
        whitespace_only: false,
    });
    spans.extend(whitespace_spans(old, new, trailing, false, mode));
    spans
}

/// The differing pieces of two whitespace-only ranges, compared piece by piece
/// between line breaks, and only when both sides break the line the same number of times.
/// A piece inside a line counts only with `inside_lines`, and a piece at a line edge only when `mode` keeps it.
fn whitespace_spans(
    old: &str,
    new: &str,
    gap: Gap,
    inside_lines: bool,
    mode: WhitespaceMode,
) -> Vec<Span> {
    let pieces = |text: &str, range: Range<usize>| -> Vec<Range<usize>> {
        let mut start = range.start;
        text[range]
            .split('\n')
            .map(|piece| {
                let piece_range = start..start + piece.len();
                start = piece_range.end + 1;
                piece_range
            })
            .collect()
    };
    let old_pieces = pieces(old, gap.old);
    let new_pieces = pieces(new, gap.new);
    let at_line_edge = old_pieces.len() > 1 || gap.starts_text || gap.ends_text;
    let kept = if at_line_edge {
        mode < WhitespaceMode::IgnoreSurrounding
    } else {
        inside_lines
    };
    if !kept || old_pieces.len() != new_pieces.len() {
        return Vec::new();
    }
    let differ = |old_piece: &str, new_piece: &str| match mode {
        WhitespaceMode::Exact => old_piece != new_piece,
        _ => !old_piece
            .chars()
            .filter(|&c| c != '\r')
            .eq(new_piece.chars().filter(|&c| c != '\r')),
    };
    old_pieces
        .into_iter()
        .zip(new_pieces)
        .filter(|(o, n)| differ(&old[o.clone()], &new[n.clone()]))
        .map(|(old, new)| Span {
            old,
            new,
            whitespace_only: true,
        })
        .collect()
}

/// `range` without its leading and trailing whitespace; empty at its start
/// when it holds nothing else.
fn trim(text: &str, range: Range<usize>) -> Range<usize> {
    let slice = &text[range.clone()];
    if slice.trim().is_empty() {
        return range.start..range.start;
    }
    let start = range.start + slice.len() - slice.trim_start().len();
    start..range.start + slice.trim_end().len()
}

fn significant_chars(text: &str) -> usize {
    text.chars().filter(|c| !c.is_whitespace()).count()
}

/// Merge two changes when the unchanged text between them is no longer than either change,
/// so a line does not get highlighted in small pieces; whitespace changes in between are dropped.
/// (Semantic cleanup from <https://neil.fraser.name/writing/diff/>.)
fn absorb_short_equalities(spans: Vec<Span>, old: &str, new: &str) -> Vec<Span> {
    let weight = |span: &Span| {
        significant_chars(&old[span.old.clone()]).max(significant_chars(&new[span.new.clone()]))
    };
    let mut merged: Vec<Span> = Vec::new();
    let mut last_change: Option<usize> = None;
    for span in spans {
        if span.whitespace_only {
            merged.push(span);
            continue;
        }
        if let Some(index) = last_change {
            let previous = &merged[index];
            let equality = significant_chars(&old[previous.old.end..span.old.start])
                .max(significant_chars(&new[previous.new.end..span.new.start]));
            if equality <= weight(previous) && equality <= weight(&span) {
                merged.truncate(index + 1);
                merged[index].old.end = span.old.end;
                merged[index].new.end = span.new.end;
                continue;
            }
        }
        last_change = Some(merged.len());
        merged.push(span);
    }
    merged
}

/// One word hunk per line piece of `span`, each piece trimmed of whitespace.
/// A side with fewer pieces sits as an empty range after its last piece.
fn split_at_newlines(span: Span, old: &str, new: &str) -> Vec<WordHunk> {
    if span.whitespace_only {
        return vec![WordHunk {
            old_range: span.old,
            new_range: span.new,
        }];
    }
    let pieces = |text: &str, range: Range<usize>| -> Vec<Range<usize>> {
        let mut pieces = Vec::new();
        let mut start = range.start;
        for line in text[range.clone()].split('\n') {
            let piece = trim(text, start..start + line.len());
            if !piece.is_empty() {
                pieces.push(piece);
            }
            start += line.len() + 1;
        }
        pieces
    };
    let old_pieces = pieces(old, span.old.clone());
    let new_pieces = pieces(new, span.new.clone());
    let empty_after = |pieces: &[Range<usize>], range: &Range<usize>| {
        let end = pieces.last().map_or(range.start, |p| p.end);
        end..end
    };
    let old_empty = empty_after(&old_pieces, &span.old);
    let new_empty = empty_after(&new_pieces, &span.new);
    (0..old_pieces.len().max(new_pieces.len()))
        .map(|k| WordHunk {
            old_range: old_pieces.get(k).cloned().unwrap_or(old_empty.clone()),
            new_range: new_pieces.get(k).cloned().unwrap_or(new_empty.clone()),
        })
        .collect()
}
