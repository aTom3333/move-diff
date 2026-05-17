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
                    for k in 0..rows {
                        let left = match h_old.old_content.get(k) {
                            Some(t) => Cell::real(old_i + k, t, '-'),
                            None => Cell::spacer(),
                        };
                        let right = match h_old.new_content.get(k) {
                            Some(t) => Cell::real(new_i + k, t, '+'),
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

        // Old side: deletion, or the old half of an unpaired modification
        // (cursor on the new side hasn't aligned yet -- degraded case).
        if let Some(h) = match old_events.get(&old_i) {
            Some(OldEvent::Deletion(h)) | Some(OldEvent::Modification(h)) => Some(*h),
            _ => None,
        } {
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

        // Old side: a moved block appears at its old position.  The new
        // content of the move is shown on the right as a phantom, with
        // the line number of where it actually lives in the new file.
        if let Some(OldEvent::MoveAtOld(m)) = old_events.get(&old_i) {
            let rows = m.old_lines.len().max(m.new_lines.len());
            for k in 0..rows {
                let left = match m.old_lines.get(k) {
                    Some(t) => Cell::real(old_i + k, t, '~'),
                    None => Cell::spacer(),
                };
                let right = match m.new_lines.get(k) {
                    Some(t) => Cell::phantom(m.new_range.start + k, t),
                    None => Cell::spacer(),
                };
                write_row(
                    out,
                    colour,
                    left,
                    Style::MoveReal,
                    right,
                    Style::MovePhantom,
                )?;
            }
            old_i += m.old_lines.len();
            continue;
        }

        // New side: addition, or the new half of an unpaired modification.
        if let Some(h) = match new_events.get(&new_i) {
            Some(NewEvent::Addition(h)) | Some(NewEvent::Modification(h)) => Some(*h),
            _ => None,
        } {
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

        // New side: a moved block appears at its new position.  The old
        // content of the move is shown on the left as a phantom, with the
        // line number of where it actually lives in the old file.
        if let Some(NewEvent::MoveAtNew(m)) = new_events.get(&new_i) {
            let rows = m.old_lines.len().max(m.new_lines.len());
            for k in 0..rows {
                let left = match m.old_lines.get(k) {
                    Some(t) => Cell::phantom(m.old_range.start + k, t),
                    None => Cell::spacer(),
                };
                let right = match m.new_lines.get(k) {
                    Some(t) => Cell::real(new_i + k, t, '~'),
                    None => Cell::spacer(),
                };
                write_row(
                    out,
                    colour,
                    left,
                    Style::MovePhantom,
                    right,
                    Style::MoveReal,
                )?;
            }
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
// Cells and styling
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Style {
    None,
    DeletionReal,
    AdditionReal,
    MoveReal,
    MovePhantom,
}

impl Style {
    fn codes(self) -> &'static str {
        match self {
            Style::None => "",
            Style::DeletionReal => RED,
            Style::AdditionReal => GREEN,
            Style::MoveReal => CYAN,
            Style::MovePhantom => DIM_CYAN,
        }
    }
}

// Silence unused-variant warnings: these are kept for the future modification-
// grouping work but the algorithm does not produce them yet.
#[allow(dead_code)]
const _UNUSED_DIM_STYLES: (&str, &str) = (DIM_RED, DIM_GREEN);

struct Cell<'a> {
    /// `None` = phantom or pure spacer (gutter shows blanks).
    line_no: Option<usize>,
    /// `""` = pure spacer (no visible content).
    text: &'a str,
    /// Single-char tag printed before the text: `+` added, `-` removed,
    /// `~` moved (real side), `#` phantom of a move, `' '` context or
    /// spacer.
    marker: char,
}

impl<'a> Cell<'a> {
    fn real(line_no: usize, text: &'a str, marker: char) -> Self {
        Self {
            line_no: Some(line_no),
            text,
            marker,
        }
    }
    fn phantom(line_no: usize, text: &'a str) -> Self {
        Self {
            line_no: Some(line_no),
            text,
            marker: '#',
        }
    }
    fn spacer() -> Self {
        Self {
            line_no: None,
            text: "",
            marker: ' ',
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
    write_text(out, colour, left.marker, left.text, left_style)?;
    out.write_all(VBAR.as_bytes())?;
    write_gutter(out, colour, right.line_no, right_style)?;
    out.write_all(VBAR.as_bytes())?;
    write_text(out, colour, right.marker, right.text, right_style)?;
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
    if colour && matches!(style, Style::MovePhantom) {
        write!(out, "{}{}{}", style.codes(), formatted, RESET)
    } else {
        out.write_all(formatted.as_bytes())
    }
}

fn write_text<W: Write>(
    out: &mut W,
    colour: bool,
    marker: char,
    text: &str,
    style: Style,
) -> io::Result<()> {
    let formatted = format_text(text, TEXT_WIDTH);
    if colour && !matches!(style, Style::None) {
        write!(out, "{}{} {}{}", style.codes(), marker, formatted, RESET)
    } else {
        write!(out, "{} {}", marker, formatted)
    }
}

/// Pad `text` to exactly `width` display characters (truncating if longer).
/// Control characters are replaced by a space.  This is a deliberately simple
/// model that assumes one display column per `char`; tabs and double-width
/// characters are approximated as one column.
fn format_text(text: &str, width: usize) -> String {
    let mut out = String::with_capacity(width);
    let mut count = 0usize;
    for c in text.chars() {
        if count >= width {
            break;
        }
        out.push(if c.is_control() { ' ' } else { c });
        count += 1;
    }
    while count < width {
        out.push(' ');
        count += 1;
    }
    out
}
