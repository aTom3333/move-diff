//! Move detection in time close to linear in the number of changed lines.
//! Seeds (likely matching line pairs) come from indexes of line contents and rare tokens,
//! grow into runs along their diagonal, and runs are chained into moves with gaps.

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap};
use std::ops::Range;

use crate::{MoveConfig, Tag, TaggedLine};

/// A content or token found on more lines than this on one side yields no seed.
const MAX_SEED_OCCURRENCES: usize = 16;
/// A line whose text appears more often than this on one side of the change set is
/// boilerplate, such as a license header: it carries no evidence of where code went.
const MAX_INFORMATIVE_OCCURRENCES: usize = 16;
/// Number of informative lines a move must hold, unless fewer moved lines are asked for.
const MIN_INFORMATIVE_LINES: usize = 2;
/// Number of rarest tokens of a deleted line looked up for fuzzy seeds.
const SEED_TOKENS_PER_LINE: usize = 4;
/// Number of earlier runs a run may be chained after.
const CHAIN_LOOKBACK: usize = 64;

/// What move detection knows about one changed line.
struct LineInfo {
    content: u32,
    /// Token ids, sorted and without repeats.
    tokens: Vec<u32>,
    representative: bool,
}

/// Interned ids for line contents and tokens, shared by both sides.
#[derive(Default)]
struct Interner<'a> {
    contents: HashMap<&'a str, u32>,
    tokens: HashMap<&'a str, u32>,
}

impl<'a> Interner<'a> {
    fn line_info(&mut self, content: &'a str, min_alphanumeric: usize) -> LineInfo {
        let next = self.contents.len() as u32;
        let content_id = *self.contents.entry(content).or_insert(next);
        let mut tokens: Vec<u32> = content
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .map(|token| {
                let next = self.tokens.len() as u32;
                *self.tokens.entry(token).or_insert(next)
            })
            .collect();
        tokens.sort_unstable();
        tokens.dedup();
        LineInfo {
            content: content_id,
            tokens,
            representative: content.chars().filter(|c| c.is_alphanumeric()).count()
                >= min_alphanumeric,
        }
    }
}

/// Token-Jaccard similarity of two lines, 1.0 when their contents are equal.
/// Returns 0.0 early when the token counts alone rule out reaching `min_similarity`.
fn similarity(a: &LineInfo, b: &LineInfo, min_similarity: f32) -> f32 {
    if a.content == b.content {
        return 1.0;
    }
    let (shorter, longer) = if a.tokens.len() <= b.tokens.len() {
        (a.tokens.len(), b.tokens.len())
    } else {
        (b.tokens.len(), a.tokens.len())
    };
    if longer == 0 || (longer as f32) * min_similarity > shorter as f32 {
        return 0.0;
    }
    let (mut x, mut y) = (a.tokens.iter().peekable(), b.tokens.iter().peekable());
    let mut shared = 0;
    while let (Some(&p), Some(&q)) = (x.peek(), y.peek()) {
        match p.cmp(q) {
            Ordering::Less => {
                x.next();
            }
            Ordering::Greater => {
                y.next();
            }
            Ordering::Equal => {
                shared += 1;
                x.next();
                y.next();
            }
        }
    }
    shared as f32 / (a.tokens.len() + b.tokens.len() - shared) as f32
}

/// The two sides of the diff as move detection sees them.
struct Sides<'s, 'a> {
    old: &'s [TaggedLine<'a>],
    new: &'s [TaggedLine<'a>],
    old_info: Vec<Option<LineInfo>>,
    new_info: Vec<Option<LineInfo>>,
    /// Number of [`Tag::Unchanged`] lines before each position, then in total.
    old_unchanged_before: Vec<usize>,
    new_unchanged_before: Vec<usize>,
    /// The same, counting only representative lines.
    old_content_unchanged_before: Vec<usize>,
    new_content_unchanged_before: Vec<usize>,
    /// Number of representative lines before each position, whatever their tag, then in total.
    old_content_before: Vec<usize>,
    new_content_before: Vec<usize>,
    /// Whether each old line is representative and not boilerplate.
    old_informative: Vec<bool>,
    min_similarity: f32,
}

