//! Which Codex acp-adapter speaks to.
//!
//! The app-server protocol is versioned only by Codex's own release. The
//! translation follows the schema `codex app-server generate-json-schema`
//! gives for [`TARGET`]; every method and field it uses has the same shape
//! back to [`OLDEST`], the oldest release whose schema was compared. An older
//! Codex is refused before its app server is started, rather than failing on
//! a message it does not know.

/// The Codex release whose app-server schema the translation is written
/// against.
pub const TARGET: Version = Version(0, 174, 0);

/// The oldest Codex release whose app-server schema has every shape the
/// translation uses.
pub const OLDEST: Version = Version(0, 163, 0);

/// A Codex release, as `codex --version` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u64, pub u64, pub u64);

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Reads `codex --version`'s output, `codex-cli 0.174.0`. A pre-release
/// suffix (`0.175.0-alpha.1`) is ignored.
pub fn parse(output: &str) -> Option<Version> {
    let word = output.split_whitespace().last()?;
    let release = word.split(['-', '+']).next()?;
    let mut parts = release.split('.').map(str::parse::<u64>);
    let version = Version(
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    parts.next().is_none().then_some(version)
}

/// Whether the Codex that printed `output` for `--version` can be driven,
/// and if not, what to tell the user.
pub fn check(output: &str) -> Result<Version, String> {
    let Some(version) = parse(output) else {
        return Err(format!(
            "could not tell which Codex this is from `codex --version` ({}); acp-adapter needs Codex {OLDEST} or newer",
            output.trim()
        ));
    };
    if version < OLDEST {
        return Err(format!(
            "Codex {version} is older than {OLDEST}, the oldest acp-adapter speaks to; update Codex"
        ));
    }
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_read_from_what_codex_version_prints() {
        assert_eq!(parse("codex-cli 0.174.0\n"), Some(Version(0, 174, 0)));
        assert_eq!(parse("codex-cli 0.175.0-alpha.2"), Some(Version(0, 175, 0)));
        assert_eq!(parse("codex-cli"), None);
        assert_eq!(parse("codex-cli 1.2"), None);
    }

    #[test]
    fn the_oldest_compared_release_and_newer_are_driven() {
        assert_eq!(check("codex-cli 0.163.0"), Ok(OLDEST));
        assert_eq!(check("codex-cli 0.174.0"), Ok(TARGET));
        assert_eq!(check("codex-cli 1.0.0"), Ok(Version(1, 0, 0)));
    }

    #[test]
    fn an_older_codex_is_refused_with_the_release_it_needs() {
        let error = check("codex-cli 0.150.3").unwrap_err();
        assert!(error.contains("0.150.3"), "{error}");
        assert!(error.contains("0.163.0"), "{error}");
    }

    #[test]
    fn output_that_names_no_release_is_refused_with_what_it_said() {
        let error = check("command not found").unwrap_err();
        assert!(error.contains("command not found"), "{error}");
    }

    #[test]
    fn the_target_is_no_older_than_the_oldest() {
        assert!(OLDEST <= TARGET);
    }
}
