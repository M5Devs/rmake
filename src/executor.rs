use crate::error::Result;
use crate::native;

/// Invoke `ninja -f <build_file>` and surface any failure.
pub fn execute(build_file: &str) -> Result<()> {
    execute_targets(build_file, &[])
}

/// Refresh the mtimes recorded in `.ninja_log` after RMake touches outputs.
pub fn restat(build_file: &str) -> Result<()> {
    let args = vec![
        "-f".to_string(),
        build_file.to_string(),
        "-t".to_string(),
        "restat".to_string(),
    ];
    let code = native::spawn("ninja", &args, &[])
        .map_err(|error| anyhow!("failed to start ninja: {error}"))?;
    if code != 0 {
        bail!("ninja restat exited with status: {code}");
    }
    Ok(())
}

/// Invoke `ninja -f <build_file> <targets...>` and surface any failure.
pub fn execute_targets(build_file: &str, targets: &[String]) -> Result<()> {
    let resources = crate::resources::Resources::detect();
    let mut args = vec![
        "-f".to_string(),
        build_file.to_string(),
        "-j".to_string(),
        resources.jobs.to_string(),
    ];
    args.extend(targets.iter().cloned());
    let code = native::spawn("ninja", &args, &[])
        .map_err(|error| anyhow!("failed to start ninja: {error}"))?;
    if code != 0 {
        bail!("ninja exited with status: {code}");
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
