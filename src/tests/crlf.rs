//! Line-ending normalisation.  Both tests here are expected to fail until
//! Phase A normalises CRLF/LF.

use crate::*;
use super::*;

/// Identical content with different line endings is identical content and
/// must produce no entries.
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

/// Swapping two functions across a CRLF/LF boundary must produce the same
/// diff as the LF/LF baseline.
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
    assert_eq!(baseline_mv.len(), 1, "LF baseline should have exactly one move");
    for (b, r) in baseline_mv.iter().zip(result_mv.iter()) {
        assert_eq!(b.new_range, r.new_range, "move positions should match baseline");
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