impl Sides<'_, '_> {
    /// Similarity of old line `i` and new line `j`, or `None` when either is not changed.
    fn similarity(&self, i: usize, j: usize) -> Option<f32> {
        let (Some(Some(a)), Some(Some(b))) = (self.old_info.get(i), self.new_info.get(j)) else {
            return None;
        };
        Some(similarity(a, b, self.min_similarity))
    }

    fn is_similar(&self, i: usize, j: usize) -> bool {
        self.similarity(i, j)
            .is_some_and(|s| s >= self.min_similarity)
    }

    fn has_no_unchanged(&self, old: Range<usize>, new: Range<usize>) -> bool {
        self.old_unchanged_before[old.end] == self.old_unchanged_before[old.start]
            && self.new_unchanged_before[new.end] == self.new_unchanged_before[new.start]
    }
}

/// Number of [`Tag::Unchanged`] lines with at least `min_alphanumeric` alphanumeric
/// characters before each position, then in total.
fn is_representative(line: &TaggedLine, min_alphanumeric: usize) -> bool {
    line.move_content
        .chars()
        .filter(|c| c.is_alphanumeric())
        .count()
        >= min_alphanumeric
}

/// Whether each old line is representative and appears at most
/// [`MAX_INFORMATIVE_OCCURRENCES`] times on each side, whatever the tags.
fn informative_lines(old: &[TaggedLine], new: &[TaggedLine], min_alphanumeric: usize) -> Vec<bool> {
    let mut counts: HashMap<&str, (usize, usize)> = HashMap::new();
    for line in old {
        counts.entry(line.move_content).or_default().0 += 1;
    }
    for line in new {
        counts.entry(line.move_content).or_default().1 += 1;
    }
    old.iter()
        .map(|line| {
            let (in_old, in_new) = counts[line.move_content];
            is_representative(line, min_alphanumeric)
                && in_old.max(in_new) <= MAX_INFORMATIVE_OCCURRENCES
        })
        .collect()
}

/// Number of representative lines before each position, then in total.
fn content_before(lines: &[TaggedLine], min_alphanumeric: usize) -> Vec<usize> {
    std::iter::once(0)
        .chain(lines.iter().scan(0, |count, line| {
            *count += usize::from(is_representative(line, min_alphanumeric));
            Some(*count)
        }))
        .collect()
}

fn unchanged_before(lines: &[TaggedLine], min_alphanumeric: usize) -> Vec<usize> {
    std::iter::once(0)
        .chain(lines.iter().scan(0, |count, line| {
            *count += usize::from(
                line.tag == Tag::Unchanged
                    && line
                        .move_content
                        .chars()
                        .filter(|c| c.is_alphanumeric())
                        .count()
                        >= min_alphanumeric,
            );
            Some(*count)
        }))
        .collect()
}

/// Old and new line pairs that very likely hold the same code: equal contents, or
/// similar lines sharing one of the rarest tokens of the old line.
fn seeds(sides: &Sides) -> Vec<(usize, usize)> {
    let mut content_postings: HashMap<u32, Vec<usize>> = HashMap::new();
    let mut token_postings: HashMap<u32, Vec<usize>> = HashMap::new();
    let mut old_content_counts: HashMap<u32, usize> = HashMap::new();
    let mut token_counts: HashMap<u32, usize> = HashMap::new();
    for (j, info) in sides.new_info.iter().enumerate() {
        let Some(info) = info.as_ref().filter(|info| info.representative) else {
            continue;
        };
        content_postings.entry(info.content).or_default().push(j);
        for &token in &info.tokens {
            token_postings.entry(token).or_default().push(j);
        }
    }
    for info in sides
        .old_info
        .iter()
        .flatten()
        .chain(sides.new_info.iter().flatten())
    {
        for &token in &info.tokens {
            *token_counts.entry(token).or_default() += 1;
        }
    }
    for info in sides.old_info.iter().flatten() {
        *old_content_counts.entry(info.content).or_default() += 1;
    }

    let mut seeds = Vec::new();
    let mut candidates = Vec::new();
    for (i, info) in sides.old_info.iter().enumerate() {
        let Some(info) = info.as_ref().filter(|info| info.representative) else {
            continue;
        };
        candidates.clear();
        if let Some(postings) = content_postings.get(&info.content)
            && postings.len() <= MAX_SEED_OCCURRENCES
            && old_content_counts[&info.content] <= MAX_SEED_OCCURRENCES
        {
            candidates.extend_from_slice(postings);
        }
        let mut rare_tokens: Vec<(usize, &Vec<usize>)> = info
            .tokens
            .iter()
            .filter_map(|token| token_postings.get(token).map(|p| (token_counts[token], p)))
            .filter(|(_, postings)| postings.len() <= MAX_SEED_OCCURRENCES)
            .collect();
        rare_tokens.sort_unstable_by_key(|(count, _)| *count);
        for (_, postings) in rare_tokens.into_iter().take(SEED_TOKENS_PER_LINE) {
            candidates.extend_from_slice(postings);
        }
        candidates.sort_unstable();
        candidates.dedup();
        seeds.extend(
            candidates
                .iter()
                .filter(|&&j| sides.is_similar(i, j))
                .map(|&j| (i, j)),
        );
    }
    seeds
}

