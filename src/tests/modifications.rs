//! Modification grouping: when an add and a del happen at the same
//! place, the algorithm emits one `LineHunk` with both sides populated.

use super::*;
use crate::*;

/// An in-place edit of a single line is exactly one `LineHunk` with both
/// `old_content` and `new_content` populated.  No moves, no standalone
/// additions or deletions.
#[test]
fn in_place_modification_produces_grouped_hunk() {
    let old = "\
fn config_default_timeout() -> Duration {
    Duration::from_secs(30)
}

fn config_user_agent() -> &'static str {
    \"move-diff/0.1\"
}

fn config_buffer_size() -> usize {
    8192
}
";
    let new = "\
fn config_default_timeout() -> Duration {
    Duration::from_secs(30)
}

fn config_user_agent() -> &'static str {
    \"move-diff/0.1\"
}

fn config_buffer_size() -> usize {
    16384
}
";
    let result = diff_with_moves(old, new);

    assert!(
        pick_moves(&result).is_empty(),
        "no moves expected for an in-place change"
    );

    let mods = pick_mods(&result);
    assert_eq!(
        mods.len(),
        1,
        "expected exactly one grouped modification, got {result:#?}"
    );
    let m = mods[0];
    assert_eq!(m.old_content, vec!["    8192".to_string()]);
    assert_eq!(m.new_content, vec!["    16384".to_string()]);

    assert!(pick_additions(&result).is_empty());
    assert!(pick_deletions(&result).is_empty());
}

/// Under strict matching, a moved block with one edited line splits into
/// moves around the edit, and the edited line shows as a separate deletion
/// and addition.
#[test]
fn moved_block_with_one_modified_line_splits_into_moves_around_modification() {
    let anchor = "\
fn anchor_pipeline_run(config: &AnchorConfig) -> AnchorReport {
    let mut state = AnchorState::initialise(config);
    state.warm_up();
    while !state.should_terminate() {
        let event = state.poll_next_event();
        let outcome = state.process_event(event);
        state.record_outcome(outcome);
        state.advance_clock();
    }
    state.finalise_into_report()
}
";
    let small_old = "\
fn small_function(input: &Input) -> Output {
    let alpha = compute_alpha_value(input);
    let beta = compute_beta_value(input);
    let gamma = compute_old_gamma_value(input);
    consolidate(alpha, beta, gamma)
}
";
    let small_new = "\
fn small_function(input: &Input) -> Output {
    let alpha = compute_alpha_value(input);
    let beta = compute_beta_value(input);
    let gamma = compute_new_gamma_value(input);
    consolidate(alpha, beta, gamma)
}
";
    let old = format!("{anchor}\n{small_old}");
    let new = format!("{small_new}\n{anchor}");

    // Strict matching (identical lines only) so the block splits around the
    // edit; min_move_lines=1 so the short tail below the edit still counts as
    // a move.
    let cfg = MoveConfig {
        min_similarity: 1.0,
        min_block_anchor_ratio: 1.0,
        min_move_lines: 1,
        ..MoveConfig::default()
    };
    let result = diff_with_moves_config(&old, &new, &cfg);

    let mv = pick_moves(&result);
    assert_eq!(
        mv.len(),
        2,
        "expected exactly two contiguous moved blocks split by the modification, got {result:#?}"
    );

    let above = mv.iter().find(|m| {
        m.new_lines.iter().any(|l| l.contains("fn small_function"))
            && m.new_lines
                .iter()
                .any(|l| l.contains("compute_alpha_value"))
            && m.new_lines.iter().any(|l| l.contains("compute_beta_value"))
    });
    let below = mv.iter().find(|m| {
        m.new_lines
            .iter()
            .any(|l| l.contains("consolidate(alpha, beta, gamma)"))
    });
    assert!(
        above.is_some(),
        "expected a move covering the lines above the change"
    );
    assert!(
        below.is_some(),
        "expected a move covering the lines below the change"
    );

    // The edited line moved with the block, so its old and new halves land in
    // different parts of the file: a separate deletion and addition, not one
    // grouped modification.
    assert!(
        pick_deletions(&result).iter().any(|d| d
            .old_content
            .iter()
            .any(|l| l.contains("compute_old_gamma_value"))),
        "the original gamma line must appear as a deletion, got {result:#?}"
    );
    assert!(
        pick_additions(&result).iter().any(|a| a
            .new_content
            .iter()
            .any(|l| l.contains("compute_new_gamma_value"))),
        "the replacement gamma line must appear as an addition, got {result:#?}"
    );

    for needle in [
        "fn anchor_pipeline_run",
        "state.warm_up()",
        "state.poll_next_event()",
        "state.finalise_into_report()",
    ] {
        assert!(
            !appears_in_output(&result, needle),
            "anchor content {needle:?} must not appear"
        );
    }
}

