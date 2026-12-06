//! Minimal semver support for resolving `fetch_crate` version requirements.

use crate::error::Result;
use std::cmp::Ordering;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl Version {
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        let without_build = text.split('+').next().unwrap_or(text);
        let (core, pre) = match without_build.split_once('-') {
            Some((core, pre)) => (core, Some(pre.to_string())),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts
            .next()
            .ok_or_else(|| anyhow!("invalid version `{text}`"))?
            .parse()?;
        let minor = parts
            .next()
            .ok_or_else(|| anyhow!("invalid version `{text}`"))?
            .parse()?;
        let patch = parts
            .next()
            .ok_or_else(|| anyhow!("invalid version `{text}`"))?
            .parse()?;
        if parts.next().is_some() {
            bail!("invalid version `{text}`");
        }
        Ok(Version {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(formatter, "-{pre}")?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(left), Some(right)) => compare_pre_release(left, right),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_pre_release(left: &str, right: &str) -> Ordering {
    let left_parts: Vec<&str> = left.split('.').collect();
    let right_parts: Vec<&str> = right.split('.').collect();
    for (left_part, right_part) in left_parts.iter().zip(right_parts.iter()) {
        let ordering = match (left_part.parse::<u64>(), right_part.parse::<u64>()) {
            (Ok(left_number), Ok(right_number)) => left_number.cmp(&right_number),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => left_part.cmp(right_part),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left_parts.len().cmp(&right_parts.len())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionReq {
    comparators: Vec<Comparator>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Comparator {
    op: Op,
    major: u64,
    minor: Option<u64>,
    patch: Option<u64>,
    pre: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Any,
    Exact,
    Greater,
    GreaterEq,
    Less,
    LessEq,
    Tilde,
    Caret,
}

impl VersionReq {
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.is_empty() || text == "*" {
            return Ok(VersionReq {
                comparators: Vec::new(),
            });
        }
        let mut comparators = Vec::new();
        for raw in text.split(',') {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            if raw == "*" {
                comparators.push(Comparator {
                    op: Op::Any,
                    major: 0,
                    minor: None,
                    patch: None,
                    pre: None,
                });
                continue;
            }
            let (op, rest) = if let Some(rest) = raw.strip_prefix(">=") {
                (Op::GreaterEq, rest)
            } else if let Some(rest) = raw.strip_prefix("<=") {
                (Op::LessEq, rest)
            } else if let Some(rest) = raw.strip_prefix('>') {
                (Op::Greater, rest)
            } else if let Some(rest) = raw.strip_prefix('<') {
                (Op::Less, rest)
            } else if let Some(rest) = raw.strip_prefix('=') {
                (Op::Exact, rest)
            } else if let Some(rest) = raw.strip_prefix('^') {
                (Op::Caret, rest)
            } else if let Some(rest) = raw.strip_prefix('~') {
                (Op::Tilde, rest)
            } else {
                (Op::Caret, raw)
            };
            let rest = rest.trim();
            if rest.is_empty() {
                bail!("invalid version requirement `{text}`");
            }
            let (core, pre) = match rest.split_once('-') {
                Some((core, pre)) => (core, Some(pre.to_string())),
                None => (rest, None),
            };
            let mut parts = core.split('.');
            let major = parts
                .next()
                .ok_or_else(|| anyhow!("invalid version requirement `{text}`"))?
                .parse()?;
            let minor = parts.next().map(str::parse).transpose()?;
            let patch = parts.next().map(str::parse).transpose()?;
            if parts.next().is_some() {
                bail!("invalid version requirement `{text}`");
            }
            comparators.push(Comparator {
                op,
                major,
                minor,
                patch,
                pre,
            });
        }
        Ok(VersionReq { comparators })
    }

    pub fn matches(&self, version: &Version) -> bool {
        self.comparators
            .iter()
            .all(|comparator| comparator.matches(version))
    }
}

impl Comparator {
    fn base(&self) -> Version {
        Version {
            major: self.major,
            minor: self.minor.unwrap_or(0),
            patch: self.patch.unwrap_or(0),
            pre: self.pre.clone(),
        }
    }

    fn matches(&self, version: &Version) -> bool {
        if version.pre.is_some() && self.pre.is_none() && self.op != Op::Any {
            return false;
        }
        let base = self.base();
        match self.op {
            Op::Any => true,
            Op::Exact => match (self.minor, self.patch) {
                (None, _) => version.major == self.major,
                (Some(minor), None) => version.major == self.major && version.minor == minor,
                (Some(_), Some(_)) => version == &base,
            },
            Op::Greater => version > &base,
            Op::GreaterEq => version >= &base,
            Op::Less => version < &base,
            Op::LessEq => version <= &base,
            Op::Tilde => version >= &base && version < &self.upper_tilde(),
            Op::Caret => version >= &base && version < &self.upper_caret(),
        }
    }

    fn upper_tilde(&self) -> Version {
        match self.minor {
            Some(minor) => Version {
                major: self.major,
                minor: minor + 1,
                patch: 0,
                pre: None,
            },
            None => Version {
                major: self.major + 1,
                minor: 0,
                patch: 0,
                pre: None,
            },
        }
    }

    fn upper_caret(&self) -> Version {
        if self.major > 0 {
            return Version {
                major: self.major + 1,
                minor: 0,
                patch: 0,
                pre: None,
            };
        }
        match (self.minor, self.patch) {
            (Some(minor), _) if minor > 0 => Version {
                major: 0,
                minor: minor + 1,
                patch: 0,
                pre: None,
            },
            (Some(0), Some(patch)) => Version {
                major: 0,
                minor: 0,
                patch: patch + 1,
                pre: None,
            },
            (Some(_), _) => Version {
                major: 0,
                minor: 1,
                patch: 0,
                pre: None,
            },
            (None, _) => Version {
                major: 1,
                minor: 0,
                patch: 0,
                pre: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn parses_and_displays_versions() {
        let parsed = version("1.2.3-beta.1+build.7");
        assert_eq!(parsed.major, 1);
        assert_eq!(parsed.minor, 2);
        assert_eq!(parsed.patch, 3);
        assert_eq!(parsed.pre.as_deref(), Some("beta.1"));
        assert_eq!(parsed.to_string(), "1.2.3-beta.1");
    }

    #[test]
    fn orders_prereleases_before_releases() {
        assert!(version("1.0.0-alpha") < version("1.0.0"));
        assert!(version("1.0.0-alpha.1") < version("1.0.0-alpha.2"));
        assert!(version("1.0.0-alpha.9") < version("1.0.0-alpha.10"));
        assert!(version("1.0.0") < version("1.0.1"));
    }

    #[test]
    fn caret_requirements_match_expected_versions() {
        let requirement = VersionReq::parse("1").unwrap();
        assert!(requirement.matches(&version("1.0.0")));
        assert!(requirement.matches(&version("1.9.9")));
        assert!(!requirement.matches(&version("2.0.0")));

        let zero = VersionReq::parse("^0.2.3").unwrap();
        assert!(zero.matches(&version("0.2.3")));
        assert!(zero.matches(&version("0.2.99")));
        assert!(!zero.matches(&version("0.3.0")));

        let patch = VersionReq::parse("^0.0.3").unwrap();
        assert!(patch.matches(&version("0.0.3")));
        assert!(!patch.matches(&version("0.0.4")));
    }

    #[test]
    fn tilde_requirements_match_expected_versions() {
        let requirement = VersionReq::parse("~1.2").unwrap();
        assert!(requirement.matches(&version("1.2.0")));
        assert!(requirement.matches(&version("1.2.99")));
        assert!(!requirement.matches(&version("1.3.0")));
    }

    #[test]
    fn ranges_and_exact_requirements_match() {
        let range = VersionReq::parse(">=1.2, <2").unwrap();
        assert!(range.matches(&version("1.2.0")));
        assert!(range.matches(&version("1.9.9")));
        assert!(!range.matches(&version("2.0.0")));

        let exact = VersionReq::parse("=1.2.3").unwrap();
        assert!(exact.matches(&version("1.2.3")));
        assert!(!exact.matches(&version("1.2.4")));

        let wildcard = VersionReq::parse("*").unwrap();
        assert!(wildcard.matches(&version("0.0.1")));
        assert!(wildcard.matches(&version("9.9.9")));
    }

    #[test]
    fn stable_requirements_reject_prereleases() {
        let requirement = VersionReq::parse("1").unwrap();
        assert!(!requirement.matches(&version("1.1.0-beta.1")));
    }
}
