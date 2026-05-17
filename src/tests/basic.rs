//! Basic cases: no change, pure addition, pure deletion, full rewrite,
//! empty files, and the API helper sanity check on `LineHunk`.

use super::*;
use crate::*;

#[test]
fn identical_real_world_file_produces_no_changes() {
    let result = diff_with_moves(RUST_FILE, RUST_FILE);
    assert!(
        result.is_empty(),
        "identical inputs must produce zero DiffEntries, got {result:#?}"
    );
}

/// A new function appended to an unchanged file shows up as exactly one
/// addition.  None of the previously-existing content appears in the output.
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

    assert!(pick_moves(&result).is_empty());
    assert!(pick_deletions(&result).is_empty());
    assert!(pick_mods(&result).is_empty());
    let adds = pick_additions(&result);
    assert_eq!(
        adds.len(),
        1,
        "expected exactly one addition, got {adds:#?}"
    );
    assert!(
        adds[0]
            .new_content
            .iter()
            .any(|l| l.contains("fn build_default_router")),
        "addition should contain the new function signature"
    );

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

/// A function removed from a file shows up as exactly one deletion.  The
/// surviving function stays out of the output.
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

    assert!(pick_moves(&result).is_empty());
    assert!(pick_additions(&result).is_empty());
    assert!(pick_mods(&result).is_empty());
    let dels = pick_deletions(&result);
    assert_eq!(dels.len(), 1);
    assert!(
        dels[0]
            .old_content
            .iter()
            .any(|l| l.contains("fn lookup_user_settings"))
    );

    for needle in [
        "fn primary_workflow",
        "let validated = match validate",
        "enrich_with_metadata",
        "Output::success(enriched)",
    ] {
        assert!(
            !appears_in_output(&result, needle),
            "preserved function content {needle:?} must not appear"
        );
    }
}

/// An entirely rewritten function is NOT a move: the old and new content
/// share no lines.  Imara emits one hunk covering both sides at the same
/// locus, and the output-assembly phase groups it into a single modification
/// `LineHunk` (same line count on both sides, pairs cleanly).  No
/// `MoveHunk`, and old content does not leak into the new side or vice
/// versa.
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

    assert!(pick_moves(&result).is_empty());
    let mods = pick_mods(&result);
    assert_eq!(
        mods.len(),
        1,
        "expected one grouped modification, got {result:#?}"
    );
    assert!(pick_additions(&result).is_empty());
    assert!(pick_deletions(&result).is_empty());

    let m = mods[0];
    assert!(
        m.old_content
            .iter()
            .any(|l| l.contains("fn legacy_compute_score"))
    );
    assert!(
        m.new_content
            .iter()
            .any(|l| l.contains("fn modern_evaluate_metric"))
    );
    assert!(
        !m.new_content.iter().any(|l| l.contains("legacy_extract")),
        "legacy content must not leak into new_content"
    );
    assert!(
        !m.old_content.iter().any(|l| l.contains("modern_extract")),
        "modern content must not leak into old_content"
    );
}

#[test]
fn empty_old_file_yields_single_addition() {
    let result = diff_with_moves("", RUST_FILE);
    assert!(pick_moves(&result).is_empty());
    assert!(pick_deletions(&result).is_empty());
    assert!(pick_mods(&result).is_empty());
    let adds = pick_additions(&result);
    assert_eq!(adds.len(), 1);
    assert_eq!(adds[0].new_content.len(), RUST_FILE.lines().count());
    assert!(
        adds[0]
            .new_content
            .iter()
            .any(|l| l.contains("pub struct RequestRouter"))
    );
}

#[test]
fn empty_new_file_yields_single_deletion() {
    let result = diff_with_moves(RUST_FILE, "");
    assert!(pick_moves(&result).is_empty());
    assert!(pick_additions(&result).is_empty());
    assert!(pick_mods(&result).is_empty());
    let dels = pick_deletions(&result);
    assert_eq!(dels.len(), 1);
    assert_eq!(dels[0].old_content.len(), RUST_FILE.lines().count());
}

/// `LineHunk::old_highlights_for_line` and `new_highlights_for_line` return
/// an empty Vec when `inner_word_diff` is empty (the current algorithm
/// never populates it).  Out-of-bounds indices must not panic.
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
    assert!(hunk.old_highlights_for_line(99).is_empty());
    assert!(hunk.new_highlights_for_line(99).is_empty());
}