/// A function that moves with a modified, an added, a deleted and two swapped
/// lines is one move whose inner diff holds those edits.
#[test]
fn complex_moved_function_with_interleaved_edits() {
    let anchor = "\
fn anchor_long_function_used_as_lcs(args: &AnchorArgs) -> AnchorResult {
    let mut state = AnchorState::default();
    state.warm_up(args);
    state.run_phase_one();
    state.run_phase_two();
    state.run_phase_three();
    state.run_phase_four();
    state.run_phase_five();
    state.run_phase_six();
    state.run_phase_seven();
    state.run_phase_eight();
    state.run_phase_nine();
    state.cool_down();
    state.collect_result()
}
";
    let moved_old = "\
fn process_payload(payload: Payload) -> Output {
    let header = extract_header(&payload);
    let body = extract_body(&payload);
    let metadata = parse_metadata(&payload);
    let raw_signature = compute_signature(&header, &body);
    let envelope = wrap_envelope(header, body, metadata);
    let validated = validate_envelope(&envelope);
    let signed = sign_envelope(envelope, raw_signature);
    persist_signed(&signed);
    audit_log(&signed.id());
    let report = generate_report(&signed);
    Output::from_signed(signed, report)
}
";
    let moved_new = "\
fn process_payload(payload: Payload) -> Output {
    let header = extract_header(&payload);
    let body = extract_body(&payload);
    let metadata = parse_metadata(&payload);
    let raw_signature = compute_signature_v2(&header, &body, &metadata);
    let envelope = wrap_envelope(header, body, metadata);
    let context = build_context(&envelope);
    let signed = sign_envelope(envelope, raw_signature);
    audit_log(&signed.id());
    persist_signed(&signed);
    let report = generate_report(&signed);
    Output::from_signed(signed, report)
}
";
    let old = format!("{anchor}\n{moved_old}");
    let new = format!("{moved_new}\n{anchor}");

    let result = diff_with_moves(&old, &new);

    // The anchor is unchanged content and must not appear anywhere.
    for needle in [
        "fn anchor_long_function_used_as_lcs",
        "state.run_phase_one()",
        "state.run_phase_five()",
        "state.run_phase_nine()",
        "state.cool_down()",
        "state.collect_result()",
    ] {
        assert!(
            !appears_in_output(&result, needle),
            "anchor content {needle:?} must not appear in the output"
        );
    }

    // The whole function is one move, from its signature to its closing brace.
    let moves = pick_moves(&result);
    assert_eq!(moves.len(), 1, "expected one move, got {result:#?}");
    let m = moves[0];
    for lines in [&m.old_lines, &m.new_lines] {
        assert!(
            lines[0].contains("fn process_payload") && lines.last().is_some_and(|l| l == "}"),
            "the move must cover the whole function, got {m:#?}"
        );
    }

    // Outside the move, only the blank lines separating the functions change.
    for h in pick_hunks(&result) {
        assert!(
            h.old_content
                .iter()
                .chain(&h.new_content)
                .all(|l| l.is_empty()),
            "only blank separator lines may change outside the move, got {h:#?}"
        );
    }

    // The edits are the inner diff of the move.
    let inner: Vec<(Vec<&str>, Vec<&str>)> = m
        .inner_line_diff
        .iter()
        .map(|h| {
            (
                h.old_content.iter().map(String::as_str).collect(),
                h.new_content.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        inner,
        vec![
            (
                vec!["    let raw_signature = compute_signature(&header, &body);"],
                vec!["    let raw_signature = compute_signature_v2(&header, &body, &metadata);"],
            ),
            (
                vec!["    let validated = validate_envelope(&envelope);"],
                vec!["    let context = build_context(&envelope);"],
            ),
            (vec!["    persist_signed(&signed);"], vec![]),
            (vec![], vec!["    persist_signed(&signed);"]),
        ],
        "unexpected inner diff in {m:#?}"
    );

    // Every hunk's reported range length matches the number of lines it
    // actually carries.  Catches an output-assembly grouping bug where the
    // range can span lines that are not in the hunk.
    for h in pick_hunks(&result).into_iter().chain(&m.inner_line_diff) {
        if !h.old_content.is_empty() {
            assert_eq!(
                h.old_content.len(),
                h.old_range.len(),
                "old_content length must match old_range length: {h:#?}"
            );
        }
        if !h.new_content.is_empty() {
            assert_eq!(
                h.new_content.len(),
                h.new_range.len(),
                "new_content length must match new_range length: {h:#?}"
            );
        }
    }
}
