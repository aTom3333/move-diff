use std::{collections::HashMap, fs, io, num::NonZeroUsize, ops::Range, path::Path};

use imara_diff::{Algorithm, BasicLineDiffPrinter, Diff, InternedInput, UnifiedDiffConfig};
use itertools::Itertools;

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

/// Configuration for the move-detection algorithm.
#[derive(Debug, Clone)]
pub struct MoveConfig {
    /// Minimum number of alphanumeric characters a normalized line must
    /// contain to count as "representative".  Blocks with no representative
    /// line are not eligible to form a move on their own.
    pub min_alphanumeric: usize,
}

impl Default for MoveConfig {
    fn default() -> Self {
        Self {
            min_alphanumeric: 3,
        }
    }
}

// ---------------------------------------------------------------------------
// Top-level entry points
// ---------------------------------------------------------------------------

/// Compute a diff between `old` and `new`, detecting moved line blocks.
///
/// Lines are compared after trimming leading/trailing whitespace (including
/// `\r`).
///
/// Returned `DiffEntry` order is unspecified but deterministic.
pub fn diff_with_moves(old: &str, new: &str) -> Vec<DiffEntry> {
    diff_with_moves_config(old, new, &MoveConfig::default())
}

/// Like [`diff_with_moves`] but with explicit configuration.
pub fn diff_with_moves_config(old: &str, new: &str, config: &MoveConfig) -> Vec<DiffEntry> {
    use imara_diff::{sources, Algorithm, Diff, InternedInput};

    // Phase 1: raw line diff over un-normalised lines.
    // TODO: replace with a TokenSource that ignores trailing `\r` so
    // CRLF/LF-only differences do not show up here.
    let input = InternedInput::new(sources::lines(old), sources::lines(new));
    let diff = Diff::compute(Algorithm::Histogram, &input);

    let old_lines_raw: Vec<&str> = old.lines().collect();
    let new_lines_raw: Vec<&str> = new.lines().collect();

    // Phase 2: flat vectors of deleted / added lines tagged with line index
    // and normalised content.
    let deleted: Vec<(usize, &str)> = old_lines_raw
        .iter()
        .enumerate()
        .filter(|(idx, _)| diff.is_removed(*idx as u32))
        .map(|(idx, line)| (idx, line.trim()))
        .collect();

    let added: Vec<(usize, &str)> = new_lines_raw
        .iter()
        .enumerate()
        .filter(|(idx, _)| diff.is_added(*idx as u32))
        .map(|(idx, line)| (idx, line.trim()))
        .collect();

    // Content-to-position index over added lines.
    let content_to_added_pos: HashMap<&str, Vec<usize>> = {
        let mut map: HashMap<&str, Vec<usize>> = HashMap::new();
        for (added_idx, (_, content)) in added.iter().enumerate() {
            map.entry(*content).or_default().push(added_idx);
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
            .any(|(_, line)| {
                line.chars().filter(|c| c.is_alphanumeric()).count()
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

        let old_line_idx = deleted[candidate.deleted_start].0;
        let new_line_idx = added[candidate.added_start].0;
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
    // file-line consecutiveness.
    for chunk in deleted
        .iter()
        .zip(deleted_used.iter())
        .enumerate()
        .filter(|(_, (_, used))| !**used)
        .chunk_by(|(idx, (line, _))| line.0 as isize - *idx as isize)
        .into_iter()
        .map(|(_, group)| group.collect::<Vec<_>>())
    {
        let first = chunk.first().unwrap();
        let last = chunk.last().unwrap();
        let start_idx = first.1 .0 .0;
        let end_idx = last.1 .0 .0 + 1;
        let lines: Vec<String> = chunk
            .iter()
            .map(|(_, ((idx, _), _))| old_lines_raw[*idx].to_string())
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

    // Remaining unused added lines become addition hunks.
    for chunk in added
        .iter()
        .zip(added_used.iter())
        .enumerate()
        .filter(|(_, (_, used))| !**used)
        .chunk_by(|(idx, (line, _))| line.0 as isize - *idx as isize)
        .into_iter()
        .map(|(_, group)| group.collect::<Vec<_>>())
    {
        let first = chunk.first().unwrap();
        let last = chunk.last().unwrap();
        let start_idx = first.1 .0 .0;
        let end_idx = last.1 .0 .0 + 1;
        let lines: Vec<String> = chunk
            .iter()
            .map(|(_, ((idx, _), _))| new_lines_raw[*idx].to_string())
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
    deleted: &[(usize, &str)],
    added: &[(usize, &str)],
    deleted_start: usize,
    added_start: usize,
    _config: &MoveConfig,
) -> Option<CandidateBlock> {
    let len = deleted[deleted_start..]
        .iter()
        .zip(added[added_start..].iter())
        .scan(
            None::<(usize, usize)>,
            |prev, (&(dno, dline), &(ano, aline))| {
                let is_match = dline == aline
                    && prev.map_or(true, |(pd, pa)| dno == pd + 1 && ano == pa + 1);
                *prev = Some((dno, ano));
                Some(is_match)
            },
        )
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
    deleted: &[(usize, &'a str)],
    added: &[(usize, &'a str)],
    content_to_added_pos: &HashMap<&'a str, Vec<usize>>,
    config: &MoveConfig,
) -> Vec<CandidateBlock> {
    let mut candidates = Vec::new();

    for (deleted_idx, (deleted_line_no, deleted_line)) in deleted.iter().enumerate() {
        let Some(matching) = content_to_added_pos.get(deleted_line) else {
            continue;
        };
        for &added_idx in matching {
            let is_interior = deleted_idx > 0 && added_idx > 0 && {
                let (pd_no, pd_line) = deleted[deleted_idx - 1];
                let (pa_no, pa_line) = added[added_idx - 1];
                let (a_no, _) = added[added_idx];
                pd_line == pa_line
                    && *deleted_line_no == pd_no + 1
                    && a_no == pa_no + 1
            };
            if !is_interior {
                if let Some(c) = compute_candidate_block(deleted, added, deleted_idx, added_idx, config) {
                    candidates.push(c);
                }
            }
        }
    }

    candidates
}

// ---------------------------------------------------------------------------
// Legacy helper (used by the CLI binary).  Prints a plain unified diff
// without any move detection.  Kept as-is until the CLI is rewired to the
// new API.
// ---------------------------------------------------------------------------

pub fn diff_files(before: &Path, after: &Path) -> io::Result<()> {
    let before = fs::read_to_string(before)?;
    let after = fs::read_to_string(after)?;

    let input = InternedInput::new(before.as_str(), after.as_str());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);

    let printer = BasicLineDiffPrinter(&input.interner);
    let output = diff.unified_diff(&printer, UnifiedDiffConfig::default(), &input);
    print!("{output}");

    Ok(())
}
// ---------------------------------------------------------------------------
// Tests
//
// Test policy
// ===========
//
// * Inputs are substantial (multi-line, real-looking code or prose).  Toy
//   inputs invite slider-hunk ambiguity and are avoided.
//
// * Every test that asserts a /positive/ outcome ("X is detected as a
//   move", "Y appears as an addition") also asserts a /negative/ one
//   ("Z is unchanged content and must NOT appear in any DiffEntry").
//   Without negative assertions, a degenerate algorithm that classifies
//   half the file as added+deleted can silently "pass" positive tests.
//
// * The tool's design intent (see algorithm-spec.org -> Design intent) is
//   that a block whose content is identical between old and new is NOT
//   reported as a move, regardless of position.  Tests respect that: when
//   two blocks swap, only the smaller is reported; the larger is the
//   implicit LCS anchor and must NOT appear in the output.  When a single
//   block is relocated with no counter-relocation, the block itself is the
//   LCS and is not reported either.
//
// * The current algorithm does not yet compute level-2 or level-3 inner
//   diffs; tests do not assert on those fields.
//
// * Whitespace normalisation is per-line trim only.  Line-ending
//   normalisation (CRLF/LF) is documented to belong in the raw diff pass
//   but is not yet implemented; tests that exercise it are expected to
//   fail until that bug is fixed.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn moves(entries: &[DiffEntry]) -> Vec<&MoveHunk> {
        entries
            .iter()
            .filter_map(|e| match e {
                DiffEntry::Move(m) => Some(m),
                _ => None,
            })
            .collect()
    }

    fn hunks(entries: &[DiffEntry]) -> Vec<&LineHunk> {
        entries
            .iter()
            .filter_map(|e| match e {
                DiffEntry::Hunk(h) => Some(h),
                _ => None,
            })
            .collect()
    }

    fn additions(entries: &[DiffEntry]) -> Vec<&LineHunk> {
        hunks(entries)
            .into_iter()
            .filter(|h| h.old_content.is_empty() && !h.new_content.is_empty())
            .collect()
    }

    fn deletions(entries: &[DiffEntry]) -> Vec<&LineHunk> {
        hunks(entries)
            .into_iter()
            .filter(|h| !h.old_content.is_empty() && h.new_content.is_empty())
            .collect()
    }

    /// True if `needle` appears as a substring in any line of any
    /// `DiffEntry`'s content fields (old/new content or old/new lines).
    /// Used for negative assertions: unchanged content must NOT appear
    /// anywhere in the diff output.
    fn appears_in_output(entries: &[DiffEntry], needle: &str) -> bool {
        entries.iter().any(|e| match e {
            DiffEntry::Hunk(h) => h
                .old_content
                .iter()
                .chain(h.new_content.iter())
                .any(|l| l.contains(needle)),
            DiffEntry::Move(m) => m
                .old_lines
                .iter()
                .chain(m.new_lines.iter())
                .any(|l| l.contains(needle)),
        })
    }

    /// True if `haystack` contains `needles` as a contiguous run of lines
    /// (each line of `haystack` matches the corresponding needle as a
    /// substring).
    fn contains_substring_sequence(haystack: &[String], needles: &[&str]) -> bool {
        if needles.is_empty() || haystack.len() < needles.len() {
            return false;
        }
        for start in 0..=haystack.len() - needles.len() {
            if haystack[start..start + needles.len()]
                .iter()
                .zip(needles.iter())
                .all(|(line, needle)| line.contains(needle))
            {
                return true;
            }
        }
        false
    }

    // -----------------------------------------------------------------------
    // Shared inputs.  These are reused across multiple tests so each one is
    // big enough that its identity in the diff is unambiguous.
    // -----------------------------------------------------------------------

    /// A 24-line Rust source file.
    const RUST_FILE: &str = "\
use std::collections::HashMap;
use std::sync::Arc;

pub struct RequestRouter {
    routes: HashMap<String, Arc<dyn Handler>>,
    fallback: Option<Arc<dyn Handler>>,
}

impl RequestRouter {
    pub fn new() -> Self {
        Self {
            routes: HashMap::new(),
            fallback: None,
        }
    }

    pub fn register(&mut self, path: &str, handler: Arc<dyn Handler>) {
        self.routes.insert(path.to_string(), handler);
    }

    pub fn dispatch(&self, path: &str) -> Option<Arc<dyn Handler>> {
        self.routes
            .get(path)
            .cloned()
            .or_else(|| self.fallback.clone())
    }
}
";

    // -----------------------------------------------------------------------
    // 1. Identical inputs -> no entries at all
    // -----------------------------------------------------------------------

    #[test]
    fn identical_real_world_file_produces_no_changes() {
        let result = diff_with_moves(RUST_FILE, RUST_FILE);
        assert!(
            result.is_empty(),
            "identical inputs must produce zero DiffEntries, got {result:#?}"
        );
    }

    // -----------------------------------------------------------------------
    // 2. Pure addition
    //    Positive: the new function appears in an addition.
    //    Negative: nothing from the original file appears in the output.
    // -----------------------------------------------------------------------

    #[test]
    fn pure_addition_substantial_function_appended() {
        let old = RUST_FILE;
        let new = format!(
            "{old}\n\
pub fn build_default_router() -> RequestRouter {{\n\
    let mut router = RequestRouter::new();\n\
    router.register(\"/health\", Arc::new(HealthHandler::default()));\n\
    router.register(\"/metrics\", Arc::new(MetricsHandler::default()));\n\
    router.register(\"/version\", Arc::new(VersionHandler::default()));\n\
    router\n\
}}\n"
        );
        let result = diff_with_moves(old, &new);

        // Positive: exactly one addition with the new content.
        assert!(moves(&result).is_empty(), "no moves expected");
        assert!(deletions(&result).is_empty(), "no deletions expected");
        let adds = additions(&result);
        assert_eq!(adds.len(), 1, "expected exactly one addition, got {adds:#?}");
        assert!(
            adds[0]
                .new_content
                .iter()
                .any(|l| l.contains("fn build_default_router")),
            "addition should contain the new function signature"
        );

        // Negative: nothing from the original file's surviving content
        // should appear anywhere in the output.
        for needle in [
            "pub struct RequestRouter",
            "fallback: Option<Arc<dyn Handler>>",
            "impl RequestRouter",
            "pub fn dispatch",
            "self.routes.insert",
        ] {
            assert!(
                !appears_in_output(&result, needle),
                "unchanged content {needle:?} must not appear in the output"
            );
        }
    }

    // -----------------------------------------------------------------------
    // 3. Pure deletion (mirror of pure addition)
    // -----------------------------------------------------------------------

    #[test]
    fn pure_deletion_substantial_function_removed() {
        let preserved = "\
fn primary_workflow(input: &Input) -> Output {
    let validated = match validate(input) {
        Ok(v) => v,
        Err(e) => return Output::error(e),
    };
    let transformed = transform(validated);
    let enriched = enrich_with_metadata(transformed);
    persist(&enriched);
    Output::success(enriched)
}
";
        let removed = "\
fn lookup_user_settings(user_id: UserId) -> Settings {
    if let Some(cached) = SETTINGS_CACHE.get(&user_id) {
        return cached.clone();
    }
    let fresh = settings_db().fetch(user_id).unwrap_or_default();
    SETTINGS_CACHE.insert(user_id, fresh.clone());
    fresh
}
";
        let old = format!("{preserved}\n{removed}");
        let new = preserved;

        let result = diff_with_moves(&old, new);

        assert!(moves(&result).is_empty(), "no moves expected");
        assert!(additions(&result).is_empty(), "no additions expected");
        let dels = deletions(&result);
        assert_eq!(dels.len(), 1, "expected exactly one deletion");
        assert!(
            dels[0]
                .old_content
                .iter()
                .any(|l| l.contains("fn lookup_user_settings")),
            "deletion should contain the removed function"
        );

        // Negative: preserved function must not appear in the output.
        for needle in [
            "fn primary_workflow",
            "let validated = match validate",
            "enrich_with_metadata",
            "Output::success(enriched)",
        ] {
            assert!(
                !appears_in_output(&result, needle),
                "preserved function content {needle:?} must not appear in the output"
            );
        }
    }

    // -----------------------------------------------------------------------
    // 4. Swap of two distinct-size functions
    //    Per design intent, the LARGER acts as LCS anchor and must NOT be
    //    reported; only the SMALLER is reported as a move.
    // -----------------------------------------------------------------------

    #[test]
    fn function_swap_reports_only_the_smaller_block() {
        // Smaller: 4-line function.
        let smaller = "\
fn parse_iso8601_date(input: &str) -> Result<NaiveDate, DateParseError> {
    NaiveDate::parse_from_str(input, \"%Y-%m-%d\")
        .map_err(|_| DateParseError::Malformed(input.to_string()))
}
";
        // Larger: 14-line function with a distinct identity.  This is the
        // LCS anchor candidate.
        let larger = "\
fn render_dashboard_html(state: &DashboardState) -> String {
    let mut buf = String::with_capacity(8192);
    buf.push_str(\"<!doctype html>\\n<html>\\n\");
    buf.push_str(\"<head><title>Dashboard</title></head>\\n\");
    buf.push_str(\"<body>\\n\");
    for widget in &state.widgets {
        buf.push_str(\"<section class=\\\"widget\\\">\\n\");
        buf.push_str(&widget.render_inner());
        buf.push_str(\"</section>\\n\");
    }
    buf.push_str(\"<footer>generated by dashboard-renderer</footer>\\n\");
    buf.push_str(\"</body>\\n</html>\\n\");
    buf
}
";
        let old = format!("{smaller}\n{larger}");
        let new = format!("{larger}\n{smaller}");

        let result = diff_with_moves(&old, &new);

        // Positive: the smaller function should be reported as exactly one
        // move that contains the entire function.
        let mv = moves(&result);
        assert_eq!(
            mv.len(),
            1,
            "expected exactly one move (the smaller block); got {mv:#?}"
        );
        let m = mv[0];
        assert!(
            contains_substring_sequence(
                &m.new_lines,
                &[
                    "fn parse_iso8601_date",
                    "NaiveDate::parse_from_str",
                    ".map_err",
                ],
            ),
            "the move should contain the entire smaller function, got {m:#?}"
        );

        // Negative 1: the larger block is the LCS anchor.  None of its
        // distinctive lines should appear anywhere in the output.
        for needle in [
            "fn render_dashboard_html",
            "buf.push_str(\"<!doctype html>",
            "for widget in &state.widgets",
            "</footer>",
        ] {
            assert!(
                !appears_in_output(&result, needle),
                "anchor content {needle:?} must not appear in the output"
            );
        }

        // Negative 2: there must be no plain additions or deletions of
        // either function.  Everything is either the single move or absent.
        assert!(
            additions(&result).is_empty(),
            "swap of identical content must not produce additions, got {:#?}",
            additions(&result)
        );
        assert!(
            deletions(&result).is_empty(),
            "swap of identical content must not produce deletions, got {:#?}",
            deletions(&result)
        );
    }

    // -----------------------------------------------------------------------
    // 5. Move with indentation change: Python function from module to class
    //    The function body is the moved content.  `def main():` is the
    //    LCS anchor (identical in both files) and must not appear.
    // -----------------------------------------------------------------------

    #[test]
    fn move_python_function_into_class_with_indentation_change() {
        let old = "\
def fetch_user_profile(user_id):
    if not isinstance(user_id, int):
        raise TypeError(\"user_id must be int\")
    cache_key = f\"profile:{user_id}\"
    cached = cache.get(cache_key)
    if cached is not None:
        return cached
    profile = db.query(\"SELECT * FROM users WHERE id = ?\", user_id)
    cache.set(cache_key, profile, ttl=300)
    return profile


def main():
    user_id = parse_argv_user_id()
    profile = fetch_user_profile(user_id)
    print(profile)
";
        let new = "\
class UserService:
    def fetch_user_profile(self, user_id):
        if not isinstance(user_id, int):
            raise TypeError(\"user_id must be int\")
        cache_key = f\"profile:{user_id}\"
        cached = cache.get(cache_key)
        if cached is not None:
            return cached
        profile = db.query(\"SELECT * FROM users WHERE id = ?\", user_id)
        cache.set(cache_key, profile, ttl=300)
        return profile


def main():
    user_id = parse_argv_user_id()
    profile = fetch_user_profile(user_id)
    print(profile)
";
        let result = diff_with_moves(old, new);

        // Positive: the function body should appear as a single moved block.
        let mv = moves(&result);
        assert!(
            mv.iter().any(|m| contains_substring_sequence(
                &m.new_lines,
                &[
                    "cache_key = f",
                    "cached = cache.get(cache_key)",
                    "if cached is not None:",
                ],
            )),
            "function body should be a contiguous moved block, got {mv:#?}"
        );

        // Negative: `def main():` and its body are byte-identical between
        // old and new -- they are the LCS anchor and must not appear in
        // any DiffEntry.
        for needle in [
            "def main():",
            "user_id = parse_argv_user_id()",
            "print(profile)",
        ] {
            assert!(
                !appears_in_output(&result, needle),
                "unchanged main() content {needle:?} must not appear, got result {result:#?}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // 6. Identical content, different line endings -> no changes
    //    KNOWN-FAILING: raw diff pass does not normalise CRLF/LF, so the
    //    algorithm currently sees every line as different.
    // -----------------------------------------------------------------------

    #[test]
    fn crlf_lf_identical_content_produces_no_changes() {
        let lf = RUST_FILE;
        let crlf = lf.replace('\n', "\r\n");
        let result = diff_with_moves(lf, &crlf);
        assert!(
            result.is_empty(),
            "CRLF vs LF with otherwise identical content must produce zero entries; got {result:#?}"
        );
    }

    // -----------------------------------------------------------------------
    // 7. Move across CRLF/LF boundary
    //    Strict assertion: the result must match the LF/LF baseline
    //    exactly (same number of moves, same positions on the new side).
    //    KNOWN-FAILING with the current algorithm: CRLF/LF asymmetry
    //    inflates the deleted/added sets.
    // -----------------------------------------------------------------------

    #[test]
    fn move_across_crlf_lf_boundary_matches_lf_baseline() {
        let smaller = "\
fn cli_print_banner(version: &str) {
    println!(\"{}\", banner_for_version(version));
}
";
        let larger = "\
fn cli_run_main_loop(args: CliArgs) -> CliExit {
    let mut state = State::initialise(&args);
    while !state.should_terminate() {
        let event = state.next_event();
        let step = state.transition(event);
        if let Some(report) = step.report {
            state.emit_report(report);
        }
        state.advance_clock();
    }
    state.finalise()
}
";
        let lf_old = format!("{smaller}\n{larger}");
        let lf_new = format!("{larger}\n{smaller}");
        let crlf_old = lf_old.replace('\n', "\r\n");

        let baseline = diff_with_moves(&lf_old, &lf_new);
        let result = diff_with_moves(&crlf_old, &lf_new);

        assert_eq!(
            moves(&result).len(),
            moves(&baseline).len(),
            "CRLF/LF must not change the number of moves vs LF/LF baseline. \
             baseline={:#?}, result={:#?}",
            baseline,
            result
        );

        // The move's new-side position should be the same as in the LF baseline.
        let baseline_mv = moves(&baseline);
        let result_mv = moves(&result);
        assert!(
            !baseline_mv.is_empty(),
            "LF baseline should detect at least one move"
        );
        for (b, r) in baseline_mv.iter().zip(result_mv.iter()) {
            assert_eq!(
                b.new_range, r.new_range,
                "move new-side position should match baseline"
            );
        }

        // Negative: the larger anchor function must not appear in either result.
        for needle in [
            "fn cli_run_main_loop",
            "state.transition(event)",
            "state.finalise()",
        ] {
            assert!(
                !appears_in_output(&result, needle),
                "anchor content {needle:?} must not appear in the CRLF result"
            );
        }
    }

    // -----------------------------------------------------------------------
    // 8. Paragraph reorder in prose
    //    Three paragraphs of substantially different lengths.  The
    //    /shortest/ paragraph (C) moves to the front.  Per design intent,
    //    only C should be reported; the two longer paragraphs (A, B) form
    //    the LCS anchor.
    // -----------------------------------------------------------------------

    #[test]
    fn paragraph_reorder_in_prose_reports_only_smaller_block() {
        let para_a = "\
The first time I visited the old library, I was struck by the silence.
Dust motes drifted through shafts of afternoon light.  The librarian
glanced up from her ledger, nodded once, and returned to her work.
I felt, absurdly, that I had walked into a private chapel rather than
into any public space designed for ordinary use.  The high windows had
that quality some old buildings keep of seeming to be lit from within.";
        let para_b = "\
The catalogue followed a logic I never fully grasped.  Cards in long
wooden drawers, yellowed and dog-eared, threaded with handwritten
pencil cross-references.  Half a morning could vanish in pursuit of
one citation, and you would emerge with three other discoveries you
had not been looking for, which was, I suspect, the point.  Nothing
in that building's design suggested efficiency of any kind.";
        let para_c = "\
What I remember most clearly is the smell of leather and dust.
I would close my eyes between paragraphs and just breathe it in.";

        let old = format!("{para_a}\n\n{para_b}\n\n{para_c}\n");
        let new = format!("{para_c}\n\n{para_a}\n\n{para_b}\n");

        let result = diff_with_moves(&old, &new);

        // Positive: paragraph C is one contiguous move.
        let mv = moves(&result);
        assert_eq!(
            mv.len(),
            1,
            "expected exactly one move (paragraph C), got {mv:#?}"
        );
        assert!(
            contains_substring_sequence(
                &mv[0].new_lines,
                &[
                    "What I remember most clearly is the smell",
                    "I would close my eyes between paragraphs",
                ],
            ),
            "paragraph C should be a contiguous moved block"
        );

        // Negative: paragraphs A and B are the LCS anchor; no fragment of
        // them appears in the output.
        for needle in [
            "old library, I was struck by the silence",
            "Dust motes drifted",
            "catalogue followed a logic",
            "Cards in long",
            "Half a morning could vanish",
        ] {
            assert!(
                !appears_in_output(&result, needle),
                "anchor prose {needle:?} must not appear in the output"
            );
        }

        // No additions or deletions either.
        assert!(additions(&result).is_empty());
        assert!(deletions(&result).is_empty());
    }

    // -----------------------------------------------------------------------
    // 9. Move + unrelated addition and unrelated deletion
    //    Strong negatives: the function that stays unchanged must NOT
    //    appear anywhere in the output.
    // -----------------------------------------------------------------------

    #[test]
    fn move_with_unrelated_addition_and_deletion() {
        let anchor = "\
fn anchor_format_record(record: &Record, fmt: RecordFormat) -> String {
    let mut buf = String::with_capacity(256);
    record.write_header(&mut buf, fmt);
    for field in record.fields() {
        field.write_to(&mut buf, fmt);
    }
    record.write_footer(&mut buf, fmt);
    buf
}
";
        let small_move = "\
fn helper_format_currency(amount_cents: i64, currency: &str) -> String {
    format!(\"{}.{:02} {}\", amount_cents / 100, amount_cents % 100, currency)
}
";
        let removed = "\
fn helper_legacy_unused(payload: &OldPayload) -> LegacyOutput {
    let serialized = serialize_legacy(payload);
    LegacyOutput::from_bytes(serialized)
}
";
        let added = "\
fn helper_format_percentage(numerator: f64, denominator: f64) -> String {
    if denominator.abs() < f64::EPSILON {
        return String::from(\"n/a\");
    }
    format!(\"{:.2}%\", (numerator / denominator) * 100.0)
}
";
        let old = format!("{anchor}\n{small_move}\n{removed}");
        let new = format!("{small_move}\n{anchor}\n{added}");

        let result = diff_with_moves(&old, &new);

        // Positive 1: the small helper is detected as a move.
        assert!(
            moves(&result)
                .iter()
                .any(|m| m.new_lines.iter().any(|l| l.contains("fn helper_format_currency"))),
            "currency helper should be detected as a move"
        );

        // Positive 2: legacy helper is a deletion.
        assert!(
            deletions(&result)
                .iter()
                .any(|d| d.old_content.iter().any(|l| l.contains("fn helper_legacy_unused"))),
            "legacy helper should be a deletion"
        );

        // Positive 3: percentage helper is an addition.
        assert!(
            additions(&result)
                .iter()
                .any(|a| a.new_content.iter().any(|l| l.contains("fn helper_format_percentage"))),
            "percentage helper should be an addition"
        );

        // Negative: the anchor function is unchanged content.  None of its
        // distinctive lines may appear in any DiffEntry.
        for needle in [
            "fn anchor_format_record",
            "record.write_header",
            "for field in record.fields()",
            "record.write_footer",
        ] {
            assert!(
                !appears_in_output(&result, needle),
                "anchor content {needle:?} must not appear in the output"
            );
        }
    }

    // -----------------------------------------------------------------------
    // 10. Section comments inside a moved block (smaller block contains
    //     non-representative lines that should travel with it)
    // -----------------------------------------------------------------------

    #[test]
    fn section_comments_inside_smaller_moved_block() {
        // Smaller function that contains non-representative section
        // comments.  This will be the moved block.
        let smaller = "\
fn dispatch_request(req: &HttpRequest, ctx: &Ctx) -> HttpResponse {
    // ===== validate =====
    if !is_well_formed(req) {
        return HttpResponse::bad_request(\"malformed\");
    }
    // ===== authenticate =====
    let user = match authenticate_token(req.token()) {
        Some(u) => u,
        None => return HttpResponse::unauthorized(),
    };
    // ===== dispatch =====
    ctx.dispatch_for_user(req, &user)
}
";
        // Larger anchor function.
        let larger = "\
fn rebuild_search_index(store: &DocumentStore, opts: IndexOpts) -> IndexReport {
    let mut report = IndexReport::default();
    let documents = store.iter_documents();
    let analyzer = build_analyzer(&opts);
    for doc in documents {
        let tokens = analyzer.tokenize(&doc.body);
        for tok in tokens {
            report.observe_token(doc.id, &tok);
        }
        report.observe_document(doc.id);
    }
    report.finalise_under(&opts);
    report
}
";
        let old = format!("{smaller}\n{larger}");
        let new = format!("{larger}\n{smaller}");

        let result = diff_with_moves(&old, &new);

        // Positive: the smaller function is detected as a move, and its
        // section comments are preserved in the move's lines.
        let mv = moves(&result);
        assert_eq!(mv.len(), 1, "expected exactly one move, got {mv:#?}");
        let m = mv[0];
        assert!(
            m.new_lines.iter().any(|l| l.contains("fn dispatch_request")),
            "moved block should contain the dispatch_request signature"
        );
        let section_count = m
            .new_lines
            .iter()
            .filter(|l| l.contains("// ====="))
            .count();
        assert!(
            section_count >= 3,
            "moved block should include all 3 section comments, got {section_count} in {m:#?}"
        );

        // Negative: the larger anchor function does not appear.
        for needle in [
            "fn rebuild_search_index",
            "report.observe_token",
            "analyzer.tokenize",
            "report.finalise_under",
        ] {
            assert!(
                !appears_in_output(&result, needle),
                "anchor content {needle:?} must not appear"
            );
        }
    }

    // -----------------------------------------------------------------------
    // 11. Full rewrite is NOT a move
    // -----------------------------------------------------------------------

    #[test]
    fn full_rewrite_is_not_reported_as_move() {
        let old = "\
fn legacy_compute_score(input: &LegacyInput) -> LegacyScore {
    let raw = legacy_extract(input);
    let normalised = legacy_normalise(raw);
    LegacyScore::from(normalised)
}
";
        let new = "\
fn modern_evaluate_metric(input: &ModernInput) -> ModernMetric {
    let extracted = modern_extract(input);
    let weighted = modern_apply_weights(extracted);
    ModernMetric::build(weighted)
}
";
        let result = diff_with_moves(old, new);

        // Positive: no moves; the content is deleted and added.
        assert!(
            moves(&result).is_empty(),
            "an entirely rewritten function must not be reported as a move"
        );
        assert!(
            deletions(&result)
                .iter()
                .any(|d| d.old_content.iter().any(|l| l.contains("fn legacy_compute_score"))),
            "legacy function should appear as a deletion"
        );
        assert!(
            additions(&result)
                .iter()
                .any(|a| a.new_content.iter().any(|l| l.contains("fn modern_evaluate_metric"))),
            "modern function should appear as an addition"
        );

        // Negative: legacy content must not appear on the new side, and
        // modern content must not appear on the old side.
        for entry in &result {
            if let DiffEntry::Hunk(h) = entry {
                assert!(
                    !h.new_content.iter().any(|l| l.contains("legacy_extract")),
                    "legacy content must not leak into new_content"
                );
                assert!(
                    !h.old_content.iter().any(|l| l.contains("modern_extract")),
                    "modern content must not leak into old_content"
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // 12. Range metadata correctness for a known move
    //     Setup: smaller block in a context with a larger anchor.  Smaller
    //     block is the move; its ranges are exactly known.
    // -----------------------------------------------------------------------

    #[test]
    fn range_metadata_correctness_on_known_move() {
        // The smaller block: 4 lines.
        let smaller = "\
fn marker_helper_serialise_id(id: EntityId) -> String {
    let bytes = id.to_be_bytes();
    format!(\"id:{:032x}\", u128::from_be_bytes(bytes))
}";
        // The larger anchor block: 12 lines.
        let larger = "\
fn marker_anchor_walk_tree(root: &TreeNode, visitor: &mut dyn TreeVisitor) {
    visitor.enter_node(root);
    for child in root.children() {
        if visitor.should_recurse(child) {
            marker_anchor_walk_tree(child, visitor);
        } else {
            visitor.skip_subtree(child);
        }
    }
    visitor.leave_node(root);
}";

        // Old: smaller at lines 1..=4, blank at 5, larger at lines 6..=17.
        let old = format!("{smaller}\n\n{larger}\n");
        // New: larger at lines 1..=12, blank at 13, smaller at 14..=17.
        let new = format!("{larger}\n\n{smaller}\n");

        let result = diff_with_moves(&old, &new);

        // Exactly one move expected: the smaller block.
        let mv = moves(&result);
        assert_eq!(mv.len(), 1, "expected exactly one move, got {mv:#?}");
        let m = mv[0];

        assert!(
            m.new_lines.iter().any(|l| l.contains("fn marker_helper_serialise_id")),
            "the move should be the smaller helper"
        );

        // Ranges: smaller occupies old lines 1..5 and new lines 14..18.
        assert_eq!(m.old_range, LineRange::new(1, 5), "old range mismatch");
        assert_eq!(m.new_range, LineRange::new(14, 18), "new range mismatch");
        assert_eq!(m.old_lines.len(), m.old_range.len());
        assert_eq!(m.new_lines.len(), m.new_range.len());
        assert_eq!(m.old_lines.len(), m.new_lines.len());

        // Negative: the larger anchor must not appear anywhere.
        for needle in [
            "fn marker_anchor_walk_tree",
            "visitor.enter_node",
            "visitor.should_recurse",
            "visitor.leave_node",
        ] {
            assert!(
                !appears_in_output(&result, needle),
                "anchor content {needle:?} must not appear"
            );
        }
    }

    // -----------------------------------------------------------------------
    // 13. Empty old file
    // -----------------------------------------------------------------------

    #[test]
    fn empty_old_file_yields_single_addition() {
        let result = diff_with_moves("", RUST_FILE);
        assert!(moves(&result).is_empty());
        assert!(deletions(&result).is_empty());
        let adds = additions(&result);
        assert_eq!(adds.len(), 1, "expected one addition covering the entire new file");
        let line_count = RUST_FILE.lines().count();
        assert_eq!(
            adds[0].new_content.len(),
            line_count,
            "addition should cover every line of the new file"
        );
        assert!(
            adds[0]
                .new_content
                .iter()
                .any(|l| l.contains("pub struct RequestRouter")),
            "addition should contain the file content"
        );
    }

    // -----------------------------------------------------------------------
    // 14. Empty new file
    // -----------------------------------------------------------------------

    #[test]
    fn empty_new_file_yields_single_deletion() {
        let result = diff_with_moves(RUST_FILE, "");
        assert!(moves(&result).is_empty());
        assert!(additions(&result).is_empty());
        let dels = deletions(&result);
        assert_eq!(dels.len(), 1, "expected one deletion covering the entire old file");
        let line_count = RUST_FILE.lines().count();
        assert_eq!(
            dels[0].old_content.len(),
            line_count,
            "deletion should cover every line of the old file"
        );
    }

    // -----------------------------------------------------------------------
    // 15. Struct field block reorder
    //     The struct declaration and closing `}` are unchanged.  Field
    //     block reorders; we expect the smaller field block to be the move.
    //     The struct declaration line must not appear in output.
    // -----------------------------------------------------------------------

    #[test]
    fn struct_field_block_reorder() {
        let old = "\
pub struct ServiceConfig {
    pub listen_address: SocketAddr,
    pub max_connections: usize,
    pub request_timeout: Duration,
    pub idle_timeout: Duration,
    pub keep_alive_timeout: Duration,
    pub graceful_shutdown_timeout: Duration,
    pub enable_tls: bool,
    pub certificate_path: PathBuf,
    pub private_key_path: PathBuf,
}
";
        // Move the TLS block (3 fields) to before the connection settings.
        // The 6-field connection block is the larger anchor.
        let new = "\
pub struct ServiceConfig {
    pub enable_tls: bool,
    pub certificate_path: PathBuf,
    pub private_key_path: PathBuf,
    pub listen_address: SocketAddr,
    pub max_connections: usize,
    pub request_timeout: Duration,
    pub idle_timeout: Duration,
    pub keep_alive_timeout: Duration,
    pub graceful_shutdown_timeout: Duration,
}
";
        let result = diff_with_moves(old, new);

        let mv = moves(&result);
        assert!(!mv.is_empty(), "expected at least one move");
        let tls_moved = mv.iter().any(|m| {
            contains_substring_sequence(
                &m.new_lines,
                &[
                    "pub enable_tls: bool",
                    "pub certificate_path: PathBuf",
                    "pub private_key_path: PathBuf",
                ],
            )
        });
        assert!(
            tls_moved,
            "TLS field block should be detected as a contiguous move; got {mv:#?}"
        );

        // Negative: the unchanged struct declaration and the unchanged
        // larger connection block must not appear in any DiffEntry.
        for needle in [
            "pub struct ServiceConfig {",
            "pub listen_address: SocketAddr",
            "pub max_connections: usize",
            "pub request_timeout: Duration",
            "pub idle_timeout: Duration",
            "pub keep_alive_timeout: Duration",
        ] {
            assert!(
                !appears_in_output(&result, needle),
                "unchanged content {needle:?} must not appear"
            );
        }
    }

    // -----------------------------------------------------------------------
    // 16. Two similar smaller blocks each moved independently around
    //     larger anchor blocks.  Both pipelines should be detected as
    //     separate moves; their interior content must not cross-match.
    // -----------------------------------------------------------------------

    #[test]
    fn similar_smaller_blocks_each_moved_separately_around_anchors() {
        // Three larger anchor functions (~10 lines each) and two smaller
        // similar pipelines (~5 lines each).  In old, the pipelines sit
        // BETWEEN anchors; in new, they sit BEFORE the anchors they used
        // to follow.  The anchors are preserved as LCS.
        let anchor_one = "\
fn anchor_one_traverse_graph(root: &GraphNode, visitor: &mut dyn GraphVisitor) {
    visitor.enter(root);
    for edge in root.outgoing_edges() {
        let next = edge.target();
        if visitor.should_visit(next) {
            anchor_one_traverse_graph(next, visitor);
        }
    }
    visitor.leave(root);
}";
        let anchor_two = "\
fn anchor_two_compile_schema(input: &SchemaInput) -> CompiledSchema {
    let parsed = parse_schema_definition(input);
    let validated = validate_schema_shape(parsed);
    let resolved = resolve_schema_references(validated);
    let optimised = optimise_schema_layout(resolved);
    let baked = bake_schema_constants(optimised);
    CompiledSchema::seal(baked)
}";
        let anchor_three = "\
fn anchor_three_run_migration(steps: &[MigrationStep], db: &Database) -> MigrationReport {
    let mut report = MigrationReport::starting();
    for step in steps {
        match db.execute_migration_step(step) {
            Ok(metrics) => report.record_success(step, metrics),
            Err(e) => report.record_failure(step, e),
        }
    }
    report.finalise(db.now())
}";
        let pipeline_alpha = "\
fn pipeline_alpha_run(input: AlphaInput) -> AlphaOutput {
    record_metric(\"pipeline_alpha.start\");
    let prepared = alpha_specific_preparation(input);
    let processed = alpha_specific_processing(prepared);
    record_metric(\"pipeline_alpha.end\");
    AlphaOutput::from(processed)
}";
        let pipeline_beta = "\
fn pipeline_beta_run(input: BetaInput) -> BetaOutput {
    record_metric(\"pipeline_beta.start\");
    let prepared = beta_specific_preparation(input);
    let processed = beta_specific_processing(prepared);
    record_metric(\"pipeline_beta.end\");
    BetaOutput::from(processed)
}";

        // Old:   one, alpha, two, beta, three
        // New:   alpha, one, beta, two, three
        // LCS over the super-tokens: {one, two, three} (length: ~30 lines)
        // vs alternative {alpha, beta} (length: ~12 lines) -- LCS wins.
        // So pipelines are delete+add and become move candidates.
        let old = format!(
            "{anchor_one}\n\n{pipeline_alpha}\n\n{anchor_two}\n\n{pipeline_beta}\n\n{anchor_three}\n"
        );
        let new = format!(
            "{pipeline_alpha}\n\n{anchor_one}\n\n{pipeline_beta}\n\n{anchor_two}\n\n{anchor_three}\n"
        );

        let result = diff_with_moves(&old, &new);
        let mv = moves(&result);
        assert!(
            mv.len() >= 2,
            "expected at least two moves (alpha and beta pipelines), got {mv:#?}"
        );

        // Each move must keep its identity: alpha lines stay together,
        // beta lines stay together, and never cross.
        for m in &mv {
            let has_alpha_sig = m.new_lines.iter().any(|l| l.contains("fn pipeline_alpha_run"));
            let has_beta_sig = m.new_lines.iter().any(|l| l.contains("fn pipeline_beta_run"));
            let has_alpha_body = m.new_lines.iter().any(|l| l.contains("alpha_specific_processing"));
            let has_beta_body = m.new_lines.iter().any(|l| l.contains("beta_specific_processing"));

            if has_alpha_sig {
                assert!(has_alpha_body, "alpha signature must travel with alpha body, got {m:#?}");
                assert!(!has_beta_body, "alpha move must not contain beta body, got {m:#?}");
            }
            if has_beta_sig {
                assert!(has_beta_body, "beta signature must travel with beta body, got {m:#?}");
                assert!(!has_alpha_body, "beta move must not contain alpha body, got {m:#?}");
            }
        }

        // Negative: all three anchor functions must NOT appear in the output.
        for needle in [
            "fn anchor_one_traverse_graph",
            "visitor.enter(root)",
            "fn anchor_two_compile_schema",
            "optimise_schema_layout",
            "fn anchor_three_run_migration",
            "record_failure",
        ] {
            assert!(
                !appears_in_output(&result, needle),
                "anchor content {needle:?} must not appear in the output"
            );
        }
    }

    // -----------------------------------------------------------------------
    // 17. High alphanumeric threshold suppresses move detection.
    //     The relocated smaller block falls through to deletion+addition.
    //     The larger anchor remains LCS and stays out of the output.
    // -----------------------------------------------------------------------

    #[test]
    fn high_alphanumeric_threshold_suppresses_move_detection() {
        let smaller = "\
fn small_helper_emit_token(out: &mut Writer, tok: &Token) -> io::Result<()> {
    write!(out, \"{}\", tok.lexeme())?;
    write!(out, \"@{}\", tok.position())?;
    Ok(())
}
";
        let larger = "\
fn big_helper_render_document(doc: &Document, target: &mut Output) -> io::Result<()> {
    target.write_preamble(doc.metadata())?;
    for section in doc.sections() {
        target.begin_section(section.heading())?;
        for paragraph in section.paragraphs() {
            target.emit_paragraph(paragraph)?;
        }
        target.end_section()?;
    }
    target.write_postamble()?;
    Ok(())
}
";
        let old = format!("{smaller}\n{larger}");
        let new = format!("{larger}\n{smaller}");

        let cfg = MoveConfig {
            min_alphanumeric: 10_000,
        };
        let result = diff_with_moves_config(&old, &new, &cfg);

        // No move detected (threshold suppresses it).
        assert!(
            moves(&result).is_empty(),
            "high threshold must suppress move detection, got {:#?}",
            moves(&result)
        );

        // Positive: the smaller block, having been deleted+added by
        // imara-diff, falls through to a deletion AND an addition.
        assert!(
            deletions(&result)
                .iter()
                .any(|d| d.old_content.iter().any(|l| l.contains("fn small_helper_emit_token"))),
            "smaller helper should appear as a deletion when move is suppressed"
        );
        assert!(
            additions(&result)
                .iter()
                .any(|a| a.new_content.iter().any(|l| l.contains("fn small_helper_emit_token"))),
            "smaller helper should appear as an addition when move is suppressed"
        );

        // Negative: the larger anchor function is unchanged content and
        // must NOT appear in the output, regardless of move detection
        // being suppressed.
        for needle in [
            "fn big_helper_render_document",
            "target.write_preamble",
            "target.begin_section",
            "target.write_postamble",
        ] {
            assert!(
                !appears_in_output(&result, needle),
                "anchor content {needle:?} must not appear when move detection is suppressed"
            );
        }
    }

    // -----------------------------------------------------------------------
    // 18. Helper for per-line word highlights: sanity check.
    //     The current algorithm does not populate inner_word_diff, so the
    //     helper must return an empty Vec without panicking.
    // -----------------------------------------------------------------------

    #[test]
    fn line_highlight_helpers_return_empty_when_no_word_diff() {
        let hunk = LineHunk {
            old_range: LineRange::new(1, 2),
            new_range: LineRange::new(1, 2),
            old_content: vec!["fn alpha() -> i32 {".to_string()],
            new_content: vec!["fn beta() -> i32 {".to_string()],
            inner_word_diff: Vec::new(),
        };
        assert!(hunk.old_highlights_for_line(0).is_empty());
        assert!(hunk.new_highlights_for_line(0).is_empty());
        // Out of bounds index: empty, no panic.
        assert!(hunk.old_highlights_for_line(99).is_empty());
        assert!(hunk.new_highlights_for_line(99).is_empty());
    }
}
