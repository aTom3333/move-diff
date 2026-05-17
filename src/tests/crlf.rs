//! Whitespace and line-ending handling. The default configuration treats
//! CRLF/LF transparently and trims leading/trailing whitespace for move
//! detection. These tests cover both the defaults and explicit overrides.

use super::*;
use crate::*;

/// Identical content with different line endings is identical content and
/// must produce no entries under the default config (base mode is
/// `IgnoreLineEndings`).
#[test]
fn crlf_lf_identical_content_produces_no_changes() {
    let lf = RUST_FILE;
    let crlf = lf.replace('\n', "\r\n");
    let result = diff_with_moves(lf, &crlf);
    assert!(
        result.is_empty(),
        "CRLF vs LF identical content must produce zero entries; got {result:#?}"
    );
}

/// Under `WhitespaceMode::Exact`, the same input as above produces a full
/// diff: every line differs (CRLF vs LF) and there is nothing in common.
#[test]
fn crlf_lf_identical_content_under_exact_mode_diffs_every_line() {
    let lf = RUST_FILE;
    let crlf = lf.replace('\n', "\r\n");
    let cfg = MoveConfig {
        base_whitespace: WhitespaceMode::Exact,
        move_whitespace: WhitespaceMode::Exact,
        ..MoveConfig::default()
    };
    let result = diff_with_moves_config(lf, &crlf, &cfg);
    assert!(
        !result.is_empty(),
        "Exact mode must surface CRLF/LF differences as a diff; got empty"
    );
}

/// Move detection that is requested stricter than the base diff is
/// silently coerced to match the base. Going stricter is useless --
/// imara-diff has already declared those lines equal -- so we ratchet
/// `move_whitespace` up to `base_whitespace`.
#[test]
fn move_whitespace_is_coerced_up_to_base_whitespace() {
    let cfg = MoveConfig {
        base_whitespace: WhitespaceMode::IgnoreSurrounding,
        move_whitespace: WhitespaceMode::Exact,
        ..MoveConfig::default()
    };
    assert_eq!(
        cfg.effective_move_whitespace(),
        WhitespaceMode::IgnoreSurrounding
    );
}

/// `base_whitespace` and `move_whitespace` apply independently and have
/// distinguishable effects. Scenario: a byte-identical anchor function
/// stays put, and a smaller block moves while its indentation changes
/// (tabs in old, four spaces in new). Under `base = Exact`, the smaller
/// block's lines are byte-different and enter the delete/add pool; under
/// `move = IgnoreSurrounding`, they pair up after trimming and the move
/// is detected as one contiguous block.
#[test]
fn base_exact_with_lenient_move_pairs_indent_only_changes() {
    let anchor = "\
fn anchor_keep(arg: &Arg) -> Output {
    let stage_a = compute(arg);
    let stage_b = transform(stage_a);
    let stage_c = finalise(stage_b);
    Output::from(stage_c)
}
";
    let smaller_tabs =
        "fn smaller_block_indented() {\n\tdo_small_thing();\n\tdo_more_thing();\n}\n";
    let smaller_spaces =
        "fn smaller_block_indented() {\n    do_small_thing();\n    do_more_thing();\n}\n";

    // Old: anchor then smaller (tabs). New: smaller (spaces) then anchor.
    let old = format!("{anchor}{smaller_tabs}");
    let new = format!("{smaller_spaces}{anchor}");

    let cfg = MoveConfig {
        base_whitespace: WhitespaceMode::Exact,
        move_whitespace: WhitespaceMode::IgnoreSurrounding,
        ..MoveConfig::default()
    };
    let result = diff_with_moves_config(&old, &new, &cfg);

    // Exactly one move, containing the entire smaller block.
    let mv = pick_moves(&result);
    assert_eq!(mv.len(), 1, "expected exactly one move, got {result:#?}");
    assert!(
        mv[0]
            .new_lines
            .iter()
            .any(|l| l.contains("fn smaller_block_indented")),
        "the move must be the smaller block, got {:#?}",
        mv[0]
    );
    assert!(
        mv[0].new_lines.iter().any(|l| l.contains("do_small_thing")),
        "the move must include the body lines, got {:#?}",
        mv[0]
    );

    // The anchor is byte-identical in both files and must not appear.
    for needle in [
        "fn anchor_keep",
        "let stage_a",
        "let stage_b",
        "Output::from(stage_c)",
    ] {
        assert!(
            !appears_in_output(&result, needle),
            "anchor content {needle:?} must not appear in the output: {result:#?}"
        );
    }

    // The indent change is absorbed by the move: no stray additions or
    // deletions remain.
    assert!(
        pick_additions(&result).is_empty(),
        "got unexpected additions: {:#?}",
        pick_additions(&result)
    );
    assert!(
        pick_deletions(&result).is_empty(),
        "got unexpected deletions: {:#?}",
        pick_deletions(&result)
    );
}

/// Swapping two functions across a CRLF/LF boundary must produce the same
/// diff as the LF/LF baseline under the default (`IgnoreLineEndings`)
/// configuration.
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
        pick_moves(&result).len(),
        pick_moves(&baseline).len(),
        "CRLF/LF must match LF/LF baseline move count. baseline={baseline:#?}, result={result:#?}"
    );

    let baseline_mv = pick_moves(&baseline);
    let result_mv = pick_moves(&result);
    assert_eq!(
        baseline_mv.len(),
        1,
        "LF baseline should have exactly one move"
    );
    for (b, r) in baseline_mv.iter().zip(result_mv.iter()) {
        assert_eq!(
            b.new_range, r.new_range,
            "move positions should match baseline"
        );
    }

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
