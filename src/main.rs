use std::io::{self, IsTerminal, Write};
use std::{env, fs, process};

fn main() {
    if let Err(e) = run() {
        let mut stderr = io::stderr();
        let _ = writeln!(stderr, "{e}");
        process::exit(1);
    }
}

fn run() -> io::Result<()> {
    let args: Vec<String> = env::args().collect();
    let prog = args.first().map(String::as_str).unwrap_or("move-diff");
    match args.get(1).map(String::as_str) {
        Some("--commit") if args.len() == 3 || args.len() == 4 => {
            let repository = args.get(3).map_or(".", String::as_str);
            commit(&args[2], repository)
        }
        _ if args.len() == 3 => files(&args[1], &args[2]),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "usage: {prog} <old> <new>\n       {prog} --commit <revision or from..to> [repository]"
            ),
        )),
    }
}

fn files(old_path: &str, new_path: &str) -> io::Result<()> {
    let old = fs::read_to_string(old_path)?;
    let new = fs::read_to_string(new_path)?;
    let entries = move_diff::diff_with_moves(&old, &new);

    let stdout = io::stdout();
    let colour = stdout.is_terminal();
    let mut handle = stdout.lock();
    move_diff::render::side_by_side(&old, &new, &entries, &mut handle, colour)
}

#[cfg(not(feature = "git"))]
fn commit(_revision: &str, _repository: &str) -> io::Result<()> {
    Err(io::Error::other(
        "--commit needs move-diff built with the `git` feature",
    ))
}

/// List the hunks and moves of each file `revision` changes.
#[cfg(feature = "git")]
fn commit(revision: &str, repository: &str) -> io::Result<()> {
    use move_diff::{LineRange, MoveConfig, git};

    let files = git::commit_changes(std::path::Path::new(repository), revision)
        .map_err(io::Error::other)?;
    let pairs: Vec<move_diff::FilePair> = files.iter().map(git::ChangedFile::as_pair).collect();
    let diff = move_diff::diff_files(&pairs, &MoveConfig::default());

    let lines = |range: &LineRange| {
        if range.is_empty() {
            "-".to_string()
        } else {
            format!("{}-{}", range.start, range.end - 1)
        }
    };
    let stdout = io::stdout();
    let mut out = stdout.lock();
    writeln!(
        out,
        "{} files, {} moves",
        diff.files.len(),
        diff.moves.len()
    )?;
    for (index, file) in diff.files.iter().enumerate() {
        writeln!(out, "== {}", file.path)?;
        for m in diff.moves.iter().filter(|m| m.old_file == index) {
            writeln!(
                out,
                "-> old {} moved to {} {}",
                lines(&m.hunk.old_range),
                diff.files[m.new_file].path,
                lines(&m.hunk.new_range)
            )?;
        }
        for m in diff.moves.iter().filter(|m| m.new_file == index) {
            writeln!(
                out,
                "<- new {} moved from {} {}",
                lines(&m.hunk.new_range),
                diff.files[m.old_file].path,
                lines(&m.hunk.old_range)
            )?;
            for inner in &m.hunk.inner_line_diff {
                writeln!(
                    out,
                    "   @@ old {} new {} (in the move)",
                    lines(&inner.old_range),
                    lines(&inner.new_range)
                )?;
                for line in &inner.old_content {
                    writeln!(out, "   - {line}")?;
                }
                for line in &inner.new_content {
                    writeln!(out, "   + {line}")?;
                }
            }
        }
        for hunk in &file.hunks {
            writeln!(
                out,
                "@@ old {} new {}",
                lines(&hunk.old_range),
                lines(&hunk.new_range)
            )?;
            for line in &hunk.old_content {
                writeln!(out, "- {line}")?;
            }
            for line in &hunk.new_content {
                writeln!(out, "+ {line}")?;
            }
        }
    }
    Ok(())
}
