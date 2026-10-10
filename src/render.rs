//! Side-by-side terminal renderer for `Vec<DiffEntry>`.
//!
//! Implements the "double phantom" model from `rendering-notes.org` adapted to
//! plain text + ANSI styling: each `MoveHunk` appears at both its old and new
//! position, with the side that doesn't have real content rendered as a dim
//! phantom of the other side's content.
//!
//! The renderer makes a single linear pass with two cursors `(old_i, new_i)`,
//! consulting a position-indexed map of events to decide what to emit at each
//! step.  When the cursors are both on unchanged context the cursors advance
//! together; otherwise whichever side has a pending event (deletion at old_i,
//! addition at new_i, move-at-old at old_i, move-at-new at new_i) is processed
//! first and only that cursor advances.

use std::collections::HashMap;
use std::io::{self, Write};
use std::ops::Range;

use crate::{DiffEntry, LineHunk, MoveHunk};

const LINE_NO_WIDTH: usize = 5;
const TEXT_WIDTH: usize = 70;
const VBAR: &str = " │ ";

// SGR codes.
const RESET: &str = "\x1b[0m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";
const DIM_RED: &str = "\x1b[2;31m";
const DIM_GREEN: &str = "\x1b[2;32m";
const DIM_CYAN: &str = "\x1b[2;36m";
const REVERSE: &str = "\x1b[7m";
const NO_REVERSE: &str = "\x1b[27m";

