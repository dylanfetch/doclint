//! `settings.min_version`: the oldest `doclint` a config works with.
//!
//! [`require_supported`] runs before the strict parse. A config for a newer release may
//! use keys this one does not know, and the version is then the error that helps.

use std::fmt;

use super::ConfigError;

/// A `MAJOR.MINOR.PATCH` release number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
}

impl Version {
    /// Parses exactly three plain numbers, without a sign, leading zeros, or a suffix.
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.').map(|part| part.parse().ok());
        let version = Self {
            major: parts.next()??,
            minor: parts.next()??,
            patch: parts.next()??,
        };
        // `u64` also reads `+1` and `01`, which do not print the same again.
        (parts.next().is_none() && version.to_string() == text).then_some(version)
    }

    /// Release number of a package version, ignoring a pre-release or build suffix.
    fn of_package(text: &str) -> Option<Self> {
        Self::parse(text.split(['-', '+']).next()?)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Checks `settings.min_version` of the config text against this release.
///
/// A syntax error and a value that is no string pass: the strict parse reports both.
pub(super) fn require_supported(source: &str) -> Result<(), ConfigError> {
    let Ok(config) = toml::from_str::<toml::Table>(source) else {
        return Ok(());
    };
    let min_version = config
        .get("settings")
        .and_then(|settings| settings.get("min_version"))
        .and_then(toml::Value::as_str);
    let Some(min_version) = min_version else {
        return Ok(());
    };
    let needed = Version::parse(min_version).ok_or_else(|| {
        ConfigError::invalid(
            "settings.min_version",
            format!("`{min_version}` is not a version; write three plain numbers, such as `0.3.1`"),
        )
    })?;
    if Version::of_package(crate::VERSION).is_some_and(|running| needed <= running) {
        Ok(())
    } else {
        Err(ConfigError::TooNew { needed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{compile_error, compile_for_test};

    fn version(text: &str) -> Version {
        Version::parse(text).expect(text)
    }

    fn running() -> Version {
        Version::of_package(crate::VERSION).expect("the package version parses")
    }

    #[test]
    fn versions_compare_by_number_and_have_one_spelling() {
        assert!(version("0.10.0") > version("0.9.0"));
        assert!(version("1.0.0") > version("0.99.99"));
        assert!(version("0.3.2") > version("0.3.1"));
        for text in ["0.3.1-rc.1", "0.3.1+build.5", "0.3.1"] {
            assert_eq!(Version::of_package(text), Some(version("0.3.1")), "{text}");
        }
        for text in [
            "",
            "0.4",
            "0.3.1.1",
            "v0.3.1",
            ">=0.3.1",
            "0.3.1-rc.1",
            "0.4.x",
            "0..4",
            " 0.3.1",
            "+0.3.1",
            "0.04.0",
            "0.4.99999999999999999999",
        ] {
            assert_eq!(Version::parse(text), None, "{text}");
            assert_eq!(
                compile_error(&format!("[settings]\nmin_version = '{text}'")),
                format!(
                    "invalid config at settings.min_version: `{text}` is not a version; \
                     write three plain numbers, such as `0.3.1`"
                )
            );
        }
    }

    #[test]
    fn a_config_compiles_from_its_minimum_version_on() {
        for needed in ["0.0.0".to_owned(), running().to_string()] {
            compile_for_test(&format!("settings.min_version = '{needed}'")).expect(&needed);
        }
        let next = Version {
            patch: running().patch + 1,
            ..running()
        };
        assert_eq!(
            compile_error(&format!("[settings]\nmin_version = '{next}'")),
            format!(
                "this config needs doclint {next} or later; this is {}; upgrade doclint",
                crate::VERSION
            )
        );
    }

    #[test]
    fn only_a_version_that_is_too_new_hides_the_other_errors() {
        let config = |min_version: &str| {
            format!("[settings]\nmin_version = {min_version}\nnew_key = 1\n[[rules.new_family]]\n")
        };
        let too_new = compile_error(&config("'999.0.0'"));
        assert!(
            too_new.starts_with("this config needs doclint 999.0.0 or later"),
            "{too_new}"
        );
        let supported = compile_error(&config("'0.1.0'"));
        assert!(supported.contains("unknown field"), "{supported}");
        let wrong_type = compile_error("[settings]\nmin_version = 0.4");
        assert!(
            wrong_type.contains("invalid type: floating point `0.4`, expected a string"),
            "{wrong_type}"
        );
        let syntax = compile_error("[settings]\nmin_version = '999.0.0'\n[oops");
        assert!(syntax.contains("TOML parse error at line 3"), "{syntax}");
    }
}
