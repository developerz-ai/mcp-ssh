//! The MCP registry listing: `deploy/mcp-server.json`, the image label that claims its name, and
//! `.github/scripts/mcp-registry.sh`, run on a stub `docker` and `mcp-publisher`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

const NAME: &str = "io.github.developerz-ai/mcp-ssh";
const LABEL: &str = "io.modelcontextprotocol.server.name";

fn read(path: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    fs::read_to_string(&path).unwrap_or_else(|err| panic!("{} must read: {err}", path.display()))
}

#[test]
fn the_image_claims_the_listed_name() {
    let server: Value = serde_json::from_str(&read("deploy/mcp-server.json")).unwrap();
    assert_eq!(server["name"], NAME);
    let label = format!("LABEL {LABEL}=\"{NAME}\"");
    assert!(read("Dockerfile").lines().any(|line| line == label));
}

#[test]
fn the_listed_setup_is_not_exposed_without_a_login() {
    let server: Value = serde_json::from_str(&read("deploy/mcp-server.json")).unwrap();
    let package = &server["packages"][0];
    let arguments = package["runtimeArguments"].as_array().unwrap();
    let publish = arguments.iter().find(|a| a["name"] == "--publish").unwrap();
    assert_eq!(publish["value"], "127.0.0.1:1337:1337");
    assert_eq!(package["transport"]["url"], "http://localhost:1337/mcp");
    for name in ["MCP_SSH_USER", "MCP_SSH_PASS"] {
        let variables = package["environmentVariables"].as_array().unwrap();
        let variable = variables.iter().find(|v| v["name"] == name).unwrap();
        assert_eq!(variable["isRequired"], true);
        assert!(variable.get("value").is_none() && variable.get("default").is_none());
    }
}

/// What the script did with `tag`, when the release's image has `amd64` and `arm64` labels and the
/// publisher's `publish` exits with `publish_exit`. The stub refuses a publish before the login.
struct Run {
    ok: bool,
    calls: String,
    published: Value,
}

fn run_arches(tag: &str, amd64: Value, arm64: Value, publish_exit: u8) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let stub = |name: &str, script: &str| {
        let path = dir.path().join(name);
        fs::write(&path, format!("#!/usr/bin/env bash\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    stub(
        "docker",
        r#"echo "docker $*" >>"$STUBS/calls"
case "$*" in
  *"imagetools inspect"*) cat "$STUBS/images" ;;
  *) cat >>"$STUBS/calls" ;;
esac"#,
    );
    let publisher = stub(
        "mcp-publisher",
        r#"echo "publisher $1 $2" >>"$STUBS/calls"
if [ "$1 $2" = "login github-oidc" ]; then touch "$STUBS/logged-in"; exit 0; fi
[ -e "$STUBS/logged-in" ] || exit 1
cp "${@: -1}" "$STUBS/published"
exit "$PUBLISH_EXIT""#,
    );
    let images = json!({
        "linux/amd64": { "config": { "Labels": amd64 } },
        "linux/arm64": { "config": { "Labels": arm64 } },
    });
    fs::write(dir.path().join("images"), images.to_string()).unwrap();

    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    let output = Command::new("bash")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/scripts/mcp-registry.sh"))
        .args([tag.as_ref(), publisher.as_os_str()])
        .env("PATH", path)
        .env("STUBS", dir.path())
        .env("PUBLISH_EXIT", publish_exit.to_string())
        .output()
        .unwrap();
    let file = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap_or_default();
    Run {
        ok: output.status.success(),
        calls: file("calls"),
        published: serde_json::from_str(&file("published")).unwrap_or(Value::Null),
    }
}

/// `run_arches` with the same labels on both.
fn run(tag: &str, labels: Value, publish_exit: u8) -> Run {
    run_arches(tag, labels.clone(), labels, publish_exit)
}

#[test]
fn a_labelled_release_is_listed_as_it_is() {
    let run = run("v9.8.7", json!({ LABEL: NAME }), 0);
    assert!(run.ok);
    assert!(!run.calls.contains("buildx build"));
    assert!(run.calls.contains("publisher publish --skip-existing"));
    assert_eq!(run.published["version"], "9.8.7");
    assert_eq!(
        run.published["packages"][0]["identifier"],
        "ghcr.io/developerz-ai/mcp-ssh:9.8.7"
    );
}

#[test]
fn an_unlabelled_release_is_listed_as_a_labelled_copy() {
    let run = run("v2.3.1", json!({}), 0);
    assert!(run.ok);
    assert!(
        run.calls
            .contains("FROM ghcr.io/developerz-ai/mcp-ssh:2.3.1\n")
    );
    assert!(run.calls.contains(&format!("LABEL {LABEL}=\"{NAME}\"")));
    assert_eq!(
        run.published["packages"][0]["identifier"],
        "ghcr.io/developerz-ai/mcp-ssh:2.3.1-mcp"
    );
}

#[test]
fn one_unlabelled_arch_is_enough_for_a_copy() {
    let run = run_arches("v2.3.1", json!({ LABEL: NAME }), json!({}), 0);
    assert!(run.ok);
    assert!(run.calls.contains("buildx build"));
}

#[test]
fn a_refused_publish_fails() {
    assert!(!run("v2.3.1", json!({}), 1).ok);
}

#[test]
fn only_a_release_tag_is_listed() {
    for tag in ["2.3.1", "v2.4.0-rc.1", "latest"] {
        let run = run(tag, json!({}), 0);
        assert!(!run.ok && run.calls.is_empty(), "{tag} was accepted");
    }
}
