//! ci.yml's `builds` job: the one check the ruleset can require for `image` and `deb`.
//!
//! GitHub counts a skipped required check as passed, so the job must run whatever its needs did
//! and tell the skip `changes` ordered (a docs-only pull request) from every other one. The
//! job's own script is taken from ci.yml and run on every combination of results.
//!
//! Also the wiring only a tag runs, so no pull request would show it broken: nothing is built for
//! a tag `version` refused, and only the publishing jobs can sign.

use std::path::Path;
use std::process::Command;

/// Every value of `needs.<job>.result`.
const RESULTS: [&str; 4] = ["success", "failure", "cancelled", "skipped"];

/// ci.yml's jobs, each by name with its lines, without comments.
fn jobs() -> Vec<(String, Vec<String>)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/ci.yml");
    let ci = std::fs::read_to_string(path).unwrap_or_else(|err| panic!("ci.yml must read: {err}"));
    let mut jobs: Vec<(String, Vec<String>)> = Vec::new();
    for line in ci.lines().skip_while(|line| *line != "jobs:").skip(1) {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let name = line.strip_prefix("  ").and_then(|l| l.strip_suffix(':'));
        match (name.filter(|name| !name.starts_with(' ')), jobs.last_mut()) {
            (Some(name), _) => jobs.push((name.to_owned(), Vec::new())),
            (None, Some((_, lines))) => lines.push(line.to_owned()),
            (None, None) => panic!("ci.yml has a line before its first job: {line}"),
        }
    }
    jobs
}

/// The lines of one job, without comments.
fn job(name: &str) -> Vec<String> {
    let found = jobs().into_iter().find(|(job, _)| job == name);
    found
        .unwrap_or_else(|| panic!("ci.yml has no `{name}` job"))
        .1
}

/// Whether the job's script passes on these results.
fn passes(changes: &str, build: &str, image: &str, deb: &str) -> bool {
    let job = job("builds");
    let script: Vec<&str> = job
        .iter()
        .skip_while(|line| line.trim() != "run: |")
        .skip(1)
        .map(|line| line.trim_start_matches("          "))
        .collect();
    assert!(!script.is_empty(), "`builds` has no `run: |` script");
    // The runner's own shell for a `run:` step: bash -e.
    let output = Command::new("bash")
        .args(["-e", "-c", &script.join("\n")])
        .env("CHANGES", changes)
        .env("BUILD", build)
        .env("IMAGE", image)
        .env("DEB", deb)
        .output()
        .expect("run bash");
    assert!(
        output.stderr.is_empty(),
        "the script itself broke: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.status.success()
}

#[test]
fn passes_only_on_a_success_or_a_skip_that_changes_ordered() {
    for changes in RESULTS {
        for build in ["true", "false", ""] {
            for image in RESULTS {
                for deb in RESULTS {
                    let fine = |job| job == "success" || (job == "skipped" && build == "false");
                    assert_eq!(
                        passes(changes, build, image, deb),
                        changes == "success" && fine(image) && fine(deb),
                        "changes={changes} build={build:?} image={image} deb={deb}"
                    );
                }
            }
        }
    }
}

#[test]
fn always_runs_and_reads_every_result() {
    let job = job("builds");
    for line in [
        "    needs: [changes, image, deb]",
        "    if: ${{ always() }}",
        "          CHANGES: ${{ needs.changes.result }}",
        "          BUILD: ${{ needs.changes.outputs.build }}",
        "          IMAGE: ${{ needs.image.result }}",
        "          DEB: ${{ needs.deb.result }}",
    ] {
        assert!(job.iter().any(|l| l == line), "`builds` lacks `{line}`");
    }
    // A `name:` or a matrix would change the check's name, and the ruleset waits for `builds`.
    assert!(
        !job.iter()
            .any(|l| l.starts_with("    name:") || l.starts_with("    strategy:")),
        "`builds` must report as `builds`"
    );
}

#[test]
fn a_tag_that_cannot_be_released_builds_nothing() {
    let has = |name: &str, text: &str| {
        assert!(
            job(name).iter().any(|line| line.contains(text)),
            "`{name}` lacks `{text}`"
        );
    };
    has("version", r#"bin/release-notes "${GITHUB_REF_NAME#v}""#);
    for name in ["image", "deb"] {
        has(name, "    needs: [changes, version]");
        has(
            name,
            r#"contains(fromJSON('["success", "skipped"]'), needs.version.result)"#,
        );
    }
    for name in ["release", "image-publish"] {
        has(
            name,
            "    needs: [version, fmt, check, audit, shellcheck, deb, image]",
        );
        has(name, "    if: startsWith(github.ref, 'refs/tags/v')");
    }
}

/// Whoever can sign as this workflow can vouch for any artifact, so the jobs that run on a pull
/// request, or compile third-party code, must not.
#[test]
fn only_the_publishing_jobs_can_sign() {
    let signing: Vec<String> = jobs()
        .into_iter()
        .filter(|(_, lines)| lines.iter().any(|line| line.trim() == "id-token: write"))
        .map(|(name, _)| name)
        .collect();
    assert_eq!(signing, ["release", "image-publish", "mcp-registry"]);
}