/// A stretch of consecutive similar line pairs, `len` lines long on both sides.
#[derive(Clone, Copy)]
struct Run {
    old: usize,
    new: usize,
    len: usize,
    /// Pairs whose old line is representative, and the sum of their similarities.
    content_anchors: usize,
    similarity_sum: f32,
    /// Pairs whose old line is informative.
    informative_anchors: usize,
}

impl Run {
    fn old_end(&self) -> usize {
        self.old + self.len
    }

    fn new_end(&self) -> usize {
        self.new + self.len
    }

    fn measure(sides: &Sides, old: usize, new: usize, len: usize) -> Self {
        let mut run = Run {
            old,
            new,
            len,
            content_anchors: 0,
            similarity_sum: 0.0,
            informative_anchors: 0,
        };
        for k in 0..len {
            run.informative_anchors += usize::from(sides.old_informative[old + k]);
            if sides.old_info[old + k]
                .as_ref()
                .is_some_and(|info| info.representative)
            {
                run.content_anchors += 1;
                run.similarity_sum += sides.similarity(old + k, new + k).unwrap_or(0.0);
            }
        }
        run
    }
}

/// Grow every seed along its diagonal over similar changed lines, once per stretch.
fn runs(sides: &Sides, mut seeds: Vec<(usize, usize)>) -> Vec<Run> {
    seeds.sort_unstable_by_key(|&(i, j)| (j as isize - i as isize, i));
    let mut runs = Vec::new();
    let mut covered: Option<(isize, usize)> = None;
    for (i, j) in seeds {
        let diagonal = j as isize - i as isize;
        if covered.is_some_and(|(d, end)| d == diagonal && i < end) {
            continue;
        }
        let (mut start_old, mut start_new) = (i, j);
        while start_old > 0 && start_new > 0 && sides.is_similar(start_old - 1, start_new - 1) {
            start_old -= 1;
            start_new -= 1;
        }
        let mut len = i - start_old + 1;
        while sides.is_similar(start_old + len, start_new + len) {
            len += 1;
        }
        covered = Some((diagonal, start_old + len));
        runs.push(Run::measure(sides, start_old, start_new, len));
    }
    runs
}

/// Runs that follow each other on both sides, with only changed lines between them.
#[derive(Clone)]
struct Chain {
    runs: Vec<Run>,
}

impl Chain {
    fn old_range(&self) -> Range<usize> {
        self.runs[0].old..self.runs[self.runs.len() - 1].old_end()
    }

    fn new_range(&self) -> Range<usize> {
        self.runs[0].new..self.runs[self.runs.len() - 1].new_end()
    }

    fn anchor_count(&self) -> usize {
        self.runs.iter().map(|r| r.len).sum()
    }

    fn content_anchors(&self) -> usize {
        self.runs.iter().map(|r| r.content_anchors).sum()
    }

    fn informative_anchors(&self) -> usize {
        self.runs.iter().map(|r| r.informative_anchors).sum()
    }

    fn similarity_sum(&self) -> f32 {
        self.runs.iter().map(|r| r.similarity_sum).sum()
    }

