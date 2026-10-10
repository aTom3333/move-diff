//! Word diff: line grouping inside a changed block and the word-level
//! highlights of each group.

use super::*;

/// Text of each highlighted span on line `i` of the old side.
fn old_highlighted(hunk: &LineHunk, i: usize) -> Vec<&str> {
    hunk.old_highlights_for_line(i)
        .into_iter()
        .map(|r| &hunk.old_content[i][r])
        .collect()
}

/// Text of each highlighted span on line `i` of the new side.
fn new_highlighted(hunk: &LineHunk, i: usize) -> Vec<&str> {
    hunk.new_highlights_for_line(i)
        .into_iter()
        .map(|r| &hunk.new_content[i][r])
        .collect()
}

/// Every hunk at the top level and inside moves.
fn all_hunks(entries: &[DiffEntry]) -> Vec<&LineHunk> {
    entries
        .iter()
        .flat_map(|e| match e {
            DiffEntry::Hunk(h) => vec![h],
            DiffEntry::Move(m) => m.inner_line_diff.iter().collect(),
        })
        .collect()
}

const CALL_ON_ONE_LINE: &str = "\
fn build_report(alpha: Alpha, beta: Beta, gamma: Gamma) -> Report {
    let header = render_header(&alpha);
    let abc = my_function(alpha, beta);
    finish_report(header, abc)
}
";

const CALL_SPLIT_OVER_THREE_LINES: &str = "\
fn build_report(alpha: Alpha, beta: Beta, gamma: Gamma) -> Report {
    let header = render_header(&alpha);
    let abc = my_changed_function(alpha,
                                  beta,
                                  gamma);
    finish_report(header, abc)
}
";

/// A renamed identifier highlights the identifier alone on both sides.
#[test]
fn renamed_identifier_highlights_only_the_identifier() {
    let old = "\
fn summarise_items(items: &[Item]) -> Summary {
    let count = items.len();
    let total = compute_sum(&items);
    Summary { count, total }
}
";
    let new = "\
fn summarise_items(items: &[Item]) -> Summary {
    let count = items.len();
    let total = compute_total(&items);
    Summary { count, total }
}
";
    let result = diff_with_moves(old, new);

    let mods = pick_mods(&result);
    assert_eq!(mods.len(), 1, "expected one modification, got {result:#?}");
    assert_eq!(old_highlighted(mods[0], 0), vec!["compute_sum"]);
    assert_eq!(new_highlighted(mods[0], 0), vec!["compute_total"]);
}

/// A call split over three lines pairs with its single old line, and only
/// the rename, the added comma and the added argument are highlighted.
#[test]
fn split_line_groups_with_all_its_pieces() {
    let result = diff_with_moves(CALL_ON_ONE_LINE, CALL_SPLIT_OVER_THREE_LINES);

    assert!(pick_additions(&result).is_empty(), "got {result:#?}");
    assert!(pick_deletions(&result).is_empty(), "got {result:#?}");
    let mods = pick_mods(&result);
    assert_eq!(mods.len(), 1, "expected one modification, got {result:#?}");
    let m = mods[0];
    assert_eq!(m.old_content.len(), 1);
    assert_eq!(m.new_content.len(), 3);

    assert_eq!(old_highlighted(m, 0), vec!["my_function"]);
    assert_eq!(new_highlighted(m, 0), vec!["my_changed_function"]);
    assert_eq!(new_highlighted(m, 1), vec![","]);
    assert_eq!(new_highlighted(m, 2), vec!["gamma"]);
}

/// Three lines joined into one group with that single line.
#[test]
fn joined_lines_group_with_the_single_line() {
    let result = diff_with_moves(CALL_SPLIT_OVER_THREE_LINES, CALL_ON_ONE_LINE);

    assert!(pick_additions(&result).is_empty(), "got {result:#?}");
    assert!(pick_deletions(&result).is_empty(), "got {result:#?}");
    let mods = pick_mods(&result);
    assert_eq!(mods.len(), 1, "expected one modification, got {result:#?}");
    let m = mods[0];
    assert_eq!(m.old_content.len(), 3);
    assert_eq!(m.new_content.len(), 1);

    assert_eq!(old_highlighted(m, 0), vec!["my_changed_function"]);
    assert_eq!(old_highlighted(m, 1), vec![","]);
    assert_eq!(old_highlighted(m, 2), vec!["gamma"]);
    assert_eq!(new_highlighted(m, 0), vec!["my_function"]);
}

