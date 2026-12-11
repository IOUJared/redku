//! The package-repository probe, mirroring `ryoku/cli/internal/host/repo.go`
//! (`Repo`). Redku installs one local package and publishes nothing, so
//! `repo channel` always reports absent; the upstream verbs that moved a box
//! between channels are gone.

use crate::app::App;
use crate::exit::{EXIT_ABSENT, EXIT_USAGE};

/// The `repo` verb: `repo channel` reports absent (exit 4); any other
/// argument shape is a usage error (exit 2). `args[0]` is the verb.
pub fn repo_verb(_app: &mut App, args: &[String]) -> i32 {
    if args.len() != 2 || args[1] != "channel" {
        return EXIT_USAGE;
    }
    EXIT_ABSENT
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{test_app, FakeRunner};

    #[test]
    fn channel_reports_absent() {
        let (mut app, _, _) = test_app(FakeRunner::new(), &[]);
        assert_eq!(
            repo_verb(&mut app, &["repo".to_string(), "channel".to_string()]),
            EXIT_ABSENT
        );
    }

    #[test]
    fn other_repo_args_are_usage() {
        let (mut app, _, _) = test_app(FakeRunner::new(), &[]);
        assert_eq!(repo_verb(&mut app, &["repo".to_string()]), EXIT_USAGE);
        assert_eq!(
            repo_verb(
                &mut app,
                &[
                    "repo".to_string(),
                    "set-channel".to_string(),
                    "stable".to_string()
                ]
            ),
            EXIT_USAGE
        );
    }
}
