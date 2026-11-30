//! The developer scripts' fresh-checkout contract:
//!
//! - `bin/setup` and `bin/check` work from any CWD: both
//!   `cd "$(dirname "$0")/.."` to the repo root first.
//! - `bin/setup` seeds `.env` from `.env.example` only when `.env` is absent
//!   (mode 600) and never overwrites real credentials.
//! - `bin/setup` wires the pre-commit gate: `git config core.hooksPath .githooks`.
//! - `.env.example` points runtime state at repo-local `.local/` paths, so a
//!   fresh non-root checkout never writes to `/var/lib`.
//! - `bin/stop` kills the pid `bin/dev` recorded even when that pid is the
//!   server itself: without cargo-watch, `exec cargo run -- serve` execs the
//!   built binary in place, leaving ps args `target/debug/mcp-ssh serve`.
//!
//! The scripts are driven for real: each test copies them into a sandbox with
//! a stub `cargo` first on PATH that refuses to run from anywhere but the
//! sandbox repo root — deleting any of the lines above fails a test without
//! invoking the toolchain.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use tempfile::TempDir;

const REPO_ROOT: &str = env!("CARGO_MANIFEST_DIR");
const HOOKS: &[&str] = &[
    ".githooks/pre-commit",
    ".claude/hooks/pre-commit.sh",
    ".claude/hooks/pre-push.sh",
];
const GRADING: &str = "fmt --check\nclippy --locked --all-targets -- -D warnings\ntest --locked\n";

const STUB_CARGO: &str = r#"#!/bin/sh
# Test double for `cargo`: bin/setup and bin/check must only ever reach it
# after cd-ing to the repo root, so refuse anywhere else and log the CWD of
# every accepted call for the tests to assert on.
if [ "$(pwd)" != "$CARGO_STUB_EXPECTED_ROOT" ]; then
  echo "cargo stub: ran in $(pwd), expected $CARGO_STUB_EXPECTED_ROOT" >&2
  exit 90
fi
pwd >> "$CARGO_STUB_LOG"
case "$*" in
  --version|fmt\ --version|clippy\ --version)
    echo "$*" >> "$PROBE_LOG"
    [ "$*" != "${BAD_PROBE:-}" ] || exit 1
    ;;
  *)
    echo "$*" >> "$CHECK_LOG"
    echo "$CARGO_BUILD_JOBS $RUST_TEST_THREADS" >> "$CHECK_LOG.jobs"
    [ "$1" != "${BAD_CHECK:-}" ] || exit "${CHECK_STATUS:-1}"
    ;;
esac
"#;