/// Re-wrapping two lines into three groups them together with nothing
/// highlighted.
#[test]
fn rewrapped_call_groups_without_highlights() {
    let old = "\
fn send_request(client: &Client, method: Method, url: Url) -> Response {
    let headers = client.default_headers();
    let request = HttpRequest::new(method, url,
                                   headers, body);
    client.execute(request)
}
";
    let new = "\
fn send_request(client: &Client, method: Method, url: Url) -> Response {
    let headers = client.default_headers();
    let request = HttpRequest::new(
        method, url, headers,
        body);
    client.execute(request)
}
";
    let result = diff_with_moves(old, new);

    assert!(pick_additions(&result).is_empty(), "got {result:#?}");
    assert!(pick_deletions(&result).is_empty(), "got {result:#?}");
    let mods = pick_mods(&result);
    assert_eq!(mods.len(), 1, "expected one modification, got {result:#?}");
    let m = mods[0];
    assert_eq!(m.old_content.len(), 2);
    assert_eq!(m.new_content.len(), 3);
    assert!(
        m.inner_word_diff.is_empty(),
        "only line breaks and indentation changed, got {m:#?}"
    );
}

/// Two adjacent lines edited independently form one hunk that keeps each
/// line's own highlights.
#[test]
fn adjacent_line_edits_form_one_hunk() {
    let old = "\
fn default_viewport() -> Viewport {
    let width = 1280;
    let height = 720;
    Viewport::new(width, height)
}
";
    let new = "\
fn default_viewport() -> Viewport {
    let width = 1920;
    let height = 1080;
    Viewport::new(width, height)
}
";
    let result = diff_with_moves(old, new);

    let mods = pick_mods(&result);
    assert_eq!(mods.len(), 1, "expected one modification, got {result:#?}");
    let m = mods[0];
    assert_eq!(m.old_content.len(), 2);
    assert_eq!(m.new_content.len(), 2);
    assert_eq!(old_highlighted(m, 0), vec!["1280"]);
    assert_eq!(new_highlighted(m, 0), vec!["1920"]);
    assert_eq!(old_highlighted(m, 1), vec!["720"]);
    assert_eq!(new_highlighted(m, 1), vec!["1080"]);
}

/// A one-line edit next to a line split over three lines stays a separate
/// hunk, since one hunk could not line their rows up.
#[test]
fn modifications_of_different_shapes_stay_separate() {
    let old = "\
fn build_report(alpha: Alpha, beta: Beta, gamma: Gamma) -> Report {
    let width = 1280;
    let abc = my_function(alpha, beta);
    finish_report(width, abc)
}
";
    let new = "\
fn build_report(alpha: Alpha, beta: Beta, gamma: Gamma) -> Report {
    let width = 1920;
    let abc = my_changed_function(alpha,
                                  beta,
                                  gamma);
    finish_report(width, abc)
}
";
    let result = diff_with_moves(old, new);

    let mods = pick_mods(&result);
    assert_eq!(mods.len(), 2, "expected two modifications, got {result:#?}");
    assert_eq!(mods[0].old_content.len(), 1);
    assert_eq!(mods[0].new_content.len(), 1);
    assert_eq!(new_highlighted(mods[0], 0), vec!["1920"]);
    assert_eq!(mods[1].old_content.len(), 1);
    assert_eq!(mods[1].new_content.len(), 3);
    assert_eq!(new_highlighted(mods[1], 0), vec!["my_changed_function"]);
}

/// A new line sharing no word with its neighbours is a plain addition, not
/// part of the modifications around it.
#[test]
fn unrelated_inserted_line_is_an_addition() {
    let old = "\
fn layout_node(layout: &mut Layout, node: &Node) -> Size {
    let width = layout.measure_width(&node);
    let height = layout.measure_height(&node);
    Size::new(width, height)
}
";
    let new = "\
fn layout_node(layout: &mut Layout, node: &Node) -> Size {
    let width = layout.measure_width(&node, scale);
    metrics.record_layout_pass();
    let height = layout.measure_height(&node, scale);
    Size::new(width, height)
}
";
    let result = diff_with_moves(old, new);

    let adds = pick_additions(&result);
    assert_eq!(adds.len(), 1, "expected one addition, got {result:#?}");
    assert_eq!(
        adds[0].new_content,
        vec!["    metrics.record_layout_pass();".to_string()]
    );

    let mods = pick_mods(&result);
    assert_eq!(mods.len(), 2, "expected two modifications, got {result:#?}");
    for m in &mods {
        assert_eq!(m.old_content.len(), 1, "got {m:#?}");
        assert_eq!(m.new_content.len(), 1, "got {m:#?}");
        assert_eq!(new_highlighted(m, 0), vec![", scale"]);
    }
}

