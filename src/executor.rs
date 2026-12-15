use crate::error::Result;
use std::process::Command;

/// Invoke `ninja -f <build_file>` and surface any failure.
pub fn execute(build_file: &str) -> Result<()> {
    execute_targets(build_file, &[])
}

/// Refresh the mtimes recorded in `.ninja_log` after RMake touches outputs.
pub fn restat(build_file: &str) -> Result<()> {
    let status = Command::new("ninja")
        .arg("-f")
        .arg(build_file)
        .arg("-t")
        .arg("restat")
        .status()
        .map_err(|error| anyhow!("failed to start ninja: {error}"))?;
    if !status.success() {
        bail!("ninja restat exited with status: {status}");
    }
    Ok(())
}

/// Invoke `ninja -f <build_file> <targets...>` and surface any failure.
pub fn execute_targets(build_file: &str, targets: &[String]) -> Result<()> {
    let resources = crate::resources::Resources::detect();
    let mut command = Command::new("ninja");
    command.arg("-f").arg(build_file);
    command.arg("-j").arg(resources.jobs.to_string());
    for target in targets {
        command.arg(target);
    }
    let status = command
        .status()
        .map_err(|error| anyhow!("failed to start ninja: {error}"))?;

    if !status.success() {
        bail!("ninja exited with status: {status}");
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
