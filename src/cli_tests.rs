use super::*;

/// The `--revoke` state of `mcp-ssh sessions <args>`, or `None` if clap refuses it.
fn revoke(args: &[&str]) -> Option<Option<Option<String>>> {
    let argv = ["mcp-ssh", "sessions"].iter().chain(args);
    match Cli::try_parse_from(argv).ok()?.command {
        Some(Command::Sessions { revoke }) => Some(revoke),
        _ => None,
    }
}

#[test]
fn revoke_takes_everyone_or_one_label() {
    assert_eq!(revoke(&[]), Some(None));
    assert_eq!(revoke(&["--revoke"]), Some(Some(None)));
    let label = Some(Some(Some("Claude Code#1a2b".to_string())));
    assert_eq!(revoke(&["--revoke", "Claude Code#1a2b"]), label);
    assert_eq!(revoke(&["--revoke=Claude Code#1a2b"]), label);
}

/// Anything but a bare `--revoke` that is not a label must be refused: read as
/// "everyone", it would log out every client.
#[test]
fn a_malformed_revoke_never_means_everyone() {
    for args in [
        &["--revoke", ""][..],
        &["--revoke="],
        &["--revoke", "Claude", "Code#1a2b"], // unquoted
        &["--revoke", "--agent"],
        &["--revoke", "a", "--revoke"],
        &["--revoke", "--revoke", "a"],
        &["Alpha#1a2b"],
    ] {
        assert_eq!(revoke(args), None, "{args:?}");
    }
}