/// Unrelated lines in a modification never show scattered highlights: the
/// few characters they share do not split a line's highlight in pieces.
#[test]
fn rewritten_line_has_at_most_one_highlight_per_line() {
    let old = "\
fn connect(config: &Config, title: &str) -> Connection {
    let timeout = config.timeout();
    let retries = config.max_retries();
    Connection::open(timeout)
}
";
    let new = "\
fn connect(config: &Config, title: &str) -> Connection {
    let timeout = config.timeout();
    let banner = format!(\"{}\", title);
    Connection::open(timeout)
}
";
    let result = diff_with_moves(old, new);

    let hunks = pick_hunks(&result);
    assert!(!hunks.is_empty(), "got {result:#?}");
    for h in hunks {
        for i in 0..h.old_content.len() {
            assert!(
                h.old_highlights_for_line(i).len() <= 1,
                "old line {i} is highlighted in pieces: {h:#?}"
            );
        }
        for i in 0..h.new_content.len() {
            assert!(
                h.new_highlights_for_line(i).len() <= 1,
                "new line {i} is highlighted in pieces: {h:#?}"
            );
        }
    }
}

/// The modified line inside a moved block carries its own word highlights.
#[test]
fn modified_line_inside_a_move_has_word_highlights() {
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
    let moved_old = "\
fn small_function(input: &Input) -> Output {
    let alpha = compute_alpha_value(input);
    let beta = compute_beta_value(input);
    let gamma = compute_gamma_value(input);
    let delta = compute_delta_value(input);
    Output::combine(alpha, beta, gamma, delta)
}
";
    let moved_new = "\
fn small_function(input: &Input) -> Output {
    let alpha = compute_alpha_value(input);
    let beta = compute_beta_value(input, &cache);
    let gamma = compute_gamma_value(input);
    let delta = compute_delta_value(input);
    Output::combine(alpha, beta, gamma, delta)
}
";
    let old = format!("{moved_old}\n{anchor}");
    let new = format!("{anchor}\n{moved_new}");
    let result = diff_with_moves(&old, &new);

    let mv = pick_moves(&result);
    assert_eq!(mv.len(), 1, "expected one move, got {result:#?}");
    let inner = &mv[0].inner_line_diff;
    assert_eq!(inner.len(), 1, "expected one inner hunk, got {inner:#?}");
    assert_eq!(old_highlighted(&inner[0], 0), Vec::<&str>::new());
    assert_eq!(new_highlighted(&inner[0], 0), vec![", &cache"]);
}

/// Word hunk ranges stay inside the joined content, fall on character
/// boundaries, are sorted, and never overlap.
#[test]
fn word_ranges_are_well_formed() {
    let old = format!("{RUST_FILE}\n{CALL_ON_ONE_LINE}");
    let new = RUST_FILE
        .replace("fallback: None,", "fallback: Some(default_handler()),")
        .replace("path.to_string()", "path.to_owned()")
        .replace(
            "Option<Arc<dyn Handler>>",
            "Option<Arc<dyn Handler + Send>>",
        )
        + "\n"
        + CALL_SPLIT_OVER_THREE_LINES;
    let result = diff_with_moves(&old, &new);

    let hunks = all_hunks(&result);
    assert!(
        hunks.iter().any(|h| !h.inner_word_diff.is_empty()),
        "expected some word highlights, got {result:#?}"
    );
    for h in hunks {
        let old_joined = h.old_content.join("\n");
        let new_joined = h.new_content.join("\n");
        for w in &h.inner_word_diff {
            assert!(
                !w.old_range.is_empty() || !w.new_range.is_empty(),
                "empty word hunk in {h:#?}"
            );
            assert!(w.old_range.start <= w.old_range.end);
            assert!(w.new_range.start <= w.new_range.end);
            assert!(
                w.old_range.end <= old_joined.len(),
                "out of bounds in {h:#?}"
            );
            assert!(
                w.new_range.end <= new_joined.len(),
                "out of bounds in {h:#?}"
            );
            for offset in [w.old_range.start, w.old_range.end] {
                assert!(old_joined.is_char_boundary(offset), "in {h:#?}");
            }
            for offset in [w.new_range.start, w.new_range.end] {
                assert!(new_joined.is_char_boundary(offset), "in {h:#?}");
            }
        }
        for pair in h.inner_word_diff.windows(2) {
            assert!(
                pair[0].old_range.end <= pair[1].old_range.start
                    && pair[0].new_range.end <= pair[1].new_range.start,
                "word hunks out of order or overlapping in {h:#?}"
            );
        }
    }
}

/// A blank line at the edge of a group does not stop the new lines after it
/// from being split off as an addition.
#[test]
fn unmatched_lines_after_a_blank_line_are_an_addition() {
    let old = "\
fn compute_total(amount: u32) -> u32 {
    return apply_discount(amount);
}
";
    let new = "\
fn compute_total(amount: u32) -> u32 {

    log_request(started);
    let total = apply_discount(amount);
}
";
    let result = diff_with_moves(old, new);

    let adds = pick_additions(&result);
    assert_eq!(adds.len(), 1, "expected one addition, got {result:#?}");
    assert_eq!(
        adds[0].new_content,
        vec!["".to_string(), "    log_request(started);".to_string()]
    );
    let mods = pick_mods(&result);
    assert_eq!(mods.len(), 1, "expected one modification, got {result:#?}");
    assert_eq!(old_highlighted(mods[0], 0), vec!["return"]);
    assert_eq!(new_highlighted(mods[0], 0), vec!["let total ="]);
}

