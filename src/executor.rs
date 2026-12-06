use anyhow::Result;
use std::process::Command;

/// Invoke `ninja -f <build_file>` and surface any failure.
pub fn execute(build_file: &str) -> Result<()> {
    let status = Command::new("ninja")
        .arg("-f")
        .arg(build_file)
        .status()
        .map_err(|error| anyhow::anyhow!("failed to start ninja: {error}"))?;

    if !status.success() {
        anyhow::bail!("ninja exited with status: {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execute_missing_file_fails() {
        assert!(execute("/nonexistent/build.ninja").is_err());
    }
}