pub fn side_by_side<W: Write>(
    old: &str,
    new: &str,
    entries: &[DiffEntry],
    out: &mut W,
    colour: bool,
) -> io::Result<()> {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let (old_events, new_events) = index_events(entries);

    let mut old_i: usize = 1;
    let mut new_i: usize = 1;

    loop {
        let old_done = old_i > old_lines.len();
        let new_done = new_i > new_lines.len();
        if old_done && new_done {
            break;
        }

        // Priority 0: paired modification.  When both cursors are
        // aligned at the same LineHunk (`Modification` on both sides
        // pointing at the same hunk) emit max(old_len, new_len) rows
        // with `-` on the left and `+` on the right.
        if let Some(OldEvent::Modification(h_old)) = old_events.get(&old_i) {
            if let Some(NewEvent::Modification(h_new)) = new_events.get(&new_i) {
                if std::ptr::eq(*h_old as *const _, *h_new as *const _) {
                    let rows = h_old.old_content.len().max(h_old.new_content.len());
                    let mut old_highlights = h_old.old_highlights_by_line().into_iter();
                    let mut new_highlights = h_old.new_highlights_by_line().into_iter();
                    for k in 0..rows {
                        let left = match h_old.old_content.get(k) {
                            Some(t) => Cell::real(old_i + k, t, '-')
                                .highlighted(old_highlights.next().unwrap_or_default()),
                            None => Cell::spacer(),
                        };
                        let right = match h_old.new_content.get(k) {
                            Some(t) => Cell::real(new_i + k, t, '+')
                                .highlighted(new_highlights.next().unwrap_or_default()),
                            None => Cell::spacer(),
                        };
                        write_row(
                            out,
                            colour,
                            left,
                            Style::DeletionReal,
                            right,
                            Style::AdditionReal,
                        )?;
                    }
                    old_i += h_old.old_content.len();
                    new_i += h_old.new_content.len();
                    continue;
                }
            }
        }

        // Old side: a deletion. An unpaired modification falls through so the
        // pending addition is drawn first and the two sides then pair.
        if let Some(OldEvent::Deletion(h)) = old_events.get(&old_i) {
            for (k, line) in h.old_content.iter().enumerate() {
                write_row(
                    out,
                    colour,
                    Cell::real(old_i + k, line, '-'),
                    Style::DeletionReal,
                    Cell::spacer(),
                    Style::None,
                )?;
            }
            old_i += h.old_content.len();
            continue;
        }

        // Old side: a moved block at its old position.
        if let Some(OldEvent::MoveAtOld(m)) = old_events.get(&old_i) {
            render_move(out, colour, m, true)?;
            old_i += m.old_lines.len();
            continue;
        }

        // New side: an addition.
        if let Some(NewEvent::Addition(h)) = new_events.get(&new_i) {
            for (k, line) in h.new_content.iter().enumerate() {
                write_row(
                    out,
                    colour,
                    Cell::spacer(),
                    Style::None,
                    Cell::real(new_i + k, line, '+'),
                    Style::AdditionReal,
                )?;
            }
            new_i += h.new_content.len();
            continue;
        }

        // New side: a moved block at its new position.
        if let Some(NewEvent::MoveAtNew(m)) = new_events.get(&new_i) {
            render_move(out, colour, m, false)?;
            new_i += m.new_lines.len();
            continue;
        }

        // Default: paired context line.  Degrade gracefully if one side runs
        // out before the other (which shouldn't happen for a well-formed
        // diff, but is harmless).
        let left = if !old_done {
            Cell::real(old_i, old_lines[old_i - 1], ' ')
        } else {
            Cell::spacer()
        };
        let right = if !new_done {
            Cell::real(new_i, new_lines[new_i - 1], ' ')
        } else {
            Cell::spacer()
        };
        write_row(out, colour, left, Style::None, right, Style::None)?;
        if !old_done {
            old_i += 1;
        }
        if !new_done {
            new_i += 1;
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Event index
// ---------------------------------------------------------------------------

enum OldEvent<'a> {
    Deletion(&'a LineHunk),
    /// Old side of a paired modification (both `old_content` and
    /// `new_content` populated).  Indexed in both `old_events` and
    /// `new_events`; the walk pairs them when both cursors are aligned and
    /// otherwise falls back to per-side emission.
    Modification(&'a LineHunk),
    MoveAtOld(&'a MoveHunk),
}

enum NewEvent<'a> {
    Addition(&'a LineHunk),
    Modification(&'a LineHunk),
    MoveAtNew(&'a MoveHunk),
}

fn index_events(
    entries: &[DiffEntry],
) -> (HashMap<usize, OldEvent<'_>>, HashMap<usize, NewEvent<'_>>) {
    let mut old_events: HashMap<usize, OldEvent> = HashMap::new();
    let mut new_events: HashMap<usize, NewEvent> = HashMap::new();
    for entry in entries {
        match entry {
            DiffEntry::Hunk(h) => {
                let has_old = !h.old_content.is_empty();
                let has_new = !h.new_content.is_empty();
                if has_old && has_new {
                    // Grouped modification: index in both maps, pairing
                    // happens in the walk.
                    old_events.insert(h.old_range.start, OldEvent::Modification(h));
                    new_events.insert(h.new_range.start, NewEvent::Modification(h));
                } else if has_old {
                    old_events.insert(h.old_range.start, OldEvent::Deletion(h));
                } else if has_new {
                    new_events.insert(h.new_range.start, NewEvent::Addition(h));
                }
            }
            DiffEntry::Move(m) => {
                old_events.insert(m.old_range.start, OldEvent::MoveAtOld(m));
                new_events.insert(m.new_range.start, NewEvent::MoveAtNew(m));
            }
        }
    }
    (old_events, new_events)
}

// ---------------------------------------------------------------------------
// Move rendering (with inner line diff)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum InnerKind {
    Context,
    Modification,
    Deletion,
    Addition,
}

#[derive(Clone, Copy)]
enum Column {
    Old,
    New,
}

/// One side of a row inside a moved block: block-relative offset, text and word highlights.
type InnerLine<'a> = (usize, &'a str, Vec<Range<usize>>);

/// One rendered row inside a moved block.
struct InnerRow<'a> {
    old: Option<InnerLine<'a>>,
    new: Option<InnerLine<'a>>,
    kind: InnerKind,
}

/// Align a moved block's two sides into rows using its inner line diff.
fn move_inner_rows(m: &MoveHunk) -> Vec<InnerRow<'_>> {
    let mut rows = Vec::new();
    let mut oi = 0usize;
    let mut ni = 0usize;

    for h in &m.inner_line_diff {
        let h_old_start = h.old_range.start - 1;
        let h_new_start = h.new_range.start - 1;
        while oi < h_old_start && ni < h_new_start {
            rows.push(InnerRow {
                old: Some((oi, m.old_lines[oi].as_str(), Vec::new())),
                new: Some((ni, m.new_lines[ni].as_str(), Vec::new())),
                kind: InnerKind::Context,
            });
            oi += 1;
            ni += 1;
        }

        let has_old = !h.old_content.is_empty();
        let has_new = !h.new_content.is_empty();
        match (has_old, has_new) {
            (true, true) => {
                let n = h.old_content.len().max(h.new_content.len());
                let mut old_highlights = h.old_highlights_by_line().into_iter();
                let mut new_highlights = h.new_highlights_by_line().into_iter();
                for k in 0..n {
                    let old = old_highlights
                        .next()
                        .map(|highlights| (oi + k, m.old_lines[oi + k].as_str(), highlights));
                    let new = new_highlights
                        .next()
                        .map(|highlights| (ni + k, m.new_lines[ni + k].as_str(), highlights));
                    rows.push(InnerRow {
                        old,
                        new,
                        kind: InnerKind::Modification,
                    });
                }
                oi += h.old_content.len();
                ni += h.new_content.len();
            }
            (true, false) => {
                for k in 0..h.old_content.len() {
                    rows.push(InnerRow {
                        old: Some((oi + k, m.old_lines[oi + k].as_str(), Vec::new())),
                        new: None,
                        kind: InnerKind::Deletion,
                    });
                }
                oi += h.old_content.len();
            }
            (false, true) => {
                for k in 0..h.new_content.len() {
                    rows.push(InnerRow {
                        old: None,
                        new: Some((ni + k, m.new_lines[ni + k].as_str(), Vec::new())),
                        kind: InnerKind::Addition,
                    });
                }
                ni += h.new_content.len();
            }
            (false, false) => {}
        }
    }

    while oi < m.old_lines.len() && ni < m.new_lines.len() {
        rows.push(InnerRow {
            old: Some((oi, m.old_lines[oi].as_str(), Vec::new())),
            new: Some((ni, m.new_lines[ni].as_str(), Vec::new())),
            kind: InnerKind::Context,
        });
        oi += 1;
        ni += 1;
    }
    rows
}

/// Render a moved block, real on the old side when `anchor_old` and phantom on the other.
fn render_move<W: Write>(
    out: &mut W,
    colour: bool,
    m: &MoveHunk,
    anchor_old: bool,
) -> io::Result<()> {
    for row in move_inner_rows(m) {
        let (left, left_style) = move_cell(
            row.old,
            m.old_range.start,
            Column::Old,
            row.kind,
            anchor_old,
        );
        let (right, right_style) = move_cell(
            row.new,
            m.new_range.start,
            Column::New,
            row.kind,
            anchor_old,
        );
        write_row(out, colour, left, left_style, right, right_style)?;
    }
    Ok(())
}

/// Build the cell and style for one side of an inner move row.
fn move_cell<'a>(
    content: Option<InnerLine<'a>>,
    range_start: usize,
    column: Column,
    kind: InnerKind,
    anchor_old: bool,
) -> (Cell<'a>, Style) {
    let Some((offset, text, highlights)) = content else {
        return (Cell::spacer(), Style::None);
    };
    let line_no = range_start + offset;
    let is_anchor = match column {
        Column::Old => anchor_old,
        Column::New => !anchor_old,
    };
    let (marker, style) = match (kind, column) {
        (InnerKind::Context, _) => (
            '~',
            if is_anchor {
                Style::MoveReal
            } else {
                Style::MovePhantom
            },
        ),
        (_, Column::Old) => (
            '-',
            if is_anchor {
                Style::DeletionReal
            } else {
                Style::DeletionPhantom
            },
        ),
        (_, Column::New) => (
            '+',
            if is_anchor {
                Style::AdditionReal
            } else {
                Style::AdditionPhantom
            },
        ),
    };
    (
        Cell::real(line_no, text, marker).highlighted(highlights),
        style,
    )
}

// ---------------------------------------------------------------------------
// Cells and styling
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Style {
    None,
    DeletionReal,
    AdditionReal,
    DeletionPhantom,
    AdditionPhantom,
    MoveReal,
    MovePhantom,
}

impl Style {
    fn codes(self) -> &'static str {
        match self {
            Style::None => "",
            Style::DeletionReal => RED,
            Style::AdditionReal => GREEN,
            Style::DeletionPhantom => DIM_RED,
            Style::AdditionPhantom => DIM_GREEN,
            Style::MoveReal => CYAN,
            Style::MovePhantom => DIM_CYAN,
        }
    }

    /// Whether this style marks a phantom row.
    fn is_phantom(self) -> bool {
        matches!(
            self,
            Style::MovePhantom | Style::DeletionPhantom | Style::AdditionPhantom
        )
    }
}

struct Cell<'a> {
    /// `None` = phantom or pure spacer (gutter shows blanks).
    line_no: Option<usize>,
    /// `""` = pure spacer (no visible content).
    text: &'a str,
    /// Single-char tag printed before the text: `+` added, `-` removed,
    /// `~` moved, `' '` context or spacer.
    marker: char,
    /// Byte ranges of `text` shown in reverse video.
    highlights: Vec<Range<usize>>,
}

