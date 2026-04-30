use std::{fs, io, path::Path};

use imara_diff::{Algorithm, BasicLineDiffPrinter, Diff, InternedInput, UnifiedDiffConfig};

pub fn diff_files(before: &Path, after: &Path) -> io::Result<()> {
    let before = fs::read_to_string(before)?;
    let after = fs::read_to_string(after)?;

    let input = InternedInput::new(before.as_str(), after.as_str());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);

    let printer = BasicLineDiffPrinter(&input.interner);
    let output = diff.unified_diff(&printer, UnifiedDiffConfig::default(), &input);
    print!("{output}");

    Ok(())
}
