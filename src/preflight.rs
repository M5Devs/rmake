use anyhow::{bail, Result};
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::parser;

const DEFAULT_EDITION: &str = "2021";

/// Run `rustc --emit=metadata` on every source of every target to catch
/// syntax and type errors instantly, before invoking ninja.
///
/// Metadata is emitted into a short-lived temporary directory so nothing
/// is left behind in the project.
pub fn preflight(rmakefile: &parser::RMakefile) -> Result<()> {
    let edition = rmakefile
        .project
        .as_ref()
        .map(|project| project.edition.as_str())
        .unwrap_or(DEFAULT_EDITION);

    let tmp_dir = std::env::temp_dir().join(format!(
        "rmake-preflight-{}",
        std::process::id()
    ));
    fs::create_dir_all(&tmp_dir)?;

    let result = (|| -> Result<()> {
        for executable in &rmakefile.executables {
            for source in &executable.sources {
                run_metadata_check(edition, source, &tmp_dir)?;
            }
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

fn run_metadata_check(edition: &str, source: &str, out_dir: &Path) -> Result<()> {
    let path = Path::new(source);
    if !path.exists() {
        bail!("source file '{source}' does not exist");
    }

    let mut command = Command::new("rustc");
    command
        .arg("--edition")
        .arg(edition)
        .arg("--emit=metadata")
        .arg("--out-dir")
        .arg(out_dir)
        .arg(source);

    let output = command
        .output()
        .map_err(|error| anyhow::anyhow!("failed to execute rustc: {error}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("preflight check failed for '{source}':\n{stderr}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_edition_is_2021() {
        assert_eq!(DEFAULT_EDITION, "2021");
    }
}