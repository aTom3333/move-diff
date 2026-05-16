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
    if args.len() != 3 {
        let prog = args.first().map(String::as_str).unwrap_or("move-diff");
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("usage: {prog} <old> <new>"),
        ));
    }

    let old = fs::read_to_string(&args[1])?;
    let new = fs::read_to_string(&args[2])?;
    let entries = move_diff::diff_with_moves(&old, &new);

    let stdout = io::stdout();
    let colour = stdout.is_terminal();
    let mut handle = stdout.lock();
    move_diff::render::side_by_side(&old, &new, &entries, &mut handle, colour)
}
