//! `rocaos doctor`: the report of `rocaos_cli::doctor`; exit code 3 if it found damage.

use rocaos_cli::{doctor, Error, Result, EXIT_CORRUPTION};

use super::{emit, line, path, Args};

pub fn run(args: &Args) -> Result<()> {
    args.allow(&["--json"])?;
    let [dir] = args.exactly(1)?;
    let report = doctor::diagnose(path(dir))?;
    if args.has("--json") {
        line(report.json())?;
    } else {
        emit(report.text().as_bytes())?;
    }
    if report.healthy() {
        Ok(())
    } else {
        Err(Error::new(EXIT_CORRUPTION, "corruption: doctor found damage"))
    }
}