impl<'a> Cell<'a> {
    fn real(line_no: usize, text: &'a str, marker: char) -> Self {
        Self {
            line_no: Some(line_no),
            text,
            marker,
            highlights: Vec::new(),
        }
    }
    fn highlighted(self, highlights: Vec<Range<usize>>) -> Self {
        Self { highlights, ..self }
    }
    fn spacer() -> Self {
        Self {
            line_no: None,
            text: "",
            marker: ' ',
            highlights: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Row writer
// ---------------------------------------------------------------------------

fn write_row<W: Write>(
    out: &mut W,
    colour: bool,
    left: Cell,
    left_style: Style,
    right: Cell,
    right_style: Style,
) -> io::Result<()> {
    write_gutter(out, colour, left.line_no, left_style)?;
    out.write_all(VBAR.as_bytes())?;
    write_text(out, colour, &left, left_style)?;
    out.write_all(VBAR.as_bytes())?;
    write_gutter(out, colour, right.line_no, right_style)?;
    out.write_all(VBAR.as_bytes())?;
    write_text(out, colour, &right, right_style)?;
    writeln!(out)
}

fn write_gutter<W: Write>(
    out: &mut W,
    colour: bool,
    line_no: Option<usize>,
    style: Style,
) -> io::Result<()> {
    let formatted = match line_no {
        Some(n) => format!("{:>width$}", n, width = LINE_NO_WIDTH),
        None => format!("{:width$}", "", width = LINE_NO_WIDTH),
    };
    // Dim the gutter on phantom rows so the "real" gutters stand out.
    if colour && style.is_phantom() {
        write!(out, "{}{}{}", style.codes(), formatted, RESET)
    } else {
        out.write_all(formatted.as_bytes())
    }
}

fn write_text<W: Write>(out: &mut W, colour: bool, cell: &Cell, style: Style) -> io::Result<()> {
    let marker = cell.marker;
    if colour && !matches!(style, Style::None) {
        let formatted = format_text(cell.text, TEXT_WIDTH, &cell.highlights);
        write!(out, "{}{} {}{}", style.codes(), marker, formatted, RESET)
    } else {
        let formatted = format_text(cell.text, TEXT_WIDTH, &[]);
        write!(out, "{} {}", marker, formatted)
    }
}

/// Pad `text` to `width` characters (truncating if longer), with the `highlights` byte ranges
/// in reverse video and control characters as spaces.
/// Every `char` counts as one column, tabs and double-width characters included.
fn format_text(text: &str, width: usize, highlights: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(width);
    let mut count = 0usize;
    let mut reversed = false;
    let mut remaining = highlights.iter().peekable();
    for (offset, c) in text.char_indices() {
        if count >= width {
            break;
        }
        while remaining.next_if(|r| r.end <= offset).is_some() {}
        let highlighted = remaining.peek().is_some_and(|r| r.start <= offset);
        if highlighted != reversed {
            out.push_str(if highlighted { REVERSE } else { NO_REVERSE });
            reversed = highlighted;
        }
        out.push(if c.is_control() { ' ' } else { c });
        count += 1;
    }
    if reversed {
        out.push_str(NO_REVERSE);
    }
    while count < width {
        out.push(' ');
        count += 1;
    }
    out
}
