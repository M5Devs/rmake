use crate::error::Result;
use std::path::Path;

/// One completed Ninja build step from `.ninja_log`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildEntry {
    pub output: String,
    pub duration_ms: u64,
}

/// Parse the tab-separated `.ninja_log` format.
///
/// Columns are `start_ms`, `end_ms`, `restat`, `output`, and `command_hash`.
/// Header lines and malformed rows are ignored.
pub fn parse_ninja_log(content: &str) -> Vec<BuildEntry> {
    let mut entries = Vec::new();
    for line in content.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let columns: Vec<&str> = line.splitn(5, '\t').collect();
        if columns.len() < 4 {
            continue;
        }
        let Ok(start) = columns[0].parse::<u64>() else {
            continue;
        };
        let Ok(end) = columns[1].parse::<u64>() else {
            continue;
        };
        let output = columns[3].trim();
        if output.is_empty() {
            continue;
        }
        entries.push(BuildEntry {
            output: output.to_string(),
            duration_ms: end.saturating_sub(start),
        });
    }
    entries
}

pub fn read_ninja_log(path: &Path) -> Result<Vec<BuildEntry>> {
    let content = std::fs::read_to_string(path)?;
    Ok(parse_ninja_log(&content))
}

/// Render a slowest-first terminal table with duration, share, and a bar.
pub fn render(entries: &[BuildEntry]) -> String {
    if entries.is_empty() {
        return "No build steps recorded in .ninja_log.\n".to_string();
    }

    let mut sorted = entries.to_vec();
    sorted.sort_by(|left, right| {
        right
            .duration_ms
            .cmp(&left.duration_ms)
            .then_with(|| left.output.cmp(&right.output))
    });
    let total: u64 = sorted.iter().map(|entry| entry.duration_ms).sum();
    let total = total.max(1);

    let mut out = format!(
        "Build profile: {} steps, {:.1} ms total\n\n",
        sorted.len(),
        total as f64
    );
    out.push_str(&format!(
        "{:<42} {:>12} {:>8}  {}\n",
        "Target", "Duration", "Share", "Timeline"
    ));
    out.push_str(&"-".repeat(78));
    out.push('\n');

    for entry in &sorted {
        let share = entry.duration_ms as f64 / total as f64;
        let filled = (share * 8.0).round() as usize;
        let bar = format!("{}{}", "█".repeat(filled), "░".repeat(8 - filled));
        out.push_str(&format!(
            "{:<42} {:>9.1} ms {:>7.1}%  {}\n",
            truncate(&entry.output, 42),
            entry.duration_ms as f64,
            share * 100.0,
            bar
        ));
    }
    out
}

fn truncate(value: &str, width: usize) -> String {
    let characters: Vec<char> = value.chars().collect();
    if characters.len() <= width {
        return value.to_string();
    }
    if width <= 1 {
        return "…".to_string();
    }
    let mut truncated: String = characters[..width - 1].iter().collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
# ninja log v5
0\t120\t0\tbuild/libmath.rlib\tabc
10\t210\t0\tsrc/main.o\tdef
210\t260\t0\tapp\tghi
";

    #[test]
    fn parses_ninja_log_entries() {
        let entries = parse_ninja_log(LOG);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].output, "build/libmath.rlib");
        assert_eq!(entries[0].duration_ms, 120);
        assert_eq!(entries[2].duration_ms, 50);
    }

    #[test]
    fn ignores_header_and_malformed_lines() {
        let entries = parse_ninja_log("# ninja log v5\nbad\n1\t2\n3\t9\t0\tok\thash\n");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].output, "ok");
    }

    #[test]
    fn renders_slowest_first_table() {
        let table = render(&parse_ninja_log(LOG));
        assert!(table.contains("Build profile: 3 steps"));
        let slow = table.find("build/libmath.rlib").unwrap();
        let fast = table.find("app").unwrap();
        assert!(slow < fast);
        assert!(table.contains("13.5%"));
        assert!(table.contains('█'));
    }

    #[test]
    fn empty_table_has_friendly_message() {
        assert!(render(&[]).contains("No build steps"));
    }
}
