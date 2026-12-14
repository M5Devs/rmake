//! Cargo.lock reader used by the workspace converter.
//!
//! The lockfile is the source of truth for exact transitive versions.  RMake
//! still reads each crate's `Cargo.toml` for dependency edges and features, but
//! every version is pinned to the package recorded here.

use crate::error::Result;
use crate::semver::{Version, VersionReq};
use crate::toml;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedDependency {
    pub name: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPackage {
    pub name: String,
    pub version: String,
    pub source: Option<String>,
    pub checksum: Option<String>,
    pub dependencies: Vec<LockedDependency>,
}

#[allow(dead_code)]
impl LockedPackage {
    pub fn is_registry(&self) -> bool {
        self.source
            .as_deref()
            .is_some_and(|source| source.starts_with("registry+"))
    }

    pub fn is_git(&self) -> bool {
        self.source
            .as_deref()
            .is_some_and(|source| source.starts_with("git+"))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lockfile {
    pub version: u32,
    pub packages: Vec<LockedPackage>,
}

#[allow(dead_code)]
impl Lockfile {
    pub fn parse(content: &str) -> Result<Self> {
        let root = toml::from_str(content)?;
        let version = match root.get("version") {
            Some(toml::Value::String(value)) => value.parse().unwrap_or(3),
            Some(toml::Value::Integer(value)) => (*value).max(0) as u32,
            _ => 3,
        };
        let mut packages = Vec::new();
        if let Some(entries) = root.get("package").and_then(toml::Value::as_array) {
            for entry in entries {
                let Some(table) = entry.as_table() else {
                    continue;
                };
                let Some(name) = table.get("name").and_then(toml::Value::as_str) else {
                    continue;
                };
                let Some(package_version) =
                    table.get("version").and_then(toml::Value::as_str)
                else {
                    continue;
                };
                let dependencies = table
                    .get("dependencies")
                    .and_then(toml::Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(toml::Value::as_str)
                            .map(parse_dependency)
                            .collect()
                    })
                    .unwrap_or_default();
                packages.push(LockedPackage {
                    name: name.to_string(),
                    version: package_version.to_string(),
                    source: table
                        .get("source")
                        .and_then(toml::Value::as_str)
                        .map(str::to_string),
                    checksum: table
                        .get("checksum")
                        .and_then(toml::Value::as_str)
                        .map(str::to_string),
                    dependencies,
                });
            }
        }
        Ok(Lockfile { version, packages })
    }

    pub fn get(&self, name: &str, version: &str) -> Option<&LockedPackage> {
        self.packages
            .iter()
            .find(|package| package.name == name && package.version == version)
    }

    /// Resolve `name` against a Cargo version requirement using the locked
    /// versions.  The newest matching lock entry wins, mirroring Cargo's
    /// behaviour for a fresh resolution while remaining deterministic.
    pub fn resolve(&self, name: &str, requirement: &str) -> Option<&LockedPackage> {
        let requirement = VersionReq::parse(requirement).ok()?;
        self.packages
            .iter()
            .filter(|package| package.name == name)
            .filter_map(|package| {
                Version::parse(&package.version)
                    .ok()
                    .map(|version| (version, package))
            })
            .filter(|(version, _)| requirement.matches(version))
            .max_by(|(left, _), (right, _)| left.cmp(right))
            .map(|(_, package)| package)
    }

    /// Resolve a dependency edge from a locked package.  Cargo records an
    /// optional version when several versions of the same crate coexist.
    pub fn resolve_dependency(
        &self,
        dependency: &LockedDependency,
    ) -> Option<&LockedPackage> {
        match &dependency.version {
            Some(version) => self.get(&dependency.name, version),
            None => self
                .packages
                .iter()
                .find(|package| package.name == dependency.name),
        }
    }
}

fn parse_dependency(value: &str) -> LockedDependency {
    let mut parts = value.split_whitespace();
    let name = parts.next().unwrap_or_default().to_string();
    let version = parts.next().and_then(|candidate| {
        if candidate.starts_with('(') {
            None
        } else {
            Some(candidate.to_string())
        }
    });
    LockedDependency { name, version }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = r#"
version = 4

[[package]]
name = "demo"
version = "0.1.0"
dependencies = [
 "serde",
 "bitflags 1.3.2",
]

[[package]]
name = "serde"
version = "1.0.230"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "abc"

[[package]]
name = "bitflags"
version = "1.3.2"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "bitflags"
version = "2.13.2"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;

    #[test]
    fn parses_packages_and_dependencies() {
        let lock = Lockfile::parse(LOCK).unwrap();
        assert_eq!(lock.version, 4);
        assert_eq!(lock.packages.len(), 4);
        let demo = lock.get("demo", "0.1.0").unwrap();
        assert!(!demo.is_registry());
        assert!(!demo.is_git());
        assert!(lock.get("serde", "1.0.230").unwrap().is_registry());
        assert_eq!(demo.dependencies[0].name, "serde");
        assert_eq!(demo.dependencies[1].version.as_deref(), Some("1.3.2"));
    }

    #[test]
    fn resolves_version_requirements_from_lock() {
        let lock = Lockfile::parse(LOCK).unwrap();
        assert_eq!(lock.resolve("serde", "1.0").unwrap().version, "1.0.230");
        assert_eq!(
            lock.resolve("bitflags", "1").unwrap().version,
            "1.3.2"
        );
        assert_eq!(
            lock.resolve("bitflags", "2").unwrap().version,
            "2.13.2"
        );
    }

    #[test]
    fn resolves_dependency_edges() {
        let lock = Lockfile::parse(LOCK).unwrap();
        let demo = lock.get("demo", "0.1.0").unwrap();
        let bitflags = lock.resolve_dependency(&demo.dependencies[1]).unwrap();
        assert_eq!(bitflags.version, "1.3.2");
    }
}
