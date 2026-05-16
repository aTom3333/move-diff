//! Tests for the diff algorithm.
//!
//! Test policy:
//!
//! * Inputs are substantial (multi-line, real-looking code or prose).  Toy
//!   inputs invite slider-hunk ambiguity and are avoided.
//!
//! * Tests assert both what /should/ appear in the output and what should
//!   /not/.  A degenerate algorithm that classifies half the file as
//!   add+del can silently "pass" positive-only tests.
//!
//! * Assertions are strict (exact counts) wherever the expected output is
//!   unambiguous.  Where multiple partitionings would all be acceptable
//!   (e.g. the exact number of sub-moves inside a heavily-edited block),
//!   content-based assertions are used instead.
//!
//! * Design intent: a block whose content is identical between old and new
//!   is NOT reported as a move, regardless of position.  When two blocks
//!   swap, only the smaller is reported; the larger acts as the LCS anchor
//!   and must NOT appear in the output.
//!
//! * Some tests target /desired/ behavior that is not yet implemented
//!   (line-ending normalisation, boundary extension of moved blocks,
//!   grouped modification hunks).  Those tests are expected to fail today;
//!   they document gaps to close.

use super::*;

mod basic;
mod crlf;
mod modifications;
mod moves;
mod render;

// ---------------------------------------------------------------------------
// Helpers (`pick_*` prefix so they don't collide with the submodule names)
// ---------------------------------------------------------------------------

pub fn pick_moves(entries: &[DiffEntry]) -> Vec<&MoveHunk> {
    entries
        .iter()
        .filter_map(|e| match e {
            DiffEntry::Move(m) => Some(m),
            _ => None,
        })
        .collect()
}

pub fn pick_hunks(entries: &[DiffEntry]) -> Vec<&LineHunk> {
    entries
        .iter()
        .filter_map(|e| match e {
            DiffEntry::Hunk(h) => Some(h),
            _ => None,
        })
        .collect()
}

pub fn pick_additions(entries: &[DiffEntry]) -> Vec<&LineHunk> {
    pick_hunks(entries)
        .into_iter()
        .filter(|h| h.old_content.is_empty() && !h.new_content.is_empty())
        .collect()
}

pub fn pick_deletions(entries: &[DiffEntry]) -> Vec<&LineHunk> {
    pick_hunks(entries)
        .into_iter()
        .filter(|h| !h.old_content.is_empty() && h.new_content.is_empty())
        .collect()
}

/// Hunks with BOTH old_content and new_content populated: in-place
/// modifications, the algorithm's grouping of an add+del at the same locus.
/// The current algorithm does not produce these yet; the helper exists so
/// tests can assert the desired behaviour.
pub fn pick_mods(entries: &[DiffEntry]) -> Vec<&LineHunk> {
    pick_hunks(entries)
        .into_iter()
        .filter(|h| !h.old_content.is_empty() && !h.new_content.is_empty())
        .collect()
}

/// True if `needle` appears as a substring in any line of any DiffEntry's
/// content fields.  Used for negative assertions.
pub fn appears_in_output(entries: &[DiffEntry], needle: &str) -> bool {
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
/// (each line of `haystack` matches the corresponding needle as a substring).
pub fn contains_substring_sequence(haystack: &[String], needles: &[&str]) -> bool {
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

// ---------------------------------------------------------------------------
// Shared inputs
// ---------------------------------------------------------------------------

/// A 24-line Rust source file.  Reused across several tests so its identity
/// in the diff output is unambiguous.
pub const RUST_FILE: &str = "\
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
