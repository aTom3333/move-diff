use std::{collections::HashMap, fs, io, num::NonZeroUsize, path::Path};

use imara_diff::{Algorithm, BasicLineDiffPrinter, Diff, InternedInput, UnifiedDiffConfig};
use itertools::Itertools;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// A half-open range of 1-indexed line numbers [start, end).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineRange {
    /// First line of the range (1-indexed, inclusive).
    pub start: usize,
    /// One past the last line of the range (exclusive).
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

/// A single change between two versions of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Lines present only in the new file.
    Addition {
        /// Position in the new file.
        range: LineRange,
        /// The added lines (as they appear in the new file).
        lines: Vec<String>,
    },
    /// Lines present only in the old file.
    Deletion {
        /// Position in the old file.
        range: LineRange,
        /// The deleted lines (as they appear in the old file).
        lines: Vec<String>,
    },
    /// A contiguous block of lines that moved from one location to another.
    ///
    /// For pure moves the lines are identical (modulo whitespace normalization).
    /// `lines` holds the new-file version of each line.
    Move {
        /// Where the block was in the old file.
        old_range: LineRange,
        /// Where the block ended up in the new file.
        new_range: LineRange,
        /// The lines as they appear in the new file.
        lines: Vec<String>,
    },
}

/// Configuration for the move-detection algorithm.
#[derive(Debug, Clone)]
pub struct MoveConfig {
    /// Minimum number of alphanumeric characters a normalized line must contain
    /// to be considered "representative".  Non-representative lines (lone `}`,
    /// separator comments, blank lines, …) cannot form a move block on their
    /// own; they may only participate as part of a block that also contains at
    /// least one representative line.
    /// Default: 3 (same ballpark as git's `--color-moved`).
    pub min_alphanumeric: usize,
}

impl Default for MoveConfig {
    fn default() -> Self {
        Self {
            min_alphanumeric: 3,
        }
    }
}

/// Compute a diff between `old` and `new`, detecting moved line blocks in
/// addition to plain additions and deletions.
///
/// Lines are compared after trimming leading/trailing whitespace (including
/// `\r`), so CRLF/LF differences and indentation changes do not prevent a
/// move from being recognized.
///
/// The returned list is in an unspecified but deterministic order.
/// An empty vec means the two inputs are identical (or whitespace-equivalent).
pub fn diff_with_moves(old: &str, new: &str) -> Vec<Change> {
    diff_with_moves_config(old, new, &MoveConfig::default())
}

/// A maximal contiguous block of lines that appear on both the deleted and
/// added sides at this particular pairing.  Indices are into the flat
/// `deleted` / `added` vecs, not file line numbers.
struct CandidateBlock {
    deleted_start: usize,
    added_start: usize,
    len: NonZeroUsize,
}

/// Given that `(deleted[deleted_start], added[added_start])` is a genuine block
/// start (not interior to a longer block), extend the block forward for as long
/// as lines match and file line numbers remain consecutive on both sides.
///
/// Returns `None` only when the starting lines themselves differ in content,
/// which should not happen in practice because callers check via the index map.
fn compute_candidate_block(
    deleted: &[(usize, &str)],
    added: &[(usize, &str)],
    deleted_start: usize,
    added_start: usize,
    config: &MoveConfig,
) -> Option<CandidateBlock> {
    let len = deleted[deleted_start..]
        .iter()
        .zip(added[added_start..].iter())
        // Use .scan to carry the previous line numbers forward, so we can check
        // file-line consecutiveness without reaching back into the slices by index.
        .scan(
            None::<(usize, usize)>,
            |prev_line_nos, (&(deleted_line_no, deleted_line), &(added_line_no, added_line))| {
                let is_match = deleted_line == added_line
                    && prev_line_nos.map_or(true, |(prev_deleted_no, prev_added_no)| {
                        deleted_line_no == prev_deleted_no + 1 && added_line_no == prev_added_no + 1
                    });
                *prev_line_nos = Some((deleted_line_no, added_line_no));
                Some(is_match)
            },
        )
        .take_while(|&is_match| is_match)
        .count();

    NonZeroUsize::new(len).map(|len| CandidateBlock {
        deleted_start,
        added_start,
        len,
    })
}

