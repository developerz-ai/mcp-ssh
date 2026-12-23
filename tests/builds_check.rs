//! ci.yml's `builds` job: the one check the ruleset can require for `image` and `deb`.
//!
//! GitHub counts a skipped required check as passed, so the job must run whatever its needs did
//! and tell the skip `changes` ordered (a docs-only pull request) from every other one. The
//! job's own script is taken from ci.yml and run on every combination of results.

use std::path::Path;
use std::process::Command;

/// Every value of `needs.<job>.result`.
const RESULTS: [&str; 4] = ["success", "failure", "cancelled", "skipped"];

/// The lines of the `builds` job, without comments.
fn job() -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/ci.yml");
    let ci = std::fs::read_to_string(path).unwrap_or_else(|err| panic!("ci.yml must read: {err}"));
    let job: Vec<String> = ci
        .lines()
        .skip_while(|line| *line != "  builds:")
        .skip(1)
        .take_while(|line| line.is_empty() || line.starts_with("    "))
        .filter(|line| !line.trim_start().starts_with('#'))
        .map(str::to_owned)
        .collect();
    assert!(!job.is_empty(), "ci.yml has no `builds` job");
    job
}

/// Whether the job's script passes on these results.
fn passes(changes: &str, build: &str, image: &str, deb: &str) -> bool {
    let job = job();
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
    let job = job();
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