    fn average_similarity(&self) -> f32 {
        self.similarity_sum() / self.content_anchors().max(1) as f32
    }
}

/// Link runs into chains: each run follows the earlier run giving the best total
/// similarity, provided the two runs and the gap between them are dense enough.
/// Chains are then read back best first, each run belonging to one chain.
fn chains(sides: &Sides, mut runs: Vec<Run>, min_anchor_ratio: f32) -> Vec<Chain> {
    runs.sort_unstable_by_key(|r| (r.old, r.new));
    struct Link {
        score: f32,
        previous: Option<usize>,
    }
    let mut links: Vec<Link> = Vec::with_capacity(runs.len());
    for (b, run) in runs.iter().enumerate() {
        let mut link = Link {
            score: run.similarity_sum,
            previous: None,
        };
        for a in (b.saturating_sub(CHAIN_LOOKBACK)..b).rev() {
            let before = &runs[a];
            if before.old_end() > run.old || before.new_end() > run.new {
                continue;
            }
            if !sides.has_no_unchanged(before.old_end()..run.old, before.new_end()..run.new) {
                continue;
            }
            // Density is measured over the two runs and their gap only, so a long
            // dense chain cannot pay for a sparse gap. It counts representative
            // lines only, so blank lines and braces neither hold a chain together
            // nor pull it apart.
            let anchors = before.content_anchors + run.content_anchors;
            let span = (sides.old_content_before[run.old_end()]
                - sides.old_content_before[before.old])
                + (sides.new_content_before[run.new_end()] - sides.new_content_before[before.new]);
            if (2 * anchors) as f32 / (span as f32) < min_anchor_ratio {
                continue;
            }
            let score = links[a].score + run.similarity_sum;
            if score > link.score {
                link = Link {
                    score,
                    previous: Some(a),
                };
            }
        }
        links.push(link);
    }

    let mut order: Vec<usize> = (0..runs.len()).collect();
    order.sort_by(|&a, &b| links[b].score.total_cmp(&links[a].score).then(a.cmp(&b)));
    let mut used = vec![false; runs.len()];
    let mut chains = Vec::new();
    for last in order {
        let mut members = Vec::new();
        let mut current = Some(last);
        while let Some(index) = current.filter(|&index| !used[index]) {
            used[index] = true;
            members.push(runs[index]);
            current = links[index].previous;
        }
        if !members.is_empty() {
            members.reverse();
            chains.push(Chain { runs: members });
        }
    }
    chains
}

/// Whether no unchanged line with real content separates the two sides of a chain: a change
/// in place, not a move. Unchanged lines such as `{` can be paired anywhere by the base diff.
fn is_in_place(chain: &Chain, sides: &Sides) -> bool {
    let (old, new) = (chain.old_range(), chain.new_range());
    sides.old_content_unchanged_before[old.start] == sides.new_content_unchanged_before[new.start]
        && sides.old_content_unchanged_before[old.end]
            == sides.new_content_unchanged_before[new.end]
}

fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

/// Who holds a line during selection.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Claim {
    Free,
    /// A change in place: the line stays an ordinary change.
    Held,
    /// An anchor of the accepted chain with this index.
    Taken(usize),
}

/// A chain waiting in the selection queue, best first.
struct Queued(Chain);

impl Queued {
    fn key(&self) -> (usize, f32, Reverse<usize>, Reverse<usize>) {
        let chain = &self.0;
        (
            chain.content_anchors(),
            chain.similarity_sum(),
            Reverse(chain.runs[0].old),
            Reverse(chain.runs[0].new),
        )
    }
}

