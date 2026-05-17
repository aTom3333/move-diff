//! Renderer tests.  These forge `DiffEntry` values directly to cover
//! shapes the algorithm doesn't produce yet (notably grouped
//! modifications).

use crate::*;

fn render(old: &str, new: &str, entries: &[DiffEntry]) -> String {
    let mut buf = Vec::new();
    render::side_by_side(old, new, entries, &mut buf, false).unwrap();
    String::from_utf8(buf).expect("renderer output must be valid UTF-8")
}

/// Find the line of the rendered output that contains `needle` on the LEFT
/// side.  A rendered row has the shape
/// `<gutter> │ <left-text> │ <gutter> │ <right-text>`, so "the left side"
/// is everything between the first and second ` │ ` separators.
fn line_with_left(output: &str, needle: &str) -> String {
    const SEP: &str = " │ ";
    output
        .lines()
        .find(|l| {
            let Some(first) = l.find(SEP) else {
                return false;
            };
            let after_first = first + SEP.len();
            let Some(rel) = l[after_first..].find(SEP) else {
                return false;
            };
            let second = after_first + rel;
            l[after_first..second].contains(needle)
        })
        .unwrap_or_else(|| panic!("no row had {needle:?} on the left, got:\n{output}"))
        .to_string()
}

/// A `LineHunk` with both old_content and new_content populated must render
/// as a single row band where each pair (old line, new line) appears on
/// the SAME row -- `-` on the left, `+` on the right.  This is the
/// "grouped modification" shape the algorithm does not yet emit but the
/// renderer must handle.
#[test]
fn paired_modification_renders_old_and_new_on_same_row() {
    let old = "\
fn config_buffer_size() -> usize {
    8192
}
";
    let new = "\
fn config_buffer_size() -> usize {
    16384
}
";
    let entries = vec![DiffEntry::Hunk(LineHunk {
        old_range: LineRange::new(2, 3),
        new_range: LineRange::new(2, 3),
        old_content: vec!["    8192".to_string()],
        new_content: vec!["    16384".to_string()],
        inner_word_diff: Vec::new(),
    })];

    let output = render(old, new, &entries);

    // The row that holds the old line must ALSO hold the new line: the
    // modification is rendered as a single paired row, not two rows.
    let row = line_with_left(&output, "8192");
    assert!(
        row.contains("16384"),
        "the modification must be on a single row; got row {row:?} in full output:\n{output}"
    );
    assert!(
        row.contains("- "),
        "row should carry the `-` marker on the left: {row:?}"
    );
    assert!(
        row.contains("+ "),
        "row should carry the `+` marker on the right: {row:?}"
    );

    // Unchanged context above and below must still render with the ` ` marker.
    assert!(
        output.lines().any(|l| l.contains("fn config_buffer_size")),
        "context line above must appear in the output"
    );
}

/// When `old_content` and `new_content` have different lengths the paired
/// rendering pads the shorter side with spacer rows (no line number, no
/// marker).
#[test]
fn paired_modification_with_unequal_sides_pads_with_spacers() {
    let old = "\
fn before() {
    a
    b
}
";
    let new = "\
fn before() {
    x
}
";
    // 2 old lines (a, b) replaced by 1 new line (x).
    let entries = vec![DiffEntry::Hunk(LineHunk {
        old_range: LineRange::new(2, 4),
        new_range: LineRange::new(2, 3),
        old_content: vec!["    a".to_string(), "    b".to_string()],
        new_content: vec!["    x".to_string()],
        inner_word_diff: Vec::new(),
    })];

    let output = render(old, new, &entries);

    // The first paired row carries `a` on the left and `x` on the right.
    let row_a = line_with_left(&output, "    a");
    assert!(row_a.contains("    x"), "first paired row: {row_a:?}");

    // The second paired row carries `b` on the left and a spacer on the
    // right (so no `x`, no `+`, no right-side line number for that row).
    let row_b = line_with_left(&output, "    b");
    assert!(
        !row_b.contains("    x"),
        "second paired row must not duplicate the new line: {row_b:?}"
    );
    // Only one `+ ` should appear in the whole output (on the row_a line).
    let plus_count = output.matches("+ ").count();
    assert_eq!(
        plus_count, 1,
        "expected exactly one `+ ` marker, got {plus_count}:\n{output}"
    );
}
