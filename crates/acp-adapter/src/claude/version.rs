//! Which releases of Claude Code have what the adapter uses.

/// The first release that takes `--system-prompt-snapshot`. Every release
/// that sends a resumed conversation the system prompt it recorded is newer.
const SNAPSHOT: Release = (2, 1, 257);

/// The first release whose `--resume` finds a conversation begun in another
/// folder; older ones look only in the folder they are started in.
const RESUMES_ELSEWHERE: Release = (2, 1, 223);

type Release = (u64, u64, u64);

/// Whether `version` names `release` or a newer one. A version that names no
/// release is none.
pub(super) fn at_least(version: &str, release: Release) -> bool {
    let mut parts = version.split('.').map(str::parse::<u64>);
    let (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch)), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    (major, minor, patch) >= release
}

/// Whether the Claude Code that printed `output` for `--version`, such as
/// `2.1.358 (Claude Code)`, takes `--system-prompt-snapshot`.
pub(super) fn takes_snapshot(output: &str) -> bool {
    printed_by(output, SNAPSHOT)
}

/// Whether the Claude Code that printed `output` for `--version` resumes a
/// conversation in another folder than the one it began in.
pub(super) fn resumes_elsewhere(output: &str) -> bool {
    printed_by(output, RESUMES_ELSEWHERE)
}

/// Whether `release` or a newer one printed `output` for `--version`.
fn printed_by(output: &str, release: Release) -> bool {
    output
        .split_whitespace()
        .next()
        .is_some_and(|version| at_least(version, release))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_snapshot_option_is_known_from_the_release_that_brought_it() {
        for (output, known) in [
            ("2.1.252 (Claude Code)\n", false),
            ("2.1.257 (Claude Code)\n", true),
            ("2.1.358 (Claude Code)\n", true),
            ("2.2.0 (Claude Code)", true),
            ("1.9.999 (Claude Code)", false),
        ] {
            assert_eq!(takes_snapshot(output), known, "{output}");
        }
    }

    #[test]
    fn output_that_names_no_release_is_taken_for_one_without_the_option() {
        for output in ["", "command not found", "2.1 (Claude Code)", "2.1.300.1"] {
            assert!(!takes_snapshot(output), "{output}");
        }
    }
}