impl PartialEq for Queued {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Queued {}

impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Queued {
    fn cmp(&self, other: &Self) -> Ordering {
        let (a, b) = (self.key(), other.key());
        a.0.cmp(&b.0)
            .then(a.1.total_cmp(&b.1))
            .then(a.2.cmp(&b.2))
            .then(a.3.cmp(&b.3))
    }
}

/// The parts of `chain` whose anchors are all free, split wherever a line of the
/// chain, anchor or gap, is claimed.
fn free_parts(
    chain: &Chain,
    sides: &Sides,
    old_claims: &[Claim],
    new_claims: &[Claim],
) -> Vec<Chain> {
    let is_free = |i: usize, j: usize| old_claims[i] == Claim::Free && new_claims[j] == Claim::Free;
    let mut pieces: Vec<Run> = Vec::new();
    for run in &chain.runs {
        let mut k = 0;
        while k < run.len {
            if !is_free(run.old + k, run.new + k) {
                k += 1;
                continue;
            }
            let start = k;
            while k < run.len && is_free(run.old + k, run.new + k) {
                k += 1;
            }
            pieces.push(Run::measure(
                sides,
                run.old + start,
                run.new + start,
                k - start,
            ));
        }
    }
    let mut parts = Vec::new();
    let mut current: Vec<Run> = Vec::new();
    for piece in pieces {
        if let Some(previous) = current.last()
            && !gap_is_free(previous, &piece, old_claims, new_claims)
        {
            parts.push(Chain {
                runs: std::mem::take(&mut current),
            });
        }
        current.push(piece);
    }
    if !current.is_empty() {
        parts.push(Chain { runs: current });
    }
    parts.retain(|part| part.content_anchors() > 0);
    parts
}

/// Whether every line between two consecutive runs is unclaimed, on both sides.
fn gap_is_free(previous: &Run, next: &Run, old_claims: &[Claim], new_claims: &[Claim]) -> bool {
    (previous.old_end()..next.old).all(|i| old_claims[i] == Claim::Free)
        && (previous.new_end()..next.new).all(|j| new_claims[j] == Claim::Free)
}

/// Detect the moved blocks, mark their lines [`Tag::Moved`], and return their ranges on each side.
pub(crate) fn detect_moves<'a>(
    tagged_old: &mut [TaggedLine<'a>],
    tagged_new: &mut [TaggedLine<'a>],
    config: &MoveConfig,
) -> Vec<(Range<usize>, Range<usize>)> {
    slide_boundaries(tagged_new, tagged_old);
    slide_boundaries(tagged_old, tagged_new);

    let mut interner = Interner::default();
    let mut info_of = |lines: &[TaggedLine<'a>]| -> Vec<Option<LineInfo>> {
        lines
            .iter()
            .map(|line| {
                (line.tag == Tag::Changed)
                    .then(|| interner.line_info(line.move_content, config.min_alphanumeric))
            })
            .collect()
    };
    let old_info = info_of(tagged_old);
    let new_info = info_of(tagged_new);
    let sides = Sides {
        old: tagged_old,
        new: tagged_new,
        old_info,
        new_info,
        old_unchanged_before: unchanged_before(tagged_old, 0),
        new_unchanged_before: unchanged_before(tagged_new, 0),
        old_content_unchanged_before: unchanged_before(tagged_old, config.min_alphanumeric),
        new_content_unchanged_before: unchanged_before(tagged_new, config.min_alphanumeric),
        old_content_before: content_before(tagged_old, config.min_alphanumeric),
        new_content_before: content_before(tagged_new, config.min_alphanumeric),
        old_informative: informative_lines(tagged_old, tagged_new, config.min_alphanumeric),
        min_similarity: config.min_similarity,
    };

    let runs = runs(&sides, seeds(&sides));
    let min_informative = MIN_INFORMATIVE_LINES.min(config.min_move_lines);
    let is_move_worthy = |c: &Chain| {
        c.anchor_count() >= config.min_move_lines && c.informative_anchors() >= min_informative
    };
    let (in_place, mut moves): (Vec<Chain>, Vec<Chain>) =
        chains(&sides, runs, config.min_block_anchor_ratio)
            .into_iter()
            .filter(|c| c.anchor_count() >= config.min_move_lines)
            .partition(|c| is_in_place(c, &sides));
    moves.retain(is_move_worthy);

    let mut old_claims = vec![Claim::Free; sides.old.len()];
    let mut new_claims = vec![Claim::Free; sides.new.len()];
    let claim = |claims: &mut [Claim], chain: &Chain, side: fn(&Run) -> (usize, usize), value| {
        for run in &chain.runs {
            let (start, len) = side(run);
            claims[start..start + len].fill(value);
        }
    };
    let old_side = |run: &Run| (run.old, run.len);
    let new_side = |run: &Run| (run.new, run.len);

    // Greedy selection, best chain first. A chain with claimed anchors goes back
    // into the queue as its free parts.
    let mut accepted: Vec<Chain> = Vec::new();
    let mut queue: BinaryHeap<Queued> = moves.into_iter().map(Queued).collect();
    while let Some(Queued(chain)) = queue.pop() {
        let parts = free_parts(&chain, &sides, &old_claims, &new_claims);
        if parts.len() != 1 || parts[0].anchor_count() != chain.anchor_count() {
            queue.extend(parts.into_iter().filter(|p| is_move_worthy(p)).map(Queued));
            continue;
        }
        // A change in place that shares lines with the move and pairs its own
        // lines at least as closely holds them, so the move loses them.
        let mut held_any = false;
        for local in &in_place {
            let shares_lines = overlaps(&local.old_range(), &chain.old_range())
                || overlaps(&local.new_range(), &chain.new_range());
            if shares_lines
                && local.average_similarity() >= chain.average_similarity()
                && local.old_range().all(|i| old_claims[i] == Claim::Free)
                && local.new_range().all(|j| new_claims[j] == Claim::Free)
            {
                old_claims[local.old_range()].fill(Claim::Held);
                new_claims[local.new_range()].fill(Claim::Held);
                held_any = true;
            }
        }
        if held_any {
            queue.push(Queued(chain));
            continue;
        }
        let index = accepted.len();
        claim(&mut old_claims, &chain, old_side, Claim::Taken(index));
        claim(&mut new_claims, &chain, new_side, Claim::Taken(index));
        accepted.push(chain);
    }

    // A move covers the lines between its runs too, so it is split wherever
    // that gap holds lines claimed by something else.
    let mut moves: Vec<Chain> = Vec::new();
    for chain in accepted {
        let mut current: Vec<Run> = Vec::new();
        let mut pieces = Vec::new();
        for run in chain.runs {
            if let Some(previous) = current.last()
                && !gap_is_free(previous, &run, &old_claims, &new_claims)
            {
                pieces.push(Chain {
                    runs: std::mem::take(&mut current),
                });
            }
            current.push(run);
        }
        pieces.push(Chain { runs: current });
        for piece in pieces {
            if is_move_worthy(&piece) {
                moves.push(piece);
            } else {
                claim(&mut old_claims, &piece, old_side, Claim::Free);
                claim(&mut new_claims, &piece, new_side, Claim::Free);
            }
        }
    }

    let mut ranges: Vec<(Range<usize>, Range<usize>)> = moves
        .iter()
        .map(|m| (m.old_range(), m.new_range()))
        .collect();
    drop(sides);
    for (old, new) in &ranges {
        tagged_old[old.clone()]
            .iter_mut()
            .for_each(|l| l.tag = Tag::Moved);
        tagged_new[new.clone()]
            .iter_mut()
            .for_each(|l| l.tag = Tag::Moved);
    }
    extend_moves(
        tagged_old,
        tagged_new,
        &old_claims,
        &new_claims,
        &mut ranges,
        config.min_alphanumeric,
    );
    ranges
}

/// Number of `{` minus number of `}` in `text`.
fn brace_balance(text: &str) -> isize {
    text.chars()
        .map(|c| match c {
            '{' => 1,
            '}' => -1,
            _ => 0,
        })
        .sum()
}

/// Whether each block of consecutive `lines` has a changed or moved line just before or after it.
fn borders_changes(tagged: &[TaggedLine], mut lines: Vec<usize>) -> bool {
    lines.sort_unstable();
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    for line in lines {
        match blocks.last_mut() {
            Some((_, end)) if *end + 1 == line => *end = line,
            _ => blocks.push((line, line)),
        }
    }
    let is_changed = |i: usize| tagged.get(i).is_some_and(|l| l.tag != Tag::Unchanged);
    blocks
        .iter()
        .all(|&(start, end)| (start > 0 && is_changed(start - 1)) || is_changed(end + 1))
}

/// Grow each move over the equal lines just past its ends, up to the last of them with
/// real content or, at the end, closing a brace opened in the move. Lines the base diff
/// kept unchanged are taken too, and their former partners become ordinary changes.
fn extend_moves(
    tagged_old: &mut [TaggedLine],
    tagged_new: &mut [TaggedLine],
    old_claims: &[Claim],
    new_claims: &[Claim],
    ranges: &mut [(Range<usize>, Range<usize>)],
    min_alphanumeric: usize,
) {
    // The k-th unchanged old line is paired with the k-th unchanged new line.
    let mut old_partner: Vec<Option<usize>> = vec![None; tagged_old.len()];
    let mut new_partner: Vec<Option<usize>> = vec![None; tagged_new.len()];
    let unchanged = |tagged: &[TaggedLine]| -> Vec<usize> {
        (0..tagged.len())
            .filter(|&i| tagged[i].tag == Tag::Unchanged)
            .collect()
    };
    for (i, j) in unchanged(tagged_old).into_iter().zip(unchanged(tagged_new)) {
        old_partner[i] = Some(j);
        new_partner[j] = Some(i);
    }
    let can_take = |tagged: &[TaggedLine], claims: &[Claim], i: usize| {
        !tagged[i].move_content.is_empty()
            && match tagged[i].tag {
                Tag::Unchanged => true,
                Tag::Changed => claims[i] == Claim::Free,
                Tag::Moved => false,
            }
    };

    for (old, new) in ranges.iter_mut() {
        for direction in [Direction::Backward, Direction::Forward] {
            let step = |range: &Range<usize>, k: usize| match direction {
                Direction::Backward => range.start.checked_sub(k),
                Direction::Forward => Some(range.end + k - 1),
            };
            // The equal lines past the end, and how many of them to take: up to the
            // last representative one, or at the end the last one closing a brace
            // that the move leaves open (a function's own `}`, not its class's `};`).
            let mut depth: isize = match direction {
                Direction::Forward => tagged_old[old.clone()]
                    .iter()
                    .map(|l| brace_balance(l.move_content))
                    .sum(),
                Direction::Backward => 0,
            };
            let mut taken = 0;
            let mut k = 1;
            while let (Some(i), Some(j)) = (step(old, k), step(new, k)) {
                if i >= tagged_old.len()
                    || j >= tagged_new.len()
                    || tagged_old[i].move_content != tagged_new[j].move_content
                    || !can_take(tagged_old, old_claims, i)
                    || !can_take(tagged_new, new_claims, j)
                    || old_partner[i].is_some_and(|p| p == j)
                {
                    break;
                }
                let balance = brace_balance(tagged_old[i].move_content);
                if is_representative(&tagged_old[i], min_alphanumeric) || (depth > 0 && balance < 0)
                {
                    taken = k;
                }
                depth += balance;
                k += 1;
            }
            // Unchanged lines are only taken when the partners they leave behind
            // border changes or moves on their own side, so that they join existing
            // hunks or move gaps. A partner block in the middle of unchanged code
            // means the base diff rightly kept those lines in place.
            let released = |partner: &[Option<usize>], range: &Range<usize>| -> Vec<usize> {
                (1..=taken)
                    .filter_map(|k| step(range, k).and_then(|i| partner[i]))
                    .collect()
            };
            if !(borders_changes(tagged_new, released(&old_partner, old))
                && borders_changes(tagged_old, released(&new_partner, new)))
            {
                taken = 0;
            }
            for k in 1..=taken {
                let (Some(i), Some(j)) = (step(old, k), step(new, k)) else {
                    break;
                };
                if let Some(p) = old_partner[i].take() {
                    tagged_new[p].tag = Tag::Changed;
                    new_partner[p] = None;
                }
                if let Some(q) = new_partner[j].take() {
                    tagged_old[q].tag = Tag::Changed;
                    old_partner[q] = None;
                }
                tagged_old[i].tag = Tag::Moved;
                tagged_new[j].tag = Tag::Moved;
            }
            match direction {
                Direction::Backward => {
                    old.start -= taken;
                    new.start -= taken;
                }
                Direction::Forward => {
                    old.end += taken;
                    new.end += taken;
                }
            }
        }
    }
}

/// Number of positions of one content looked at when sliding.
const SLIDE_CANDIDATES: usize = 64;
/// Number of lines compared on each side of a boundary when sliding.
const SLIDE_WINDOW: usize = 16;

/// Shift the ends of the changed stretches of `subject` where the base diff could
/// have kept either of two equal lines, towards matching changed lines in `other`.
/// An end moves by one line when the line it takes in starts more lines matching in
/// order than the line it gives up.
fn slide_boundaries(subject: &mut [TaggedLine], other: &[TaggedLine]) {
    let mut positions: HashMap<&str, Vec<usize>> = HashMap::new();
    for (j, line) in other.iter().enumerate() {
        if line.tag == Tag::Changed {
            positions.entry(line.move_content).or_default().push(j);
        }
    }
    let changed_end = |subject: &[TaggedLine], from: usize| {
        from + subject[from..]
            .iter()
            .take_while(|l| l.tag == Tag::Changed)
            .count()
    };

    let mut next = 0;
    while let Some(offset) = subject[next..].iter().position(|l| l.tag == Tag::Changed) {
        let mut start = next + offset;
        let mut end = changed_end(subject, start);
        while end < subject.len()
            && subject[end].tag == Tag::Unchanged
            && subject[start].base_content == subject[end].base_content
            && ordered_matches(
                subject,
                end,
                start + 1..end,
                other,
                &positions,
                Direction::Backward,
            ) > ordered_matches(
                subject,
                start,
                start..end,
                other,
                &positions,
                Direction::Forward,
            )
        {
            subject[start].tag = Tag::Unchanged;
            subject[end].tag = Tag::Changed;
            start += 1;
            end = changed_end(subject, end);
        }
        while start > 0
            && subject[start - 1].tag == Tag::Unchanged
            && subject[start - 1].base_content == subject[end - 1].base_content
            && ordered_matches(
                subject,
                start - 1,
                start..end - 1,
                other,
                &positions,
                Direction::Forward,
            ) > ordered_matches(
                subject,
                end - 1,
                start..end,
                other,
                &positions,
                Direction::Backward,
            )
        {
            subject[start - 1].tag = Tag::Changed;
            subject[end - 1].tag = Tag::Unchanged;
            start -= 1;
            end -= 1;
        }
        next = end;
    }
}

#[derive(Clone, Copy)]
enum Direction {
    Forward,
    Backward,
}

/// Number of lines matching in order when `subject[from]` is paired with a changed line of
/// `other`: that pair, plus the longest common subsequence of the next lines in `direction`,
/// up to [`SLIDE_WINDOW`] lines of `within` against changed lines of `other`.
fn ordered_matches(
    subject: &[TaggedLine],
    from: usize,
    within: Range<usize>,
    other: &[TaggedLine],
    positions: &HashMap<&str, Vec<usize>>,
    direction: Direction,
) -> usize {
    let Some(candidates) = positions.get(subject[from].move_content) else {
        return 0;
    };
    let step = |index: usize, k: usize| match direction {
        Direction::Forward => index.checked_add(k),
        Direction::Backward => index.checked_sub(k),
    };
    let subject_lines: Vec<&str> = (1..=SLIDE_WINDOW)
        .map_while(|k| step(from, k).filter(|i| within.contains(i)))
        .map(|i| subject[i].move_content)
        .collect();
    candidates
        .iter()
        .take(SLIDE_CANDIDATES)
        .map(|&j| {
            let other_lines: Vec<&str> = (1..=SLIDE_WINDOW)
                .map_while(|k| {
                    step(j, k).filter(|&j| other.get(j).is_some_and(|l| l.tag == Tag::Changed))
                })
                .map(|j| other[j].move_content)
                .collect();
            1 + common_subsequence_length(&subject_lines, &other_lines)
        })
        .max()
        .unwrap_or(0)
}

fn common_subsequence_length(a: &[&str], b: &[&str]) -> usize {
    let mut row = vec![0; b.len() + 1];
    for x in a {
        let mut diagonal = 0;
        for (k, y) in b.iter().enumerate() {
            let above = row[k + 1];
            row[k + 1] = if x == y {
                diagonal + 1
            } else {
                row[k + 1].max(row[k])
            };
            diagonal = above;
        }
    }
    row[b.len()]
}