/// Build the list of candidate move blocks from the flat deleted and added line
/// lists and the content index.
///
/// For each (deleted_idx, added_idx) pair whose content matches, we only
/// generate a candidate when it is a genuine block *start* -- i.e. it cannot
/// be an interior position of a block that would already be generated from
/// (deleted_idx - 1, added_idx - 1).  A pair is interior when all of the
/// following hold:
///   - both indices have a predecessor,
///   - the predecessor lines have equal content, AND
///   - the file line numbers are consecutive on both sides.
/// Skipping interior pairs eliminates all redundant sub-block candidates and
/// greatly reduces the number of calls to `compute_candidate_block` in practice.
///
/// NOTE: this does NOT filter on whether the anchor line is representative
/// (e.g. not a lone `}` or blank line).  That check is deferred to the
/// selection pass, where we discard blocks that contain no representative line
/// at all.  This means a non-representative line can legitimately *start* a
/// block as long as the block as a whole qualifies.
///
/// Worst case: if N deleted lines and N added lines are all identical but none
/// are file-consecutive with each other, every pair is a genuine block start
/// and we generate N² length-1 candidates.  A future improvement could replace
/// this enumeration with a generalised suffix array over integer-encoded lines
/// (with unique sentinel values at hunk boundaries to enforce contiguity), which
/// finds all maximal common blocks in O(N log N).
fn enumerate_candidate_blocks<'a>(
    deleted: &[(usize, &'a str)],
    added: &[(usize, &'a str)],
    content_to_added_pos: &HashMap<&'a str, Vec<usize>>,
    config: &MoveConfig,
) -> Vec<CandidateBlock> {
    let mut candidates = Vec::new();

    for (deleted_idx, (deleted_line_no, deleted_line)) in deleted.iter().enumerate() {
        let Some(matching_added_positions) = content_to_added_pos.get(deleted_line) else {
            continue;
        };
        for &added_idx in matching_added_positions {
            let is_interior = deleted_idx > 0 && added_idx > 0 && {
                let (prev_deleted_line_no, prev_deleted_line) = deleted[deleted_idx - 1];
                let (prev_added_line_no, prev_added_line) = added[added_idx - 1];
                let (added_line_no, _) = added[added_idx];
                prev_deleted_line == prev_added_line
                    && *deleted_line_no == prev_deleted_line_no + 1
                    && added_line_no == prev_added_line_no + 1
            };
            if !is_interior {
                if let Some(candidate) =
                    compute_candidate_block(deleted, added, deleted_idx, added_idx, &config)
                {
                    candidates.push(candidate);
                }
            }
        }
    }

    candidates
}

/// Like [`diff_with_moves`] but with explicit configuration.
pub fn diff_with_moves_config(old: &str, new: &str, config: &MoveConfig) -> Vec<Change> {
    use imara_diff::{sources, Algorithm, Diff, InternedInput};
    // TODO Have my own TokenSource to ignroe line ending in diff
    // Phase 1: raw diff is computed with non normalized lines
    let input = InternedInput::new(sources::lines(old), sources::lines(new));
    let diff = Diff::compute(Algorithm::Histogram, &input);

    // Phase 2: Added and removed lines are noralized and put into a map
    let deleted: Vec<_> = old
        .lines()
        .enumerate()
        .filter(|(idx, line)| diff.is_removed(*idx as u32))
        .map(|(idx, line)| (idx, line.trim()))
        .collect();

    let new_lines: Vec<_> = new.lines().collect();
    let added: Vec<_> = new_lines
        .iter()
        .enumerate()
        .filter(|(idx, line)| diff.is_added(*idx as u32))
        .map(|(idx, line)| (idx, line.trim()))
        .collect();

    // Build an index from normalized content to all positions in `added`.
    // Values are indices into `added`, not file line numbers.
    let content_to_added_pos = {
        let mut map: HashMap<&str, Vec<usize>> = HashMap::new();
        for (added_idx, (_, content)) in added.iter().enumerate() {
            map.entry(*content).or_default().push(added_idx);
        }
        map
    };

    let mut block_candidates =
        enumerate_candidate_blocks(&deleted, &added, &content_to_added_pos, &config);
    #[cfg(test)]
    eprintln!("[DBG] deleted={} added={} candidates={}", deleted.len(), added.len(), block_candidates.len());
    #[cfg(test)] {
        for (i, (pos, content)) in deleted.iter().enumerate() {
            eprintln!("[DBG]  deleted[{}]: pos={} content={:?}", i, pos, content);
        }
        for (i, (pos, content)) in added.iter().enumerate() {
            eprintln!("[DBG]  added[{}]: pos={} content={:?}", i, pos, content);
        }
    }
    #[cfg(test)]
    for (i, c) in block_candidates.iter().enumerate() {
        eprintln!("[DBG]  candidate[{}]: del_start={} add_start={} len={}", i, c.deleted_start, c.added_start, c.len);
    }
    block_candidates.sort_by(|lhs, rhs| rhs.len.cmp(&lhs.len));

    let mut deleted_used = Vec::new();
    deleted_used.resize(deleted.len(), false);
    let mut added_used = Vec::new();
    added_used.resize(added.len(), false);

    let mut results = Vec::new();
    for candidate in block_candidates.iter() {
        let free = deleted_used[candidate.deleted_start..]
            .iter()
            .zip(added_used[candidate.added_start..].iter())
            .take(candidate.len.into())
            .all(|(used_deleted, used_added)| !used_deleted && !used_added);

        if !free {
            continue;
        }

        // Skip blocks with no representative line (all lines below the alphanumeric threshold).
        // Such blocks are not eligible to form a move on their own; their lines will fall
        // through to plain additions/deletions below.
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

        // mark as used
        deleted_used[candidate.deleted_start..]
            .iter_mut()
            .zip(added_used[candidate.added_start..].iter_mut())
            .take(candidate.len.into())
            .for_each(|(d_used, a_used)| {
                *a_used = true;
                *d_used = true;
            });

        // Register the block as a move
        let old_line_idx = deleted[candidate.deleted_start].0;
        let new_line_idx = added[candidate.added_start].0;
        let line_count: usize = candidate.len.into();
        results.push(Change::Move {
            old_range: LineRange {
                start: old_line_idx + 1,
                end: old_line_idx + line_count + 1,
            },
            new_range: LineRange {
                start: new_line_idx + 1,
                end: new_line_idx + line_count + 1,
            },
            lines: new_lines[new_line_idx..]
                .iter()
                .take(line_count)
                .map(|l| l.to_string())
                .collect(),
        });
    }

    for chunk in deleted
        .iter()
        .zip(deleted_used.iter())
        .enumerate()
        .filter(|(_, (_, used))| !**used)
        .group_by(|(idx, (line, _))| line.0 as isize - *idx as isize)
        .into_iter()
        .map(|(_, group)| group.collect::<Vec<_>>())
    {
        let first = chunk.first().unwrap();
        let last = chunk.last().unwrap();
        let start_idx = first.1 .0 .0;
        let end_idx = last.1 .0 .0 + 1;
        let lines: Vec<String> = chunk
            .iter()
            .map(|(_, ((idx, _), _))| old.lines().nth(*idx).unwrap().to_string())
            .collect();
        results.push(Change::Deletion {
            range: LineRange {
                start: start_idx + 1,
                end: end_idx + 1,
            },
            lines,
        });
    }

    for chunk in added
        .iter()
        .zip(added_used.iter())
        .enumerate()
        .filter(|(_, (_, used))| !**used)
        .group_by(|(idx, (line, _))| line.0 as isize - *idx as isize)
        .into_iter()
        .map(|(_, group)| group.collect::<Vec<_>>())
    {
        let first = chunk.first().unwrap();
        let last = chunk.last().unwrap();
        let start_idx = first.1 .0 .0;
        let end_idx = last.1 .0 .0 + 1;
        let lines: Vec<String> = chunk
            .iter()
            .map(|(_, ((idx, _), _))| new_lines[*idx].to_string())
            .collect();
        results.push(Change::Addition {
            range: LineRange {
                start: start_idx + 1,
                end: end_idx + 1,
            },
            lines,
        });
    }

    results
}

// ---------------------------------------------------------------------------
// Legacy helper (kept for the binary)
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
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Small helpers
    // -----------------------------------------------------------------------

    /// Collect all Move changes from a result.
    fn moves(changes: &[Change]) -> Vec<&Change> {
        changes
            .iter()
            .filter(|c| matches!(c, Change::Move { .. }))
            .collect()
    }

    /// Collect all Addition changes.
    fn additions(changes: &[Change]) -> Vec<&Change> {
        changes
            .iter()
            .filter(|c| matches!(c, Change::Addition { .. }))
            .collect()
    }

    /// Collect all Deletion changes.
    fn deletions(changes: &[Change]) -> Vec<&Change> {
        changes
            .iter()
            .filter(|c| matches!(c, Change::Deletion { .. }))
            .collect()
    }

    fn join(lines: &[&str]) -> String {
        lines.join("\n")
    }

    // -----------------------------------------------------------------------
    // 1. No change
    // -----------------------------------------------------------------------

    #[test]
    fn test_no_change_empty() {
        let result = diff_with_moves("", "");
        assert!(
            result.is_empty(),
            "identical empty files should produce no changes"
        );
    }

    #[test]
    fn test_no_change_identical() {
        let src = join(&["fn foo() {", "    let x = 1;", "    x + 1", "}"]);
        let result = diff_with_moves(&src, &src);
        assert!(
            result.is_empty(),
            "identical files should produce no changes"
        );
    }

    #[test]
    fn test_no_change_crlf_vs_lf_identical() {
        // Same content, one side uses CRLF, other LF -- should be treated as
        // identical after normalization.
        let lf = "fn foo() {\n    let x = 1;\n}\n";
        let crlf = "fn foo() {\r\n    let x = 1;\r\n}\r\n";
        let result = diff_with_moves(lf, crlf);
        assert!(
            result.is_empty(),
            "CRLF vs LF with otherwise identical content should produce no changes"
        );
    }

    // -----------------------------------------------------------------------
    // 2. Pure addition
    // -----------------------------------------------------------------------

    #[test]
    fn test_pure_addition() {
        let old = join(&["fn foo() {", "    1", "}"]);
        let new = join(&["fn foo() {", "    1", "}", "", "fn bar() {", "    2", "}"]);
        let result = diff_with_moves(&old, &new);
        assert!(moves(&result).is_empty(), "no moves expected");
        assert!(deletions(&result).is_empty(), "no deletions expected");
        let adds = additions(&result);
        assert_eq!(adds.len(), 1);
        if let Change::Addition { lines, .. } = adds[0] {
            assert!(lines.iter().any(|l| l.contains("fn bar")));
        }
    }

    // -----------------------------------------------------------------------
    // 3. Pure deletion
    // -----------------------------------------------------------------------

    #[test]
    fn test_pure_deletion() {
        let old = join(&["fn foo() {", "    1", "}", "", "fn bar() {", "    2", "}"]);
        let new = join(&["fn foo() {", "    1", "}"]);
        let result = diff_with_moves(&old, &new);
        assert!(moves(&result).is_empty(), "no moves expected");
        assert!(additions(&result).is_empty(), "no additions expected");
        let dels = deletions(&result);
        assert_eq!(dels.len(), 1);
        if let Change::Deletion { lines, .. } = dels[0] {
            assert!(lines.iter().any(|l| l.contains("fn bar")));
        }
    }

    // -----------------------------------------------------------------------
    // 4. Simple move -- function reordered in a file
    // -----------------------------------------------------------------------

    #[test]
    fn test_simple_move_function() {
        // Old: foo then bar.  New: bar then foo.
        let old = join(&[
            "fn foo() {",
            "    let x = 1;",
            "    x",
            "}",
            "",
            "fn bar() {",
            "    let y = 2;",
            "    y",
            "}",
        ]);
        let new = join(&[
            "fn bar() {",
            "    let y = 2;",
            "    y",
            "}",
            "",
            "fn foo() {",
            "    let x = 1;",
            "    x",
            "}",
        ]);
        let result = diff_with_moves(&old, &new);
        // We expect at least one move and no plain deletions/additions of the
        // function bodies.
        assert!(!moves(&result).is_empty(), "expected at least one move");
        // All lines of both functions should be accounted for as moves.
        let moved_lines: Vec<&str> = moves(&result)
            .iter()
            .flat_map(|c| {
                if let Change::Move { lines, .. } = c {
                    lines.iter().map(|s| s.as_str()).collect::<Vec<_>>()
                } else {
                    vec![]
                }
            })
            .collect();
        assert!(moved_lines.iter().any(|l| l.contains("fn foo")));
        assert!(moved_lines.iter().any(|l| l.contains("fn bar")));
    }

    // -----------------------------------------------------------------------
    // 5. Move with whitespace difference (indentation change)
    // -----------------------------------------------------------------------

    #[test]
    fn test_move_with_indentation_change() {
        // A block that was at top level is now inside a module -- indentation
        // increases, but content is otherwise the same.
        let old = join(&[
            "fn helper() {",
            "    let val = compute();",
            "    val * 2",
            "}",
            "",
            "fn main() {",
            "    println!(\"hello\");",
            "}",
        ]);
        let new = join(&[
            "fn main() {",
            "    println!(\"hello\");",
            "}",
            "",
            "mod inner {",
            "    fn helper() {",
            "        let val = compute();",
            "        val * 2",
            "    }",
            "}",
        ]);
        let result = diff_with_moves(&old, &new);
        let moved_lines: Vec<&str> = moves(&result)
            .iter()
            .flat_map(|c| {
                if let Change::Move { lines, .. } = c {
                    lines.iter().map(|s| s.as_str()).collect::<Vec<_>>()
                } else {
                    vec![]
                }
            })
            .collect();
        assert!(
            moved_lines.iter().any(|l| l.contains("fn helper")),
            "helper function should be detected as moved even though indentation changed"
        );
    }

    // -----------------------------------------------------------------------
    // 6. Move with CRLF -> LF change
    // -----------------------------------------------------------------------

    #[test]
    fn test_move_crlf_to_lf() {
        // Old file uses CRLF; new file uses LF but also reorders the blocks.
        let old =
            "fn alpha() {\r\n    do_something();\r\n}\r\nfn beta() {\r\n    do_other();\r\n}\r\n";
        let new = "fn beta() {\n    do_other();\n}\nfn alpha() {\n    do_something();\n}\n";
        let result = diff_with_moves(old, new);
        assert!(
            !moves(&result).is_empty(),
            "move should be detected across CRLF/LF boundary"
        );
    }

    // -----------------------------------------------------------------------
    // 7. Multiple independent moves
    // -----------------------------------------------------------------------

    #[test]
    fn test_multiple_independent_moves() {
        // Three functions; bbb stays in the middle; aaa and ccc swap.
        // imara-diff will see aaa and ccc as changed; bbb is unchanged.
        // Exactly those two should be reported as moves.
        let old = join(&[
            "fn aaa() { let a = 1; a }",
            "fn bbb() { let b = 2; b }",
            "fn ccc() { let c = 3; c }",
        ]);
        let new = join(&[
            "fn ccc() { let c = 3; c }",
            "fn bbb() { let b = 2; b }",
            "fn aaa() { let a = 1; a }",
        ]);
        let result = diff_with_moves(&old, &new);
        let mv = moves(&result);
        assert!(
            mv.len() >= 2,
            "both aaa and ccc should be detected as moved"
        );
        // Verify the right lines end up in the moves, not cross-matched.
        let has_aaa = mv.iter().any(|c| {
            if let Change::Move { lines, .. } = c {
                lines.iter().any(|l| l.contains("aaa"))
            } else {
                false
            }
        });
        let has_ccc = mv.iter().any(|c| {
            if let Change::Move { lines, .. } = c {
                lines.iter().any(|l| l.contains("ccc"))
            } else {
                false
            }
        });
        assert!(has_aaa, "aaa should be its own move");
        assert!(has_ccc, "ccc should be its own move");
        // bbb was not changed so should not appear in any move or addition/deletion.
        let bbb_in_change = result.iter().any(|c| match c {
            Change::Move { lines, .. }
            | Change::Addition { lines, .. }
            | Change::Deletion { lines, .. } => lines.iter().any(|l| l.contains("bbb")),
        });
        assert!(
            !bbb_in_change,
            "bbb did not move and should not appear in any change"
        );
    }

    // -----------------------------------------------------------------------
    // 8. Move of a multi-line block (block grouping)
    // -----------------------------------------------------------------------

    #[test]
    fn test_multiline_block_move() {
        // standalone (2 lines) moves from the bottom to the top.
        // The struct+impl block (9 lines) stays together.
        // The smaller block -- standalone -- is the one that will be detected
        // as a move; the struct+impl block is the larger side and may be
        // reported as deletion+addition or as the other half of the move,
        // depending on which side imara considers changed.  We only assert
        // that standalone is detected as a move; we don't assert on struct
        // since it's the bigger piece and the algorithm is not required to
        // choose it as the move side.
        let old = join(&[
            "struct Foo {",
            "    x: i32,",
            "    y: i32,",
            "}",
            "",
            "impl Foo {",
            "    fn new(x: i32, y: i32) -> Self {",
            "        Foo { x, y }",
            "    }",
            "}",
            "",
            "fn standalone() {",
            "    println!(\"standalone\");",
            "}",
        ]);
        let new = join(&[
            "fn standalone() {",
            "    println!(\"standalone\");",
            "}",
            "",
            "struct Foo {",
            "    x: i32,",
            "    y: i32,",
            "}",
            "",
            "impl Foo {",
            "    fn new(x: i32, y: i32) -> Self {",
            "        Foo { x, y }",
            "    }",
            "}",
        ]);
        let result = diff_with_moves(&old, &new);
        let moved_lines: Vec<&str> = moves(&result)
            .iter()
            .flat_map(|c| {
                if let Change::Move { lines, .. } = c {
                    lines.iter().map(|s| s.as_str()).collect::<Vec<_>>()
                } else {
                    vec![]
                }
            })
            .collect();
        // The small block (standalone) must be detected as moved.
        assert!(
            moved_lines.iter().any(|l| l.contains("fn standalone")),
            "standalone function should be detected as moved"
        );
        // All lines must be accounted for: no line should silently disappear.
        let all_output_lines: Vec<&str> = result
            .iter()
            .flat_map(|c| match c {
                Change::Move { lines, .. }
                | Change::Addition { lines, .. }
                | Change::Deletion { lines, .. } => {
                    lines.iter().map(|s| s.as_str()).collect::<Vec<_>>()
                }
            })
            .collect();
        assert!(
            all_output_lines.iter().any(|l| l.contains("struct Foo")),
            "struct Foo lines must appear somewhere in the output"
        );
    }

    // -----------------------------------------------------------------------
    // 9. Duplicate line content: two blocks each containing identical lines
    //    must be grouped by their neighbors, not cross-matched.
    // -----------------------------------------------------------------------

    #[test]
    fn test_duplicate_lines_grouped_correctly() {
        // Both block A and block B contain `    return nil;`.
        // When both blocks are moved, those lines must stay with their
        // respective blocks.
        let old = join(&[
            "fn block_a() {",
            "    if cond_a {",
            "        do_a();",
            "        return nil;", // <-- duplicate
            "    }",
            "}",
            "",
            "fn block_b() {",
            "    if cond_b {",
            "        do_b();",
            "        return nil;", // <-- duplicate
            "    }",
            "}",
            "",
            "fn anchor() {",
            "    stay();",
            "}",
        ]);
        let new = join(&[
            "fn anchor() {",
            "    stay();",
            "}",
            "",
            "fn block_a() {",
            "    if cond_a {",
            "        do_a();",
            "        return nil;",
            "    }",
            "}",
            "",
            "fn block_b() {",
            "    if cond_b {",
            "        do_b();",
            "        return nil;",
            "    }",
            "}",
        ]);
        let result = diff_with_moves(&old, &new);
        let mv = moves(&result);
        assert!(
            mv.len() >= 2,
            "both block_a and block_b should each be a separate move"
        );
        // Verify each move contains the right anchoring representative line.
        let has_a = mv.iter().any(|c| {
            if let Change::Move { lines, .. } = c {
                lines.iter().any(|l| l.contains("block_a"))
            } else {
                false
            }
        });
        let has_b = mv.iter().any(|c| {
            if let Change::Move { lines, .. } = c {
                lines.iter().any(|l| l.contains("block_b"))
            } else {
                false
            }
        });
        assert!(has_a, "block_a should be its own move group");
        assert!(has_b, "block_b should be its own move group");
    }

    // -----------------------------------------------------------------------
    // 10. Move + unrelated addition and deletion
    // -----------------------------------------------------------------------

    #[test]
    fn test_move_with_surrounding_edits() {
        let old = join(&[
            "fn mover() {",
            "    let result = compute();",
            "    result",
            "}",
            "",
            "fn unchanged() {",
            "    42",
            "}",
            "",
            "fn to_be_deleted() {",
            "    old_logic();",
            "}",
        ]);
        let new = join(&[
            "fn unchanged() {",
            "    42",
            "}",
            "",
            "fn mover() {",
            "    let result = compute();",
            "    result",
            "}",
            "",
            "fn brand_new() {",
            "    new_logic();",
            "}",
        ]);
        let result = diff_with_moves(&old, &new);
        assert!(
            !moves(&result).is_empty(),
            "mover() should be detected as moved"
        );
        assert!(
            !additions(&result).is_empty(),
            "brand_new() should be an addition"
        );
        assert!(
            !deletions(&result).is_empty(),
            "to_be_deleted() should be a deletion"
        );
    }

    // -----------------------------------------------------------------------
    // 11. Non-representative lines do NOT form a move block on their own
    // -----------------------------------------------------------------------

    #[test]
    fn test_non_representative_lines_not_standalone_move() {
        // foo and bar swap positions, with a separator comment between them
        // that also moves.  The separator alone must NOT form its own Move
        // (it has no representative content on its own).  However, foo and
        // bar themselves ARE representative and should each be detected as
        // a move (they're single-line functions that fit in one line, so each
        // is a length-1 block move).
        let old = join(&[
            "fn foo() { let x = 1; x }",
            "// -----------------------",
            "fn bar() { let y = 2; y }",
        ]);
        let new = join(&[
            "fn bar() { let y = 2; y }",
            "// -----------------------",
            "fn foo() { let x = 1; x }",
        ]);
        let result = diff_with_moves(&old, &new);
        // The separator line alone must NOT be its own Move.
        let separator_only_move = moves(&result).iter().any(|c| {
            if let Change::Move { lines, .. } = c {
                lines.len() == 1 && lines[0].contains("---")
            } else {
                false
            }
        });
        assert!(
            !separator_only_move,
            "separator-only line should not form a standalone move"
        );
        // foo and bar must each appear somewhere in the output (move or
        // addition/deletion -- either is fine; they must not be silently dropped).
        let all_lines: Vec<&str> = result
            .iter()
            .flat_map(|c| match c {
                Change::Move { lines, .. }
                | Change::Addition { lines, .. }
                | Change::Deletion { lines, .. } => {
                    lines.iter().map(|s| s.as_str()).collect::<Vec<_>>()
                }
            })
            .collect();
        assert!(
            all_lines.iter().any(|l| l.contains("fn foo")),
            "fn foo must appear in the output"
        );
        assert!(
            all_lines.iter().any(|l| l.contains("fn bar")),
            "fn bar must appear in the output"
        );
    }

    // -----------------------------------------------------------------------
    // 12. Non-representative lines CAN be part of a larger move block
    // -----------------------------------------------------------------------

    #[test]
    fn test_non_representative_lines_inside_move_block() {
        // A function that has a separator comment inside it: the whole thing
        // (including the comment line) should be reported as a single move.
        let old = join(&[
            "fn compute() {",
            "    let a = heavy_work();",
            "    // -----",
            "    let b = more_work();",
            "    a + b",
            "}",
            "",
            "fn other() {",
            "    placeholder();",
            "}",
        ]);
        let new = join(&[
            "fn other() {",
            "    placeholder();",
            "}",
            "",
            "fn compute() {",
            "    let a = heavy_work();",
            "    // -----",
            "    let b = more_work();",
            "    a + b",
            "}",
        ]);
        let result = diff_with_moves(&old, &new);
        let mv = moves(&result);
        assert!(!mv.is_empty(), "compute() should be detected as a move");
        let compute_move = mv.iter().find(|c| {
            if let Change::Move { lines, .. } = c {
                lines.iter().any(|l| l.contains("fn compute"))
            } else {
                false
            }
        });
        assert!(compute_move.is_some(), "compute() move should be present");
        if let Some(Change::Move { lines, .. }) = compute_move {
            assert!(
                lines.iter().any(|l| l.contains("-----")),
                "the separator comment should be included in the move block"
            );
        }
    }

    // -----------------------------------------------------------------------
    // 13. Non-representative lines at the START/END of a move block
    //     (once a representative anchor is found, expand outward)
    // -----------------------------------------------------------------------

    #[test]
    fn test_non_representative_at_block_boundaries() {
        // A block starting with `{` and ending with `}` (both non-rep) around
        // representative lines -- the whole thing should be one move.
        let old = join(&[
            "fn mover() {",
            "    do_important_work();",
            "    finalize();",
            "}",
            "fn stayer() {",
            "    stay_here();",
            "}",
        ]);
        let new = join(&[
            "fn stayer() {",
            "    stay_here();",
            "}",
            "fn mover() {",
            "    do_important_work();",
            "    finalize();",
            "}",
        ]);
        let result = diff_with_moves(&old, &new);
        let mv = moves(&result);
        assert!(!mv.is_empty(), "mover() block should be detected as moved");
        if let Some(Change::Move {
            lines,
            old_range,
            new_range,
        }) = mv.iter().find(|c| {
            if let Change::Move { lines, .. } = c {
                lines.iter().any(|l| l.contains("fn mover"))
            } else {
                false
            }
        }) {
            // The block should include the closing `}`.
            assert!(
                lines.last().map(|l| l.trim()) == Some("}"),
                "closing brace should be included in the move block"
            );
            assert_eq!(lines.len(), old_range.len());
            assert_eq!(lines.len(), new_range.len());
        } else {
            panic!("mover() move not found");
        }
    }

    // -----------------------------------------------------------------------
    // 14. Lone closing braces / typical non-representative lines not moved
    // -----------------------------------------------------------------------

    #[test]
    fn test_lone_brace_not_a_move() {
        // Adding a new block that has `}` (deleted elsewhere) -- but the `}`
        // is just coincidental; there is no real block move.
        let old = join(&["fn old_func() {", "    old_body();", "}"]);
        let new = join(&["fn new_func() {", "    new_body();", "}"]);
        // Everything changed: this is a rename+rewrite, not a move.
        let result = diff_with_moves(&old, &new);
        assert!(
            moves(&result).is_empty(),
            "a full rewrite should not be detected as a move"
        );
        // But the lines must still be reported as deletion + addition,
        // not silently dropped.
        assert!(
            !deletions(&result).is_empty(),
            "old_func lines should appear as deletions"
        );
        assert!(
            !additions(&result).is_empty(),
            "new_func lines should appear as additions"
        );
    }

    // -----------------------------------------------------------------------
    // 15. Range metadata correctness
    // -----------------------------------------------------------------------

    #[test]
    fn test_move_range_correctness() {
        // A two-line function moved from position 1-2 to position 4-5.
        let old = join(&[
            "fn moved() { do_work(); }",
            "fn stayed_1() { one(); }",
            "fn stayed_2() { two(); }",
        ]);
        let new = join(&[
            "fn stayed_1() { one(); }",
            "fn stayed_2() { two(); }",
            "fn moved() { do_work(); }",
        ]);
        let result = diff_with_moves(&old, &new);
        let mv = moves(&result);
        assert_eq!(mv.len(), 1, "exactly one move expected");
        if let Change::Move {
            old_range,
            new_range,
            lines,
        } = &mv[0]
        {
            assert_eq!(old_range.start, 1, "old start should be line 1");
            assert_eq!(old_range.end, 2, "old end should be line 2 (exclusive)");
            assert_eq!(new_range.start, 3, "new start should be line 3");
            assert_eq!(new_range.end, 4, "new end should be line 4 (exclusive)");
            assert_eq!(lines.len(), 1);
            assert!(lines[0].contains("fn moved"));
        }
    }

    // -----------------------------------------------------------------------
    // 16. Interleaved duplicate lines stress test
    // -----------------------------------------------------------------------

    #[test]
    fn test_interleaved_duplicates() {
        // Two blocks, each containing the same set of lines, moved as units.
        // The grouping (streak) logic must keep them separate.
        let old = join(&[
            "fn process_alpha() {",
            "    validate(input);",
            "    transform(input);",
            "    submit(input);",
            "}",
            "fn process_beta() {",
            "    validate(input);",
            "    transform(input);",
            "    submit(input);",
            "}",
            "fn router() {",
            "    route();",
            "}",
        ]);
        let new = join(&[
            "fn router() {",
            "    route();",
            "}",
            "fn process_alpha() {",
            "    validate(input);",
            "    transform(input);",
            "    submit(input);",
            "}",
            "fn process_beta() {",
            "    validate(input);",
            "    transform(input);",
            "    submit(input);",
            "}",
        ]);
        let result = diff_with_moves(&old, &new);
        let mv = moves(&result);
        assert!(
            mv.len() >= 2,
            "process_alpha and process_beta should each be separate moves"
        );
    }

    // -----------------------------------------------------------------------
    // 17. Empty old file (everything is an addition)
    // -----------------------------------------------------------------------

    #[test]
    fn test_empty_old_file() {
        let new = join(&["fn foo() {", "    1", "}"]);
        let result = diff_with_moves("", &new);
        assert!(moves(&result).is_empty());
        assert!(deletions(&result).is_empty());
        assert!(!additions(&result).is_empty());
    }

    // -----------------------------------------------------------------------
    // 18. Empty new file (everything is a deletion)
    // -----------------------------------------------------------------------

    #[test]
    fn test_empty_new_file() {
        let old = join(&["fn foo() {", "    1", "}"]);
        let result = diff_with_moves(&old, "");
        assert!(moves(&result).is_empty());
        assert!(additions(&result).is_empty());
        assert!(!deletions(&result).is_empty());
    }

    // -----------------------------------------------------------------------
    // 19. Real-world Rust: struct fields reordered
    // -----------------------------------------------------------------------

    #[test]
    fn test_struct_fields_reordered() {
        let old = join(&[
            "pub struct Config {",
            "    pub timeout: Duration,",
            "    pub retries: u32,",
            "    pub endpoint: String,",
            "    pub verbose: bool,",
            "}",
        ]);
        let new = join(&[
            "pub struct Config {",
            "    pub endpoint: String,",
            "    pub verbose: bool,",
            "    pub timeout: Duration,",
            "    pub retries: u32,",
            "}",
        ]);
        let result = diff_with_moves(&old, &new);
        let mv = moves(&result);
        assert!(
            !mv.is_empty(),
            "reordered fields should be detected as moves"
        );
    }

    // -----------------------------------------------------------------------
    // 20. Config: custom min_alphanumeric threshold
    // -----------------------------------------------------------------------

    #[test]
    fn test_custom_min_alphanumeric() {
        // With a very high threshold even `fn foo()` is not representative --
        // confirm the config is wired through.
        let config = MoveConfig {
            min_alphanumeric: 100,
        };
        let old = join(&["fn moved() { do_work(); }", "fn stayed() { stay(); }"]);
        let new = join(&["fn stayed() { stay(); }", "fn moved() { do_work(); }"]);
        let result = diff_with_moves_config(&old, &new, &config);
        // With such a high threshold nothing is representative so no moves.
        assert!(
            moves(&result).is_empty(),
            "no moves expected with impossibly high threshold"
        );
        // The lines must still be reported as additions and deletions --
        // suppressing the move detection must not silently drop lines.
        assert!(
            !deletions(&result).is_empty(),
            "moved() should appear as a deletion when threshold suppresses move detection"
        );
        assert!(
            !additions(&result).is_empty(),
            "moved() should appear as an addition when threshold suppresses move detection"
        );
    }
}