/// A throwaway repo: `bin/{setup,check,stop}` + `.env.example` copied from the
/// real checkout, a stub `cargo` on PATH, and a directory that is
/// deliberately not the repo root to run the scripts from.
struct Sandbox {
    _temp: TempDir, // owns sandbox cleanup
    repo: PathBuf,
    foreign: PathBuf,
    stub_dir: PathBuf,
    cargo_log: PathBuf,
    probe_log: PathBuf,
    check_log: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("create sandbox tempdir");
        let repo = temp.path().join("repo");
        let foreign = temp.path().join("foreign");
        let stub_dir = temp.path().join("stub-bin");
        let cargo_log = temp.path().join("cargo-calls.log");
        fs::create_dir_all(repo.join("bin")).expect("create sandbox bin/");
        fs::create_dir_all(&foreign).expect("create foreign CWD dir");
        fs::create_dir_all(&stub_dir).expect("create stub PATH dir");
        // Isolate tool selection completely, including from installed rustup proxies.
        for name in [
            "bash", "dirname", "cp", "chmod", "cat", "rm", "ps", "pgrep", "awk", "nproc", "sed",
        ] {
            std::os::unix::fs::symlink(format!("/usr/bin/{name}"), stub_dir.join(name))
                .expect("link sandbox utility");
        }
        for script in ["setup", "check", "stop"] {
            let src = Path::new(REPO_ROOT).join("bin").join(script);
            let dst = repo.join("bin").join(script);
            fs::copy(&src, &dst).unwrap_or_else(|e| panic!("copy {src:?} into sandbox: {e}"));
            fs::set_permissions(&dst, fs::Permissions::from_mode(0o755))
                .expect("make sandbox script executable");
        }
        fs::copy(
            Path::new(REPO_ROOT).join("bin/resources.sh"),
            repo.join("bin/resources.sh"),
        )
        .expect("copy bin/resources.sh into sandbox");
        fs::copy(
            Path::new(REPO_ROOT).join(".env.example"),
            repo.join(".env.example"),
        )
        .expect("copy .env.example into sandbox");
        fs::write(stub_dir.join("cargo"), STUB_CARGO).expect("write cargo stub");
        fs::set_permissions(stub_dir.join("cargo"), fs::Permissions::from_mode(0o755))
            .expect("make cargo stub executable");
        for (name, body) in [
            (
                "rustc",
                "#!/bin/sh\necho rustc >> \"$PROBE_LOG\"\n[ \"${BAD_PROBE:-}\" != rustc ]\n",
            ),
            (
                "git",
                "#!/bin/sh\nif [ $# = 3 ]; then echo \"$3\" > .hooks-path; else cat .hooks-path 2>/dev/null; fi\n",
            ),
        ] {
            fs::write(stub_dir.join(name), body).unwrap();
            fs::set_permissions(stub_dir.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
        for hook in HOOKS {
            let dst = repo.join(hook);
            fs::create_dir_all(dst.parent().unwrap()).unwrap();
            fs::copy(Path::new(REPO_ROOT).join(hook), dst).unwrap();
        }
        Self {
            probe_log: temp.path().join("probes.log"),
            check_log: temp.path().join("checks.log"),
            _temp: temp,
            repo,
            foreign,
            stub_dir,
            cargo_log,
        }
    }

    /// Run `bin/<script>` from the foreign CWD with the stub first on PATH.
    fn run(&self, script: &str) -> Output {
        self.run_path(&format!("bin/{script}"), &[])
    }

    fn run_path(&self, path: &str, env: &[(&str, &str)]) -> Output {
        Command::new("/bin/bash")
            .arg(self.repo.join(path))
            .current_dir(&self.foreign)
            .env_clear()
            .env("PATH", &self.stub_dir)
            .env("CARGO_STUB_EXPECTED_ROOT", &self.repo)
            .env("CARGO_STUB_LOG", &self.cargo_log)
            .env("PROBE_LOG", &self.probe_log)
            .env("CHECK_LOG", &self.check_log)
            .env("PUBLIC_TREE_PRIVATE_WORDS", "fixture-only-word")
            .env("PUBLIC_TREE_PRIVATE_WORDS_REQUIRED", "0")
            .envs(env.iter().copied())
            .output()
            .expect("spawn script")
    }

    /// Fails unless the stub `cargo` ran — and ran only inside the sandbox
    /// repo root, i.e. unless the script cd'd there from the foreign CWD.
    fn assert_cargo_ran_from_repo_root(&self) {
        let log = fs::read_to_string(&self.cargo_log)
            .expect("cargo stub never invoked — the script never reached `cargo`");
        let calls: Vec<&str> = log.lines().collect();
        assert!(!calls.is_empty(), "cargo stub logged no CWDs");
        for call in &calls {
            assert_eq!(
                *call,
                self.repo.to_string_lossy(),
                "cargo ran outside the repo root — the script's cd-to-root line is missing"
            );
        }
    }
}

/// Value of `KEY=` in an .env-style file, skipping comments and stripping
/// optional quotes. None when the key is absent or commented out.
fn env_value(example: &str, key: &str) -> Option<String> {
    example.lines().find_map(|line| {
        let line = line.trim();
        if line.starts_with('#') {
            return None;
        }
        let value = line.strip_prefix(key)?.strip_prefix('=')?;
        Some(
            value
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_string(),
        )
    })
}

#[test]
fn setup_seeds_env_from_example_when_absent() {
    let sandbox = Sandbox::new();
    let output = sandbox.run("setup");
    assert!(
        output.status.success(),
        "bin/setup failed from a foreign CWD:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let env_path = sandbox.repo.join(".env");
    let example = fs::read_to_string(sandbox.repo.join(".env.example")).expect("read .env.example");
    let seeded =
        fs::read_to_string(&env_path).expect("bin/setup did not seed .env when it was absent");
    assert_eq!(
        seeded, example,
        "seeded .env must be a verbatim copy of .env.example"
    );
    let mode = fs::metadata(&env_path)
        .expect("read seeded .env metadata")
        .permissions()
        .mode();
    assert_eq!(
        mode & 0o777,
        0o600,
        "seeded .env must be mode 600, got {:o}",
        mode & 0o777
    );
    // bin/setup must leave the checkout's pre-commit gate wired: a fresh
    // checkout gets .githooks as core.hooksPath.
    assert_eq!(
        fs::read_to_string(sandbox.repo.join(".hooks-path"))
            .unwrap()
            .trim(),
        ".githooks",
        "bin/setup must set core.hooksPath to .githooks"
    );
    sandbox.assert_cargo_ran_from_repo_root();
}

#[test]
fn setup_never_overwrites_an_existing_env() {
    let sandbox = Sandbox::new();
    let env_path = sandbox.repo.join(".env");
    let real = "MCP_SSH_USER=real-user\nMCP_SSH_PASS=real-secret\n";
    fs::write(&env_path, real).expect("pre-seed a real .env");
    let output = sandbox.run("setup");
    assert!(
        output.status.success(),
        "bin/setup failed with an existing .env:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(&env_path).expect("read existing .env after setup"),
        real,
        "bin/setup overwrote an existing .env — real credentials must be left untouched"
    );
    sandbox.assert_cargo_ran_from_repo_root();
}

#[test]
fn check_runs_the_gate_from_the_repo_root() {
    let sandbox = Sandbox::new();
    let output = sandbox.run("check");
    assert!(
        output.status.success(),
        "bin/check failed from a foreign CWD:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    sandbox.assert_cargo_ran_from_repo_root();
    assert_eq!(fs::read_to_string(&sandbox.check_log).unwrap(), GRADING);
    assert_eq!(
        fs::read_to_string(&sandbox.probe_log).unwrap(),
        "--version\nrustc\nfmt --version\nclippy --version\n"
    );
}

#[test]
fn check_bounds_cargo_and_libtest_by_cpu_and_memory() {
    let cpus: usize = std::thread::available_parallelism().unwrap().get();
    let sandbox = Sandbox::new();
    let output = sandbox.run("check");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let jobs = fs::read_to_string(format!("{}.jobs", sandbox.check_log.display())).unwrap();
    for line in jobs.lines() {
        let (build, test) = line.split_once(' ').expect("two numbers per cargo call");
        let (build, test): (usize, usize) = (build.parse().unwrap(), test.parse().unwrap());
        assert!(
            (1..=cpus).contains(&build),
            "CARGO_BUILD_JOBS={build} outside 1..={cpus}"
        );
        assert_eq!(build, test, "libtest and cargo share one plan");
    }
    // An explicit value wins over the plan.
    let pinned = Sandbox::new();
    let output = pinned.run_path(
        "bin/check",
        &[("CARGO_BUILD_JOBS", "1"), ("RUST_TEST_THREADS", "1")],
    );
    assert!(output.status.success());
    let jobs = fs::read_to_string(format!("{}.jobs", pinned.check_log.display())).unwrap();
    assert!(jobs.lines().all(|l| l == "1 1"), "{jobs}");
}

#[test]
fn resources_plan_never_exceeds_cpus_or_memory() {
    let plan = |gib: &str| -> usize {
        let out = Command::new("/bin/bash")
            .arg("-c")
            .arg(format!(". bin/resources.sh && plan_jobs {gib}"))
            .current_dir(REPO_ROOT)
            .output()
            .expect("run plan_jobs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .expect("a number")
    };
    // A job larger than all of memory still gets one slot; a free job gets every CPU.
    assert_eq!(plan("1000000"), 1);
    assert_eq!(
        plan("0.000001"),
        std::thread::available_parallelism().unwrap().get()
    );
}

/// `path` as mountinfo writes it: space, tab, newline and backslash as octal escapes, so a
/// fixture under a TMPDIR holding any of them still reads as one field.
fn mountinfo_escape(path: &str) -> String {
    path.chars()
        .map(|c| match c {
            ' ' => "\\040".to_string(),
            '\t' => "\\011".to_string(),
            '\n' => "\\012".to_string(),
            '\\' => "\\134".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// The mountinfo of a host with v2 at `{root}` and the v1 memory and `cpu,cpuacct` controllers
/// under it: no `cpu` alias, as on hosts that mount only the combined directory.
const HOST_MOUNTS: &str = "30 1 0:26 / {root} rw - cgroup2 cgroup2 rw\n\
    40 1 0:35 / {root}/memory rw - cgroup cgroup rw,memory\n\
    38 1 0:33 / {root}/cpu,cpuacct rw - cgroup cgroup rw,cpu,cpuacct\n";

/// A fixed machine of 12 CPUs and 32 GiB under a cgroup fixture: `mountinfo` (`{root}` stands for
/// the fixture directory), `proc_cgroup` for /proc/self/cgroup, and `(path, body)` files under the
/// fixture. Returns what `plan_jobs 2.5` prints, independent of the runner it runs on.
fn plan_under(mountinfo: &str, proc_cgroup: &str, files: &[(&str, &str)]) -> usize {
    let temp = tempfile::tempdir().expect("fixture dir");
    let root = temp.path().join("cgroup");
    for (path, body) in files {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, body).unwrap();
    }
    let write = |name: &str, body: &str| {
        let file = temp.path().join(name);
        fs::write(&file, body).unwrap();
        file
    };
    let mountinfo_file = write(
        "mountinfo",
        &mountinfo.replace(
            "{root}",
            &mountinfo_escape(root.to_str().expect("utf-8 fixture path")),
        ),
    );
    let proc_file = write("proc-cgroup", proc_cgroup);
    let meminfo = write("meminfo", "MemTotal:       33554432 kB\n");
    let stub = temp.path().join("stub");
    fs::create_dir_all(&stub).unwrap();
    fs::write(stub.join("nproc"), "#!/bin/sh\necho 12\n").unwrap();
    fs::set_permissions(stub.join("nproc"), fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new("/bin/bash")
        .arg("-c")
        .arg(". bin/resources.sh && plan_jobs 2.5")
        .current_dir(REPO_ROOT)
        .env("PATH", format!("{}:/usr/bin:/bin", stub.display()))
        .env("CGROUP_MOUNTINFO", &mountinfo_file)
        .env("CGROUP_PROC", &proc_file)
        .env("PROC_MEMINFO", &meminfo)
        .output()
        .expect("run plan_jobs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .expect("a number")
}

#[test]
fn resources_plan_follows_the_cgroup_limits_of_the_process() {
    // Unlimited, the fixed machine plans min(12 cpus, 32 GiB / 2.5) = 12.
    assert_eq!(plan_under(HOST_MOUNTS, "0::/a\n", &[]), 12);
    // v1: the controller's membership names /job; its 5 GiB beats an unlimited root -> 2 jobs.
    let v1 = [
        ("memory/job/memory.limit_in_bytes", "5368709120\n"),
        ("memory/memory.limit_in_bytes", "9223372036854771712\n"),
    ];
    assert_eq!(plan_under(HOST_MOUNTS, "5:memory:/job\n", &v1), 2);
    // v2: a tighter ancestor (4 GiB on /a) beats a looser leaf (8 GiB on /a/b) -> 1 job.
    let v2 = [
        ("a/b/memory.max", "8589934592\n"),
        ("a/memory.max", "4294967296\n"),
    ];
    assert_eq!(plan_under(HOST_MOUNTS, "0::/a/b\n", &v2), 1);
    // A v2 CPU quota of 2 cores caps 12 CPUs whatever the memory.
    let quota = [("a/cpu.max", "200000 100000\n")];
    assert_eq!(plan_under(HOST_MOUNTS, "0::/a\n", &quota), 2);
    // A v1 CPU quota at /job, the controller mounted only at cpu,cpuacct -> 2 jobs.
    let cfs = [
        ("cpu,cpuacct/job/cpu.cfs_quota_us", "200000\n"),
        ("cpu,cpuacct/job/cpu.cfs_period_us", "100000\n"),
    ];
    assert_eq!(plan_under(HOST_MOUNTS, "4:cpu,cpuacct:/job\n", &cfs), 2);
}

#[test]
fn resources_plan_maps_membership_through_the_mount_root() {
    // The container sees `/tenant` mounted at {root}: its cgroup `/tenant/work` is {root}/work.
    let subtree = "30 1 0:26 /tenant {root} rw - cgroup2 cgroup2 rw\n";
    let leaf = [("work/memory.max", "4294967296\n")];
    assert_eq!(plan_under(subtree, "0::/tenant/work\n", &leaf), 1);
    let leaf_quota = [("work/cpu.max", "200000 100000\n")];
    assert_eq!(plan_under(subtree, "0::/tenant/work\n", &leaf_quota), 2);
    // The mount point is `/tenant` itself, an ancestor: its tighter limit wins over the leaf's.
    let ancestor = [
        ("work/memory.max", "17179869184\n"),
        ("memory.max", "4294967296\n"),
    ];
    assert_eq!(plan_under(subtree, "0::/tenant/work\n", &ancestor), 1);
    // A private cgroup namespace (`0::/`) under a mount rooted at `/..`: the mount point's limit
    // bounds the process; a membership climbing past that root is outside the mount.
    let above = "30 1 0:26 /.. {root} rw - cgroup2 cgroup2 rw\n";
    let top = [("memory.max", "4294967296\n")];
    assert_eq!(plan_under(above, "0::/\n", &top), 1);
    assert_eq!(plan_under(above, "0::/../../other\n", &top), 12);
    // A root that is only a string prefix of the membership does not contain it.
    assert_eq!(plan_under(subtree, "0::/tenant-other/work\n", &top), 12);
    // A mount covered by a later one on the same mount point is not what that path reads.
    let covered = "30 1 0:26 /tenant {root} rw - cgroup2 cgroup2 rw\n\
        31 30 0:26 /other {root} rw - cgroup2 cgroup2 rw\n";
    assert_eq!(plan_under(covered, "0::/tenant/work\n", &top), 12);
    // A non-cgroup mount stacked on the cgroup mount covers it just the same.
    let tmpfs = "30 1 0:26 /tenant {root} rw - cgroup2 cgroup2 rw\n\
        31 30 0:50 / {root} rw - tmpfs tmpfs rw\n";
    assert_eq!(plan_under(tmpfs, "0::/tenant/work\n", &top), 12);
    // The stack follows parent ids, not row order: after `mount --move` the top mount (30, a
    // child of 31) can be listed before the one it covers; `/tenant` is what {root} shows.
    let moved = "30 31 0:26 /tenant {root} rw - cgroup2 cgroup2 rw\n\
        31 1 0:26 /other {root} rw - cgroup2 cgroup2 rw\n";
    let leaf_4g = [("work/memory.max", "4294967296\n")];
    assert_eq!(plan_under(moved, "0::/tenant/work\n", &leaf_4g), 1);
    // A mount bound over a directory below the mount point shadows it: {root}/work is `/other`.
    let shadowed = "30 1 0:26 /tenant {root} rw - cgroup2 cgroup2 rw\n\
        32 30 0:26 /other {root}/work rw - cgroup2 cgroup2 rw\n";
    assert_eq!(plan_under(shadowed, "0::/tenant/work\n", &leaf_4g), 12);
    // A tmpfs on a HIDDEN mount below the point shadows nothing: 40 at {root} is covered by 41,
    // so 40's child tmpfs at {root}/work is not what that path shows; 41's `/tenant/work` is.
    let hidden_child = "40 1 0:27 /x {root} rw - cgroup2 cgroup2 rw\n\
        42 40 0:51 / {root}/work rw - tmpfs tmpfs rw\n\
        41 40 0:26 /tenant {root} rw - cgroup2 cgroup2 rw\n";
    assert_eq!(plan_under(hidden_child, "0::/tenant/work\n", &leaf_4g), 1);
    // A bind over the limit file itself is another file: {root}/work/memory.max is /other's.
    let file_bind = "30 1 0:26 /tenant {root} rw - cgroup2 cgroup2 rw\n\
        33 30 0:26 /other/memory.max {root}/work/memory.max rw - cgroup2 cgroup2 rw\n";
    assert_eq!(plan_under(file_bind, "0::/tenant/work\n", &leaf_4g), 12);
    // Escaped newline and trailing space in a mount point survive every read.
    let odd = "30 1 0:26 / {root}/nl\\012x rw - cgroup2 cgroup2 rw\n";
    assert_eq!(
        plan_under(odd, "0::/a\n", &[("nl\nx/a/memory.max", "4294967296\n")]),
        1
    );
    let trailing = "30 1 0:26 / {root}/sp\\040 rw - cgroup2 cgroup2 rw\n";
    assert_eq!(
        plan_under(trailing, "0::/a\n", &[("sp /a/memory.max", "4294967296\n")]),
        1
    );
    // A v1 controller mounted from a subtree, and a membership path holding a colon.
    let v1 = "40 1 0:35 /tenant {root}/memory rw - cgroup cgroup rw,memory\n";
    let colon = [("memory/job:build/memory.limit_in_bytes", "5368709120\n")];
    assert_eq!(plan_under(v1, "5:memory:/tenant/job:build\n", &colon), 2);
    // A mount point with a mountinfo octal escape (`\\040` is a space).
    let spaced = "30 1 0:26 / {root}/with\\040space rw - cgroup2 cgroup2 rw\n";
    let limit = [("with space/a/memory.max", "4294967296\n")];
    assert_eq!(plan_under(spaced, "0::/a\n", &limit), 1);
}

fn assert_status(output: &Output, expected: i32) {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for bytes in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("fixture-only-word"));
    }
}

#[test]
fn check_refuses_missing_tools_and_unusable_selected_proxies_before_grading() {
    for tool in ["cargo", "rustc"] {
        let sandbox = Sandbox::new();
        fs::remove_file(sandbox.stub_dir.join(tool)).unwrap();
        let output = sandbox.run_path("bin/check", &[("BAD_CHECK", "fmt")]);
        assert_status(&output, 75);
        assert!(!sandbox.check_log.exists());
    }
    // Present proxies are insufficient: the selected toolchain/component must run.
    for probe in ["--version", "rustc", "fmt --version", "clippy --version"] {
        let sandbox = Sandbox::new();
        let output = sandbox.run_path("bin/check", &[("BAD_PROBE", probe), ("BAD_CHECK", "fmt")]);
        assert_status(&output, 75);
        assert!(sandbox.probe_log.exists());
        assert!(!sandbox.check_log.exists());
    }
}

#[test]
fn check_private_word_coverage_controls_only_success_status() {
    for words in ["", " , \t\r\n, ", "\u{a0},\u{2003}\n"] {
        for required in ["0", "1"] {
            let sandbox = Sandbox::new();
            let output = sandbox.run_path(
                "bin/check",
                &[
                    ("PUBLIC_TREE_PRIVATE_WORDS", words),
                    ("PUBLIC_TREE_PRIVATE_WORDS_REQUIRED", required),
                ],
            );
            assert_status(&output, if required == "1" { 75 } else { 79 });
            if required == "1" {
                assert!(!sandbox.check_log.exists());
            } else {
                assert_eq!(fs::read_to_string(&sandbox.check_log).unwrap(), GRADING);
            }
        }
    }
    let sandbox = Sandbox::new();
    assert_status(
        &sandbox.run_path("bin/check", &[("PUBLIC_TREE_PRIVATE_WORDS_REQUIRED", "1")]),
        0,
    );
}

#[test]
fn check_normalizes_every_executed_failure_even_with_deferred_coverage() {
    for stage in ["fmt", "clippy", "test"] {
        for status in ["1", "75", "79"] {
            for words in ["fixture-only-word", ""] {
                let sandbox = Sandbox::new();
                let output = sandbox.run_path(
                    "bin/check",
                    &[
                        ("BAD_CHECK", stage),
                        ("CHECK_STATUS", status),
                        ("PUBLIC_TREE_PRIVATE_WORDS", words),
                    ],
                );
                assert_status(&output, 1);
                let log = fs::read_to_string(&sandbox.check_log).unwrap();
                assert!(GRADING.starts_with(&log));
                assert!(log.lines().last().unwrap().starts_with(stage));
            }
        }
    }
    let sandbox = Sandbox::new();
    assert_status(
        &sandbox.run_path(
            "bin/check",
            &[
                ("PUBLIC_TREE_PRIVATE_WORDS", ""),
                ("PUBLIC_TREE_PRIVATE_WORDS_REQUIRED", "1"),
                ("BAD_CHECK", "fmt"),
            ],
        ),
        75,
    );
    assert!(!sandbox.check_log.exists());
}

#[test]
fn hooks_translate_only_partial_success_and_keep_agent_short_circuit() {
    for hook in HOOKS {
        for (status, expected) in [(0, 0), (79, 0), (75, 75), (1, 1), (42, 42)] {
            let sandbox = Sandbox::new();
            fs::write(
                sandbox.repo.join("bin/check"),
                format!(
                    "#!/bin/sh\n[ \"$PWD\" = \"$CARGO_STUB_EXPECTED_ROOT\" ] || exit 90\necho gate >> \"$CHECK_LOG\"\nexit {status}\n"
                ),
            )
            .unwrap();
            let output = sandbox.run_path(hook, &[]);
            assert_status(&output, expected);
            assert!(sandbox.check_log.exists());
            if status == 79 {
                assert!(String::from_utf8_lossy(&output.stderr).contains("partial"));
                assert!(String::from_utf8_lossy(&output.stderr).contains("CI"));
            }
        }
    }
    for hook in &HOOKS[1..] {
        let sandbox = Sandbox::new();
        fs::write(sandbox.repo.join(".hooks-path"), ".githooks\n").unwrap();
        assert_status(&sandbox.run_path(hook, &[("BAD_CHECK", "fmt")]), 0);
        assert!(!sandbox.check_log.exists());
        assert!(!sandbox.probe_log.exists());
    }
}

#[test]
fn env_example_runtime_defaults_are_repo_local() {
    let example =
        fs::read_to_string(Path::new(REPO_ROOT).join(".env.example")).expect("read .env.example");
    for key in ["MCP_SSH_JOB_DIR", "MCP_SSH_DB"] {
        let Some(value) = env_value(&example, key) else {
            panic!(".env.example must set {key} (uncommented)");
        };
        assert!(
            value.starts_with(".local/"),
            "{key}={value} must stay repo-local under .local/"
        );
        assert!(
            !value.contains("/var/lib"),
            "{key}={value} must never point at /var/lib — that breaks a non-root fresh checkout"
        );
    }
}

/// `ps -o args=` for one pid — the input bin/stop's stale-pid check matches
/// against; empty once the process is gone.
fn ps_args(pid: u32) -> String {
    let out = Command::new("ps")
        .args(["-o", "args=", "-p"])
        .arg(pid.to_string())
        .output()
        .expect("run ps");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn stop_kills_the_serve_pid_bin_dev_records() {
    let sandbox = Sandbox::new();

    // The cargo-watch-less bin/dev path: `exec cargo run -- serve` and `cargo
    // run` execs the built binary in place, so the pid recorded in
    // `.local/dev.pid` is the server itself — ps args `target/debug/mcp-ssh
    // serve`, which the `*cargo*` half of bin/stop's check never matches.
    // `exec -a` fakes those argv words on a self-terminating sleep.
    let mut fake = Command::new("bash")
        .arg("-c")
        .arg("exec -a 'target/debug/mcp-ssh serve' sleep 30")
        .spawn()
        .expect("spawn the fake serve process");
    let pid = fake.id();

    // Wait for the exec to land: only then do the ps args show the server
    // shape the fixture must present to bin/stop (before it, the `-c` text
    // happens to contain the same words).
    let mut args = String::new();
    for _ in 0..200 {
        args = ps_args(pid);
        if args.starts_with("target/debug/mcp-ssh serve") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        args.starts_with("target/debug/mcp-ssh serve") && !args.contains("cargo"),
        "fixture must present the exec'd server's ps args, got {args:?}"
    );

    fs::create_dir_all(sandbox.repo.join(".local")).expect("create sandbox .local");
    let pid_file = sandbox.repo.join(".local/dev.pid");
    fs::write(&pid_file, format!("{pid}\n")).expect("record the pid as bin/dev would");

    let output = sandbox.run("stop");
    assert!(
        output.status.success(),
        "bin/stop failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!("stopped bin/dev (pid {pid})")),
        "bin/stop treated the recorded serve pid as stale instead of stopping it: {stdout:?}"
    );

    // The kill must actually have landed: within the poll window the recorded
    // pid can only die by bin/stop's TERM, never by its own 30s exit — and
    // being this test's own child, it is reaped here rather than checked via
    // ps (a killed-but-unreaped child still shows in ps).
    let mut death = None;
    for _ in 0..200 {
        if let Some(status) = fake.try_wait().expect("poll the fake serve process") {
            death = Some(status);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = death.expect(
        "the fake serve survived bin/stop — the `*mcp-ssh*serve*` arm of \
         bin/stop's stale-pid check is load-bearing",
    );
    assert!(
        status.code().is_none(),
        "the fake serve exited on its own instead of being killed: {status:?}"
    );
    assert!(
        !pid_file.exists(),
        "bin/stop must remove .local/dev.pid once it stopped the server"
    );
}