/// A line whose only change is its indentation highlights the indentation.
#[test]
fn indentation_change_is_highlighted() {
    let old = "\
fn start_engine(engine: &mut Engine) {
    if engine.is_ready() {
    engine.start();
    }
}
";
    let new = "\
fn start_engine(engine: &mut Engine) {
    if engine.is_ready() {
        engine.start();
    }
}
";
    let result = diff_with_moves(old, new);

    let mods = pick_mods(&result);
    assert_eq!(mods.len(), 1, "expected one modification, got {result:#?}");
    assert_eq!(old_highlighted(mods[0], 0), vec!["    "]);
    assert_eq!(new_highlighted(mods[0], 0), vec!["        "]);
}

/// Added trailing whitespace is highlighted on the new side.
#[test]
fn trailing_whitespace_is_highlighted() {
    let old = "\
fn start_engine(engine: &mut Engine) {
    engine.start();
}
";
    let new = "\
fn start_engine(engine: &mut Engine) {
    engine.start();  
}
";
    let result = diff_with_moves(old, new);

    let mods = pick_mods(&result);
    assert_eq!(mods.len(), 1, "expected one modification, got {result:#?}");
    assert_eq!(old_highlighted(mods[0], 0), Vec::<&str>::new());
    assert_eq!(new_highlighted(mods[0], 0), vec!["  "]);
}

/// Inside a move, which ignores surrounding whitespace, a re-indented and
/// edited line highlights its words and not its indentation.
#[test]
fn reindented_move_highlights_only_words() {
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
    let moved_old = "\
fn small_function(input: &Input) -> Output {
    let alpha = compute_alpha_value(input);
    let beta = compute_beta_value(input);
    let gamma = compute_gamma_value(input);
    let delta = compute_delta_value(input);
    Output::combine(alpha, beta, gamma, delta)
}
";
    let moved_new: String = moved_old
        .replace("(input);\n    let gamma", "(input, &cache);\n    let gamma")
        .lines()
        .map(|l| format!("    {l}\n"))
        .collect();
    let old = format!("{moved_old}\n{anchor}");
    let new = format!("{anchor}\nimpl Pipeline {{\n{moved_new}}}\n");
    let result = diff_with_moves(&old, &new);

    let mv = pick_moves(&result);
    assert_eq!(mv.len(), 1, "expected one move, got {result:#?}");
    let inner = &mv[0].inner_line_diff;
    assert_eq!(inner.len(), 1, "expected one inner hunk, got {inner:#?}");
    assert_eq!(old_highlighted(&inner[0], 0), Vec::<&str>::new());
    assert_eq!(new_highlighted(&inner[0], 0), vec![", &cache"]);
}

/// The per-line highlights computed in one pass match the ones computed line by line.
#[test]
fn highlights_by_line_match_highlights_for_line() {
    let result = diff_with_moves(CALL_ON_ONE_LINE, CALL_SPLIT_OVER_THREE_LINES);

    for h in all_hunks(&result) {
        let old_by_line = h.old_highlights_by_line();
        let new_by_line = h.new_highlights_by_line();
        for (i, highlights) in old_by_line.iter().enumerate() {
            assert_eq!(*highlights, h.old_highlights_for_line(i), "in {h:#?}");
        }
        for (i, highlights) in new_by_line.iter().enumerate() {
            assert_eq!(*highlights, h.new_highlights_for_line(i), "in {h:#?}");
        }
    }
}

/// A new line after an edited one, sharing only a word with it, is a plain
/// addition with no word highlights.
#[test]
fn added_line_after_an_edited_line_is_a_plain_addition() {
    let old = "\
fn compute(x: u32) -> u32 {
    let doubled = x * 2;
    let shifted = doubled + OFFSET;
    shifted
}
";
    let new = "\
fn compute(x: u32) -> u32 {
    let doubled = x * 2;
    let shifted = doubled + OFFSET + 1;
    log_value(shifted);
    shifted
}
";
    let result = diff_with_moves(old, new);

    let adds = pick_additions(&result);
    assert_eq!(adds.len(), 1, "expected one addition, got {result:#?}");
    assert_eq!(
        adds[0].new_content,
        vec!["    log_value(shifted);".to_string()]
    );
    assert!(adds[0].inner_word_diff.is_empty());
    let mods = pick_mods(&result);
    assert_eq!(mods.len(), 1, "expected one modification, got {result:#?}");
    assert_eq!(new_highlighted(mods[0], 0), vec!["+ 1"]);
}
