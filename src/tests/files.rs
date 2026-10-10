//! Change sets of several files: moves between files and per-file hunks.

use super::*;

const PARSER: &str = "\
fn parse_header(input: &str) -> Header {
    let fields = input.split(':').collect::<Vec<_>>();
    let name = fields[0].trim().to_string();
    let value = fields[1].trim().to_string();
    Header { name, value }
}
";

const RENDERER: &str = "\
fn render_header(header: &Header, out: &mut String) {
    out.push_str(&header.name);
    out.push_str(\": \");
    out.push_str(&header.value);
    out.push('\\n');
}
";

const MAIN: &str = "\
fn main() {
    let header = parse_header(\"Content-Type: text/plain\");
    let mut out = String::new();
    render_header(&header, &mut out);
    println!(\"{out}\");
}
";

/// The source and destination paths of each move, with its first non-blank moved line.
fn move_paths(diff: &ChangeSetDiff) -> Vec<(&str, &str, &str)> {
    diff.moves
        .iter()
        .map(|m| {
            (
                diff.files[m.old_file].path.as_str(),
                diff.files[m.new_file].path.as_str(),
                m.hunk
                    .new_lines
                    .iter()
                    .find(|l| !l.is_empty())
                    .map_or("", String::as_str),
            )
        })
        .collect()
}

/// Splitting one file into two reports each moved function as a move into its new file.
#[test]
fn split_file_reports_moves_into_each_new_file() {
    let all = format!("{PARSER}\n{RENDERER}\n{MAIN}");
    let files = [
        FilePair {
            path: "main.rs",
            old: &all,
            new: MAIN,
        },
        FilePair {
            path: "parser.rs",
            old: "",
            new: PARSER,
        },
        FilePair {
            path: "renderer.rs",
            old: "",
            new: RENDERER,
        },
    ];
    let diff = diff_files(&files, &MoveConfig::default());

    let mut paths = move_paths(&diff);
    paths.sort();
    assert_eq!(
        paths,
        vec![
            (
                "main.rs",
                "parser.rs",
                "fn parse_header(input: &str) -> Header {"
            ),
            (
                "main.rs",
                "renderer.rs",
                "fn render_header(header: &Header, out: &mut String) {"
            ),
        ],
        "got {diff:#?}"
    );
    for m in &diff.moves {
        assert!(
            m.hunk.inner_line_diff.is_empty(),
            "moved unchanged, got {m:#?}"
        );
    }
    // Only the blank separators are left as changes.
    for file in &diff.files {
        for h in &file.hunks {
            assert!(
                h.old_content
                    .iter()
                    .chain(&h.new_content)
                    .all(|l| l.is_empty()),
                "only blank lines may change in {}, got {h:#?}",
                file.path
            );
        }
    }
}

/// Merging two files into one reports each part as a move from its old file.
#[test]
fn merged_files_report_moves_from_each_old_file() {
    let all = format!("{PARSER}\n{RENDERER}\n{MAIN}");
    let files = [
        FilePair {
            path: "main.rs",
            old: MAIN,
            new: &all,
        },
        FilePair {
            path: "parser.rs",
            old: PARSER,
            new: "",
        },
        FilePair {
            path: "renderer.rs",
            old: RENDERER,
            new: "",
        },
    ];
    let diff = diff_files(&files, &MoveConfig::default());

    let mut paths = move_paths(&diff);
    paths.sort();
    assert_eq!(
        paths,
        vec![
            (
                "parser.rs",
                "main.rs",
                "fn parse_header(input: &str) -> Header {"
            ),
            (
                "renderer.rs",
                "main.rs",
                "fn render_header(header: &Header, out: &mut String) {"
            ),
        ],
        "got {diff:#?}"
    );
}

/// A renamed file is one move of the whole file, with nothing else changed.
#[test]
fn renamed_file_is_one_whole_file_move() {
    let files = [
        FilePair {
            path: "header.rs",
            old: PARSER,
            new: "",
        },
        FilePair {
            path: "parse.rs",
            old: "",
            new: PARSER,
        },
    ];
    let diff = diff_files(&files, &MoveConfig::default());

    assert_eq!(diff.moves.len(), 1, "got {diff:#?}");
    let m = &diff.moves[0];
    assert_eq!(diff.files[m.old_file].path, "header.rs");
    assert_eq!(diff.files[m.new_file].path, "parse.rs");
    assert_eq!(m.hunk.old_range, LineRange::new(1, 7));
    assert_eq!(m.hunk.new_range, LineRange::new(1, 7));
    assert!(
        diff.files.iter().all(|f| f.hunks.is_empty()),
        "got {diff:#?}"
    );
}

/// Hunk and move ranges count lines from the start of their own file.
#[test]
fn ranges_are_local_to_each_file() {
    let old_second = format!("{MAIN}\n{RENDERER}");
    let new_second = format!("{}\n{RENDERER}", MAIN.replace("text/plain", "text/html"));
    let files = [
        FilePair {
            path: "first.rs",
            old: PARSER,
            new: &PARSER.replace("trim()", "trim_start()"),
        },
        FilePair {
            path: "second.rs",
            old: &old_second,
            new: &new_second,
        },
    ];
    let diff = diff_files(&files, &MoveConfig::default());

    assert!(diff.moves.is_empty(), "got {diff:#?}");
    let first = &diff.files[0].hunks;
    assert_eq!(first.len(), 1, "got {first:#?}");
    assert_eq!(first[0].old_range, LineRange::new(3, 5));
    let second = &diff.files[1].hunks;
    assert_eq!(second.len(), 1, "got {second:#?}");
    assert_eq!(second[0].old_range, LineRange::new(2, 3));
    assert_eq!(second[0].new_range, LineRange::new(2, 3));
}

/// Code that lands at the same line number in another file is still a move.
#[test]
fn same_position_in_another_file_is_a_move() {
    let files = [
        FilePair {
            path: "a.rs",
            old: &format!("{MAIN}\n{PARSER}"),
            new: MAIN,
        },
        FilePair {
            path: "b.rs",
            old: MAIN,
            new: &format!("{MAIN}\n{PARSER}"),
        },
    ];
    let diff = diff_files(&files, &MoveConfig::default());

    assert_eq!(
        move_paths(&diff),
        vec![("a.rs", "b.rs", "fn parse_header(input: &str) -> Header {")],
        "got {diff:#?}"
    );
}

/// A license header found in every file is boilerplate: a deleted and a new file
/// sharing it, and a single other line, are not one moving into the other.
#[test]
fn boilerplate_header_does_not_make_a_move() {
    let header = "\
// Copyright (C) Example Corporation. All rights reserved.
// This file is part of the example product and is proprietary information.
// Do not reproduce or disclose this file without written consent.
// ----------------------------------------------------------------------------
";
    let unchanged: Vec<String> = (0..18)
        .map(|k| format!("{header}\nfn unchanged_function_{k}() -> u32 {{\n    {k}\n}}\n"))
        .collect();
    let deleted = format!(
        "{header}#include \"settings/legacy_store.h\"\n\nfn load_legacy_settings() -> Settings {{\n    LegacyStore::open().read_all()\n}}\n"
    );
    let added = format!(
        "{header}#include \"settings/legacy_store.h\"\n\nfn render_preview(frame: &Frame) -> Image {{\n    frame.rasterize_at(Scale::Preview)\n}}\n"
    );
    let paths: Vec<String> = (0..18).map(|k| format!("unchanged_{k}.rs")).collect();
    let mut files: Vec<FilePair> = paths
        .iter()
        .zip(&unchanged)
        .map(|(path, text)| FilePair {
            path,
            old: text,
            new: text,
        })
        .collect();
    files.push(FilePair {
        path: "legacy.rs",
        old: &deleted,
        new: "",
    });
    files.push(FilePair {
        path: "preview.rs",
        old: "",
        new: &added,
    });
    let diff = diff_files(&files, &MoveConfig::default());

    assert!(diff.moves.is_empty(), "got {:#?}", diff.moves);
}
