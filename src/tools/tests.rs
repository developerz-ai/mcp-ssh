use super::*;
use crate::jobs::KillOutcome;
use args::FileAction;
use rmcp::model::NumberOrString;

/// A doc'd unit enum makes schemars emit `oneOf` of `{const, description}`,
/// which Claude Desktop mishandles — the `job` tool's `action` then fails
/// deserialization before dispatch. Both action enums must render as a flat
/// `enum` (string list). Lock it so a stray `///` can't silently regress.
#[test]
fn action_enums_render_as_flat_enum_not_oneof() {
    for schema in [
        serde_json::to_value(schemars::schema_for!(JobAction)).unwrap(),
        serde_json::to_value(schemars::schema_for!(FileAction)).unwrap(),
    ] {
        assert!(
            schema.get("enum").and_then(|e| e.as_array()).is_some(),
            "action enum must be a flat string `enum`: {schema}"
        );
        assert!(
            schema.get("oneOf").is_none(),
            "action enum must NOT be `oneOf` (Claude Desktop mishandles it): {schema}"
        );
    }
}

/// The `action` enum must be inlined onto the property — `{type:string, enum}` —
/// not a `$ref` into `$defs`. Clients (Claude Desktop, codex, n8n) drop `$defs`,
/// so a `$ref` enum resolves to nothing and the model sends a garbage placeholder.
/// Lock both arg structs: no `$ref`/`$defs` anywhere, `action` is a string enum.
#[test]
fn action_enum_is_inlined_not_a_ref() {
    for schema in [
        serde_json::to_value(schemars::schema_for!(JobArgs)).unwrap(),
        serde_json::to_value(schemars::schema_for!(FileArgs)).unwrap(),
    ] {
        let s = schema.to_string();
        assert!(!s.contains("$ref"), "schema must not use $ref: {schema}");
        assert!(!s.contains("$defs"), "schema must not use $defs: {schema}");
        let action = &schema["properties"]["action"];
        assert!(
            action.get("enum").and_then(|e| e.as_array()).is_some(),
            "`action` must be an inline string enum: {schema}"
        );
    }
}

/// Clients mishandle the enum's schema and send a non-string placeholder for
/// `action` — `null`, a bare `true`, or omit it entirely. Each must deserialize
/// to the read-only `list` default instead of erroring before dispatch. A
/// *string* that names no action is the model's real intent and must not be
/// guessed: it is kept as `Unknown` (F9).
#[test]
fn job_action_garbage_or_missing_defaults_to_list() {
    for bad in [
        serde_json::json!({ "action": null }),
        serde_json::json!({ "action": true }),
        serde_json::json!({ "action": 1 }),
        serde_json::json!({}),
    ] {
        let args: JobArgs = serde_json::from_value(bad.clone()).unwrap();
        assert!(
            matches!(args.action, JobAction::List),
            "expected list default for {bad}"
        );
    }
    for unknown in ["bogus", "stop", "KILL"] {
        let args: JobArgs =
            serde_json::from_value(serde_json::json!({ "action": unknown })).unwrap();
        assert!(
            matches!(&args.action, JobAction::Unknown(s) if s == unknown),
            "{unknown} must not become list"
        );
    }

    let explicit: JobArgs =
        serde_json::from_value(serde_json::json!({ "action": "poll" })).unwrap();
    assert!(matches!(explicit.action, JobAction::Poll));
    let kill: JobArgs = serde_json::from_value(serde_json::json!({ "action": "kill" })).unwrap();
    assert!(matches!(kill.action, JobAction::Kill));

    // MCP spec: the advertised inputSchema must match behavior. `action` now
    // has a default, so it must NOT be listed `required` — clients (and the
    // model) are then free to omit it.
    let schema = serde_json::to_value(schemars::schema_for!(JobArgs)).unwrap();
    let required = schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|r| r.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(
        !required.contains(&"action"),
        "`action` must not be required once it has a default: {schema}"
    );
}

/// `FileArgs` with everything unset but `action` — each test fills only the
/// fields its own action needs.
fn file_args(action: FileAction) -> FileArgs {
    FileArgs {
        action,
        path: None,
        old: None,
        new: None,
        replace_all: None,
        content: None,
        pattern: None,
        recursive: None,
        src: None,
        dest: None,
        cursor: None,
        limit: None,
    }
}

/// The text a tool call handed back, plus whether it was flagged an error.
fn result_text(r: &CallToolResult) -> (String, bool) {
    let text = r
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap_or_default();
    (text, r.is_error.unwrap_or(false))
}

/// The agent-facing wording lives here in the adapter, not in `files` — the ops
/// return facts. Drive the real dispatch over both sides of that boundary: a
/// mutating op reads as its confirmation sentence, and a typed failure gains the
/// next-step hint only this layer can phrase (it names `file`'s own actions).
#[tokio::test]
async fn file_dispatch_renders_outcomes_and_next_step_hints() {
    let tools = tools();
    let req = || RequestId(NumberOrString::Number(7));
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    let call = async |args: FileArgs| {
        let r = tools
            .file(Parameters(args), req(), Extensions::default())
            .await
            .unwrap();
        result_text(&r)
    };

    let note = path("note.txt");
    let (out, is_err) = call(FileArgs {
        path: Some(note.clone()),
        content: Some("hello".into()),
        ..file_args(FileAction::Write)
    })
    .await;
    assert_eq!(out, format!("wrote 5 bytes to {note}"));
    assert!(!is_err, "a completed write is not an error result");

    let moved = path("moved.txt");
    let (out, _) = call(FileArgs {
        src: Some(note.clone()),
        dest: Some(moved.clone()),
        ..file_args(FileAction::Move)
    })
    .await;
    assert_eq!(out, format!("moved {note} -> {moved}"));

    // Move onto an occupied path: the refusal keeps its "what to do instead".
    call(FileArgs {
        path: Some(note.clone()),
        content: Some("again".into()),
        ..file_args(FileAction::Write)
    })
    .await;
    let (out, is_err) = call(FileArgs {
        src: Some(note.clone()),
        dest: Some(moved),
        ..file_args(FileAction::Move)
    })
    .await;
    assert!(
        is_err && out.contains("destination exists") && out.contains("won't overwrite"),
        "a clobbering move must explain the alternative: {out}"
    );

    // Reading a directory redirects to `list` — the hint names the tool surface,
    // which is exactly why it belongs to the adapter and not to `files`.
    let (out, is_err) = call(FileArgs {
        path: Some(dir.path().to_string_lossy().into_owned()),
        ..file_args(FileAction::Read)
    })
    .await;
    assert!(
        is_err && out.contains("is a directory") && out.contains("file(action=\"list\""),
        "a directory read must redirect to list: {out}"
    );

    let (out, is_err) = call(FileArgs {
        pattern: Some("nothing-matches-this".into()),
        path: Some(note),
        ..file_args(FileAction::Grep)
    })
    .await;
    assert_eq!(out, "[grep: no matches]");
    assert!(!is_err, "zero matches is a marked result, not an error");
}

/// A missing argument is this adapter's own validation, not a file-op failure:
/// it must come back as an error result naming the field, never reach `files`.
#[tokio::test]
async fn file_dispatch_rejects_missing_arguments() {
    let tools = tools();
    for (args, want) in [
        (file_args(FileAction::Read), "read requires `path`"),
        (
            file_args(FileAction::Edit),
            "edit requires `path`, a non-empty `old`, and `new`",
        ),
        (
            file_args(FileAction::Write),
            "write requires `path` and `content`",
        ),
        (
            file_args(FileAction::Append),
            "append requires `path` and `content`",
        ),
        (file_args(FileAction::Delete), "delete requires `path`"),
        (file_args(FileAction::List), "list requires `path`"),
        (
            file_args(FileAction::Grep),
            "grep requires `pattern` and `path`",
        ),
        (
            file_args(FileAction::Move),
            "move requires `src` and `dest`",
        ),
    ] {
        let r = tools
            .file(
                Parameters(args),
                RequestId(NumberOrString::Number(1)),
                Extensions::default(),
            )
            .await
            .unwrap();
        assert_eq!(result_text(&r), (want.to_string(), true));
    }

    // An empty string is as missing as an absent key — it never reaches `files`.
    let empty = || Some(String::new());
    let edit = |old: &str, new: Option<&str>| FileArgs {
        path: Some("/tmp/x".into()),
        old: Some(old.into()),
        new: new.map(str::to_string),
        ..file_args(FileAction::Edit)
    };
    for (args, want) in [
        (
            edit("", Some("b")),
            "edit requires `path`, a non-empty `old`, and `new`",
        ),
        // Unlike an empty `new`, which deletes, a forgotten one is not guessed.
        (
            edit("a", None),
            "edit requires `path`, a non-empty `old`, and `new`",
        ),
        (
            edit("a", Some("a")),
            "`old` and `new` are the same — there is nothing to change",
        ),
        (
            FileArgs {
                path: empty(),
                ..file_args(FileAction::Read)
            },
            "read requires `path`",
        ),
        (
            FileArgs {
                pattern: empty(),
                path: Some("/tmp".into()),
                ..file_args(FileAction::Grep)
            },
            "grep requires `pattern` and `path`",
        ),
        (
            FileArgs {
                src: Some("/tmp/a".into()),
                dest: empty(),
                ..file_args(FileAction::Move)
            },
            "move requires `src` and `dest`",
        ),
    ] {
        let r = tools
            .file(
                Parameters(args),
                RequestId(NumberOrString::Number(1)),
                Extensions::default(),
            )
            .await
            .unwrap();
        assert_eq!(result_text(&r), (want.to_string(), true));
    }
}

/// `edit` reports what it replaced, and each refusal names the way out.
#[tokio::test]
async fn file_edit_reads_as_what_it_did_or_what_to_do_instead() {
    let tools = tools();
    let dir = tempfile::tempdir().unwrap();
    let conf = dir.path().join("app.conf");
    let path = conf.to_str().unwrap();
    std::fs::write(&conf, "a=1\nb=1\n").unwrap();
    let call = async |old: &str, new: &str, replace_all| {
        let args = FileArgs {
            path: Some(path.into()),
            old: Some(old.into()),
            new: Some(new.into()),
            replace_all,
            ..file_args(FileAction::Edit)
        };
        let id = RequestId(NumberOrString::Number(1));
        let r = tools
            .file(Parameters(args), id, Extensions::default())
            .await;
        result_text(&r.unwrap())
    };

    let (out, is_err) = call("=1", "=2", None).await;
    assert!(
        is_err
            && out.contains("2 times")
            && out.contains("surrounding")
            && out.contains("replace_all=true"),
        "{out}"
    );
    let done = |text: String| (text, false);
    assert_eq!(
        call("a=1", "a=2", None).await,
        done(format!("replaced 1 occurrence in {path}"))
    );
    assert_eq!(
        call("\n", "\r\n", Some(true)).await,
        done(format!("replaced 2 occurrences in {path}"))
    );
    let (out, is_err) = call("a=2\nb=1", "x", None).await;
    assert!(
        is_err && out.contains("not found") && out.contains("CRLF"),
        "{out}"
    );
    let (out, is_err) = call("c=3", "x", None).await;
    assert!(is_err && out.contains("match the file exactly"), "{out}");
    assert_eq!(std::fs::read_to_string(&conf).unwrap(), "a=2\r\nb=1\r\n");
}

/// F2: deleting a populated directory without the opt-in is refused, names
/// the fix, and leaves the tree whole.
#[tokio::test]
async fn file_delete_of_populated_dir_requires_recursive() {
    let tools = tools();
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    std::fs::write(tree.join("keep.txt"), "k").unwrap();
    let delete = |recursive| FileArgs {
        path: Some(tree.to_string_lossy().into_owned()),
        recursive,
        ..file_args(FileAction::Delete)
    };

    let r = tools
        .file(
            Parameters(delete(None)),
            RequestId(NumberOrString::Number(1)),
            Extensions::default(),
        )
        .await
        .unwrap();
    let (out, is_err) = result_text(&r);
    assert!(is_err && out.contains("recursive=true"), "{out}");
    assert!(tree.join("keep.txt").exists());

    let r = tools
        .file(
            Parameters(delete(Some(true))),
            RequestId(NumberOrString::Number(2)),
            Extensions::default(),
        )
        .await
        .unwrap();
    assert!(!result_text(&r).1);
    assert!(!tree.exists());
}

/// F10: a misspelt param must fail deserialization, not be silently dropped —
/// `recurse=true` on a delete would otherwise change what gets removed.
#[test]
fn file_args_reject_unknown_fields() {
    let bad = serde_json::json!({ "action": "delete", "path": "/x", "recurse": true });
    assert!(serde_json::from_value::<FileArgs>(bad).is_err());
    let good = serde_json::json!({ "action": "delete", "path": "/x", "recursive": true });
    assert!(serde_json::from_value::<FileArgs>(good).is_ok());
}

/// F14: the `file` span names the action (enum name only) and closes with an
/// outcome; the path and content never reach the log.
#[tokio::test]
async fn file_dispatch_logs_action_and_outcome_not_path_or_content() {
    let logs = crate::log_capture_tests::capture();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secret-name.txt");

    tools()
        .file(
            Parameters(FileArgs {
                path: Some(path.to_string_lossy().into_owned()),
                content: Some("s3cret-content".into()),
                ..file_args(FileAction::Write)
            }),
            RequestId(NumberOrString::Number(9)),
            Extensions::default(),
        )
        .await
        .unwrap();

    let out = logs.text();
    assert!(out.contains("tool=\"file\""), "{out}");
    assert!(out.contains("action=Write"), "{out}");
    assert!(out.contains("outcome=\"ok\""), "{out}");
    assert!(out.contains("request_id=9"), "{out}");
    assert!(
        !out.contains("secret-name") && !out.contains("s3cret"),
        "{out}"
    );
}

/// F14 holds for a call the adapter itself refuses, as it does for `bash`/`job`.
#[tokio::test]
async fn file_dispatch_logs_an_outcome_for_a_missing_argument() {
    let logs = crate::log_capture_tests::capture();
    tools()
        .file(
            Parameters(file_args(FileAction::Read)),
            RequestId(NumberOrString::Number(3)),
            Extensions::default(),
        )
        .await
        .unwrap();
    let out = logs.text();
    assert!(out.contains("outcome=\"error\""), "{out}");
}

fn bash_args(cmd: &str) -> BashArgs {
    BashArgs {
        cmd: cmd.into(),
        cwd: None,
        timeout: None,
        bg: None,
        interactive: None,
        title: None,
    }
}

fn job_args(action: JobAction, id: Option<&str>) -> JobArgs {
    JobArgs {
        action,
        id: id.map(str::to_string),
        cursor: None,
        limit: None,
        wait: None,
    }
}

async fn call_bash(tools: &Tools, args: BashArgs) -> (String, bool) {
    let r = tools
        .bash(
            Parameters(args),
            RequestId(NumberOrString::Number(1)),
            Extensions::default(),
        )
        .await
        .unwrap();
    result_text(&r)
}

async fn call_job(tools: &Tools, args: JobArgs) -> (String, bool) {
    let r = tools
        .job(
            Parameters(args),
            RequestId(NumberOrString::Number(1)),
            Extensions::default(),
        )
        .await
        .unwrap();
    result_text(&r)
}

/// F16 + K14: an empty `cmd` is refused before anything runs; a bad `cwd` is
/// named; `bg` reads as started, not as "still running after the window".
#[tokio::test]
async fn bash_validates_its_input_and_words_bg_as_started() {
    let tools = tools();
    assert_eq!(
        call_bash(&tools, bash_args("  ")).await,
        ("bash requires a non-empty `cmd`".to_string(), true)
    );
    let (out, is_err) = call_bash(
        &tools,
        BashArgs {
            cwd: Some("/no/such/dir".into()),
            ..bash_args("true")
        },
    )
    .await;
    assert!(
        is_err && out.starts_with("cwd /no/such/dir is not usable"),
        "{out}"
    );
    let (out, is_err) = call_bash(
        &tools,
        BashArgs {
            bg: Some(true),
            ..bash_args("true")
        },
    )
    .await;
    assert!(
        !is_err && out.contains("started in the background"),
        "{out}"
    );
}

/// F10: a misspelt param fails deserialization instead of being dropped.
#[test]
fn bash_and_job_args_reject_unknown_fields() {
    let bad = serde_json::json!({ "cmd": "ls", "timout": 5 });
    assert!(serde_json::from_value::<BashArgs>(bad).is_err());
    let bad = serde_json::json!({ "action": "poll", "id": "x", "offset": 200 });
    assert!(serde_json::from_value::<JobArgs>(bad).is_err());
}

/// F9: an unknown action string is refused by name, with the valid ones.
#[tokio::test]
async fn job_unknown_action_is_an_error_naming_the_valid_ones() {
    let (out, is_err) = call_job(
        &tools(),
        job_args(JobAction::Unknown("stop".into()), Some("x")),
    )
    .await;
    assert!(
        is_err && out.contains("\"stop\"") && out.contains("poll, list, kill"),
        "{out}"
    );
}

/// K8: each kill outcome reads as what happened — never "no such job" for a
/// job that exists.
#[tokio::test]
async fn job_kill_wording_per_outcome() {
    let tools = tools();
    let (out, is_err) = call_job(&tools, job_args(JobAction::Kill, Some("nope"))).await;
    assert_eq!((out.as_str(), is_err), ("no such job: nope", true));

    call_bash(&tools, bash_args("echo done")).await;
    let listed = tools.jobs.list(0, None).await.unwrap();
    let finished = listed.jobs[0].id.as_ref().to_string();
    let (out, is_err) = call_job(&tools, job_args(JobAction::Kill, Some(&finished))).await;
    assert!(
        is_err && out.contains("is not running (status: exited)"),
        "{out}"
    );

    let (out, _) = call_bash(
        &tools,
        BashArgs {
            bg: Some(true),
            title: Some("sleeper".into()),
            ..bash_args("sleep 300")
        },
    )
    .await;
    let running = out.split_whitespace().nth(1).unwrap().to_string();
    assert_eq!(
        call_job(&tools, job_args(JobAction::Kill, Some(&running))).await,
        (format!("killed {running}"), false)
    );

    let rendered = |o| result_text(&job_render::kill(&JobId::from("j"), Ok(o), None));
    assert!(
        rendered(KillOutcome::KilledLeftovers)
            .0
            .contains("left running")
    );
    assert!(
        rendered(KillOutcome::NoProcessGroup)
            .0
            .contains("no recorded process group")
    );
    assert!(
        rendered(KillOutcome::CorruptProcessGroup { pgid: 0 })
            .0
            .contains("refusing to signal")
    );
    let (out, is_err) = rendered(KillOutcome::NotSignalled {
        error: std::io::Error::from_raw_os_error(libc::EINVAL),
    });
    assert!(is_err && out.contains("may still be running"), "{out}");
    let (out, is_err) = result_text(&job_render::kill(
        &JobId::from("j"),
        Err(crate::jobs::JobError::Store(rusqlite::Error::InvalidQuery)),
        None,
    ));
    assert!(
        is_err && out == "job store unavailable — try again shortly",
        "{out}"
    );
}

/// `wait` holds the poll until the job is done and answers with its result; a job
/// that outlasts it is reported as it stands, and an unknown id at once.
#[tokio::test]
async fn job_poll_waits_for_the_job_to_finish() {
    let tools = tools();
    let start = async |cmd: &str, title: &str| {
        let args = BashArgs {
            bg: Some(true),
            title: Some(title.into()),
            ..bash_args(cmd)
        };
        let (out, _) = call_bash(&tools, args).await;
        assert!(out.contains("wait=60"), "the reply offers it: {out}");
        out.split_whitespace().nth(1).unwrap().to_string()
    };
    let poll = async |id: &str, wait| {
        let args = JobArgs {
            wait: Some(wait),
            ..job_args(JobAction::Poll, Some(id))
        };
        let began = std::time::Instant::now();
        (call_job(&tools, args).await, began.elapsed().as_millis())
    };

    let quick = start("sleep 0.5; echo finished", "quick").await;
    // Far past the clamp: it must neither overflow nor be waited out.
    let ((out, is_err), took) = poll(&quick, u64::MAX).await;
    assert!(
        !is_err && out.contains("exited") && out.contains("finished"),
        "{out}"
    );
    assert!(
        took < 10_000,
        "returned {took} ms after a 0.5 s job started"
    );

    let slow = start("echo so-far; sleep 300", "slow").await;
    let ((out, is_err), took) = poll(&slow, 1).await;
    assert!(
        !is_err && out.contains("running") && out.contains("so-far"),
        "{out}"
    );
    assert!((1000..10_000).contains(&took), "waited {took} ms of 1 s");
    call_job(&tools, job_args(JobAction::Kill, Some(&slow))).await;

    let ((out, is_err), took) = poll("nope", 600).await;
    assert!(is_err && out == "no such job: nope", "{out}");
    assert!(
        took < 5000,
        "an unknown id is not worth waiting for: {took} ms"
    );
}

/// B6: `list` is a bounded page, newest first, with the cursor to the next.
#[tokio::test]
async fn job_list_is_a_bounded_page_with_a_cursor() {
    let db = crate::db::Db::memory();
    let store = JobStore::new(
        tempfile::tempdir().unwrap().keep(),
        std::time::Duration::from_secs(2),
        crate::jobs::Shell::sh(),
        db.clone(),
    )
    .unwrap();
    let agents = Arc::new(Store::new(crate::db::Db::memory()));
    let tools = Tools::new(store, agents, FileGuards::default());
    db.call(|c| {
        let tx = c.unchecked_transaction()?;
        for i in 0..5000 {
            // Recent: the store's startup reaper pass runs meanwhile and drops old rows.
            tx.execute(
                "INSERT INTO jobs (id, status, code, started_unix) \
                 VALUES (?1, 'exited', 0, unixepoch() + ?2)",
                rusqlite::params![format!("job-{i:05}"), i],
            )?;
        }
        tx.commit()
    })
    .await
    .unwrap();
    let (out, is_err) = call_job(&tools, job_args(JobAction::List, None)).await;
    assert!(!is_err);
    assert!(out.len() <= 64 * 1024, "{} bytes", out.len());
    assert!(
        out.find("job-04999").unwrap() < out.find("job-04998").unwrap(),
        "newest first"
    );
    assert!(
        out.ends_with("[older jobs: job(action=\"list\", cursor=200)]"),
        "{}",
        &out[out.len() - 80..]
    );
}

/// F14: the `job` span names the action and closes with an outcome.
#[tokio::test]
async fn job_dispatch_logs_action_and_outcome() {
    let logs = crate::log_capture_tests::capture();
    tools()
        .job(
            Parameters(job_args(JobAction::Poll, Some("nope"))),
            RequestId(NumberOrString::Number(5)),
            Extensions::default(),
        )
        .await
        .unwrap();
    let out = logs.text();
    assert!(
        out.contains("action=\"poll\"") && out.contains("outcome=\"error\""),
        "{out}"
    );
}

fn tools() -> Tools {
    let dir = tempfile::tempdir().unwrap().keep();
    let store = JobStore::new(
        dir,
        std::time::Duration::from_secs(2),
        crate::jobs::Shell::sh(),
        crate::db::Db::memory(),
    )
    .unwrap();
    let agents = Arc::new(Store::new(crate::db::Db::memory()));
    Tools::new(store, agents, FileGuards::default())
}

/// Every tool dispatch emits an event inside a span carrying `tool` +
/// `request_id` (CLAUDE.md). The subscriber here mirrors prod (no
/// `FmtSpan` span events), so a green assertion proves the *event* — not
/// span lifecycle logging prod disables — carries the fields. `bash` is
/// representative; `job`/`file` wrap identically.
#[tokio::test]
async fn bash_dispatch_emits_event_with_tool_and_request_id() {
    let logs = crate::log_capture_tests::capture();

    tools()
        .bash(
            Parameters(BashArgs {
                cmd: "true".into(),
                cwd: None,
                timeout: None,
                bg: None,
                interactive: None,
                title: None,
            }),
            RequestId(NumberOrString::Number(42)),
            Extensions::default(),
        )
        .await
        .unwrap();

    let out = logs.text();
    assert!(
        out.contains("tool=\"bash\""),
        "span must tag tool=bash: {out}"
    );
    assert!(
        out.contains("request_id=42"),
        "span must carry the request id: {out}"
    );
}

fn rejected(name: &str, arguments: serde_json::Value) -> Option<(&'static str, &'static str)> {
    let serde_json::Value::Object(arguments) = arguments else {
        panic!("arguments must be an object");
    };
    reject::rejection(name, Some(&arguments)).map(|r| (r.tool, r.reason))
}

/// Each way rmcp refuses a call before dispatch maps to a fixed reason word; a
/// call the tool body will see (incl. `job`'s lenient `action`) is no rejection.
#[test]
fn rejection_names_the_tool_and_a_fixed_reason() {
    use serde_json::json;
    for (name, arguments, expected) in [
        (
            "bash",
            json!({ "cmd": "x", "timout": 5 }),
            Some(("bash", "unknown_field")),
        ),
        (
            "bash",
            json!({ "cwd": "/" }),
            Some(("bash", "missing_field")),
        ),
        (
            "bash",
            json!({ "cmd": "x", "timeout": "5" }),
            Some(("bash", "invalid_type")),
        ),
        (
            "job",
            json!({ "action": "list", "job": "a" }),
            Some(("job", "unknown_field")),
        ),
        (
            "file",
            json!({ "action": "remove", "path": "/x" }),
            Some(("file", "unknown_variant")),
        ),
        (
            "file",
            json!({ "path": "/x" }),
            Some(("file", "missing_field")),
        ),
        (
            "shell",
            json!({ "cmd": "x" }),
            Some(("unknown", "unknown_tool")),
        ),
        ("bash", json!({ "cmd": "x" }), None),
        ("job", json!({ "action": null }), None),
        ("job", json!({ "action": "stop" }), None),
        ("file", json!({ "action": "read", "path": "/x" }), None),
    ] {
        assert_eq!(
            rejected(name, arguments.clone()),
            expected,
            "{name} {arguments}"
        );
    }
    assert_eq!(
        reject::rejection("job", None),
        None,
        "absent arguments are an empty object, as rmcp reads them"
    );
}

/// The check must agree with what rmcp's `Parameters<T>` does to the same
/// arguments, or a call could be logged as rejected and still run (or the reverse).
#[test]
fn rejection_agrees_with_parameters_deserialization() {
    use serde_json::json;
    fn refused<T: serde::de::DeserializeOwned>(arguments: &serde_json::Value) -> bool {
        serde_json::from_value::<Parameters<T>>(arguments.clone()).is_err()
    }
    for (tool, arguments) in [
        (
            "file",
            json!({ "action": "delete", "path": "/x", "recurse": true }),
        ),
        (
            "file",
            json!({ "action": "delete", "path": "/x", "recursive": true }),
        ),
        (
            "file",
            json!({ "action": "read", "path": "/x", "cursor": -1 }),
        ),
        ("file", json!({ "action": "read", "path": 7 })),
        // `job`'s lenient `action`: a placeholder or a missing key runs as `list`.
        ("job", json!({})),
        ("job", json!({ "action": null })),
        ("job", json!({ "action": 1 })),
        ("job", json!({ "action": "poll", "id": "job-01-02-03" })),
        ("job", json!({ "action": "restart" })),
        ("job", json!({ "action": "list", "limit": "ten" })),
        ("job", json!({ "action": "list", "page": 2 })),
        ("bash", json!({ "cmd": "true" })),
        ("bash", json!({ "cmd": "true", "bg": true, "timeout": 5 })),
        ("bash", json!({})),
        ("bash", json!({ "cmd": "true", "timout": 5 })),
        ("bash", json!({ "cmd": "true", "timeout": "5" })),
    ] {
        let refused = match tool {
            "file" => refused::<FileArgs>(&arguments),
            "job" => refused::<JobArgs>(&arguments),
            _ => refused::<BashArgs>(&arguments),
        };
        assert_eq!(
            rejected(tool, arguments.clone()).is_some(),
            refused,
            "{tool} {arguments}"
        );
    }
}

/// The line names the tool, the reason and the request — and nothing the agent
/// sent: serde's own message would quote the offending value and key.
#[test]
fn rejected_call_logs_tool_and_reason_never_an_argument() {
    let logs = crate::log_capture_tests::capture();
    for arguments in [
        serde_json::json!({ "cmd": "echo s3cret-cmd", "timeout": "s3cret-value" }),
        serde_json::json!({ "cmd": "echo s3cret-cmd", "s3cret-key": 1 }),
    ] {
        let serde_json::Value::Object(arguments) = arguments else {
            unreachable!()
        };
        let request = rmcp::model::CallToolRequestParams::new("bash").with_arguments(arguments);
        reject::log_if_rejected(&request, &NumberOrString::Number(7));
    }
    let request = rmcp::model::CallToolRequestParams::new("s3cret-tool");
    reject::log_if_rejected(&request, &NumberOrString::Number(8));

    let out = logs.text();
    assert!(out.contains("WARN"), "{out}");
    assert!(out.contains("rejected"), "{out}");
    assert!(out.contains("tool=\"bash\""), "{out}");
    assert!(out.contains("reason=\"invalid_type\""), "{out}");
    assert!(out.contains("reason=\"unknown_field\""), "{out}");
    assert!(out.contains("reason=\"unknown_tool\""), "{out}");
    assert!(out.contains("request_id=7"), "{out}");
    assert!(!out.contains("s3cret"), "{out}");
}

/// A call the tool body will run is not logged as rejected.
#[test]
fn accepted_call_logs_no_rejection() {
    let logs = crate::log_capture_tests::capture();
    let mut arguments = rmcp::model::JsonObject::new();
    arguments.insert("cmd".into(), "true".into());
    let request = rmcp::model::CallToolRequestParams::new("bash").with_arguments(arguments);
    reject::log_if_rejected(&request, &NumberOrString::Number(1));
    assert!(!logs.text().contains("rejected"), "{}", logs.text());
}

/// The advertised surface is still the three tools with the input schema derived
/// from their arg structs — the rejection log sits beside the router, it must
/// never replace `Parameters<T>` (and with it the schema) with raw JSON.
#[test]
fn advertised_input_schemas_are_the_arg_structs() {
    use rmcp::handler::server::common::schema_for_input;
    let router = Tools::tool_router();
    let names: Vec<_> = router.list_all().into_iter().map(|t| t.name).collect();
    assert_eq!(names, ["bash", "file", "job"]);
    for (name, expected) in [
        ("bash", schema_for_input::<Parameters<BashArgs>>()),
        ("job", schema_for_input::<Parameters<JobArgs>>()),
        ("file", schema_for_input::<Parameters<FileArgs>>()),
    ] {
        let tool = router.get(name).expect("tool registered");
        assert_eq!(tool.input_schema, expected.unwrap(), "{name}");
        assert_eq!(
            tool.input_schema.get("additionalProperties"),
            Some(&serde_json::Value::Bool(false)),
            "{name} must stay deny_unknown_fields"
        );
    }
}

/// Clients show and gate tools by these: every tool can destroy something, so none
/// may claim to be read-only; only `bash` reaches past the host.
#[test]
fn annotations_are_honest_about_each_tool() {
    let router = Tools::tool_router();
    let hints = |name: &str| {
        let hints = router.get(name).unwrap().annotations.clone().unwrap();
        assert!(hints.title.is_some_and(|t| !t.is_empty()), "{name} title");
        assert_eq!(hints.read_only_hint, Some(false), "{name}");
        assert_eq!(hints.destructive_hint, Some(true), "{name}");
        (hints.idempotent_hint, hints.open_world_hint)
    };
    assert_eq!(hints("bash"), (Some(false), Some(true)));
    assert_eq!(hints("job"), (Some(true), Some(false)));
    assert_eq!(hints("file"), (Some(false), Some(false)));
}

/// `initialize` names this server and its version, not rmcp's.
#[tokio::test]
async fn server_info_is_ours() {
    let info = tools().get_info().server_info;
    assert_eq!(info.name, "mcp-ssh");
    assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
    assert!(info.title.is_some());
}

/// Every session reads the whole surface, so its size is a cost paid each time:
/// growing past this should be a decision, not a drift. (2.2.0, without `edit`,
/// `wait` and the annotations, took 5148 bytes.)
#[test]
fn the_advertised_surface_stays_within_its_budget() {
    let tools = serde_json::to_string(&Tools::tool_router().list_all()).unwrap();
    assert!(tools.len() <= 5300, "{} bytes", tools.len());
}

// ---- agents: presence, `by`, owner notes ----

fn agent(id: &str, name: &str) -> crate::agent::Agent {
    crate::agent::Agent::new(id.into(), Some(name))
}

fn summary(id: &str, owner: Option<crate::agent::Agent>) -> crate::jobs::JobSummary {
    crate::jobs::JobSummary {
        id: JobId::from(id),
        state: crate::jobs::JobState::Running,
        owner,
    }
}

#[test]
fn job_list_opens_with_presence_and_marks_each_owner() {
    let (me, other) = (agent("me", "claude-code"), agent("other", "cursor"));
    let page = crate::jobs::JobList {
        jobs: vec![
            summary("mine", Some(me.clone())),
            summary("theirs", Some(other.clone())),
            summary("legacy", None),
        ],
        next_cursor: None,
    };
    let active = Ok(vec![other.clone(), me.clone()]);
    let (out, is_err) = result_text(&job_render::list(Ok(page), Some(&me), active));
    assert!(!is_err, "{out}");
    let (presence, json) = out.split_once('\n').unwrap();
    assert_eq!(
        presence,
        format!(
            "2 agents active (last 15 min): you ({}), {}",
            me.label(),
            other.label()
        )
    );
    let rows: serde_json::Value = serde_json::from_str(json).unwrap();
    let by: Vec<&str> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["by"].as_str().unwrap())
        .collect();
    assert_eq!(by, ["you", other.label().as_str(), "unknown"]);
}

#[test]
fn presence_counts_the_caller_even_when_not_yet_recorded_or_unreadable() {
    let me = agent("me", "solo");
    let empty = crate::jobs::JobList {
        jobs: vec![],
        next_cursor: None,
    };
    let (out, _) = result_text(&job_render::list(Ok(empty), Some(&me), Ok(vec![])));
    assert!(
        out.starts_with(&format!(
            "1 agent active (last 15 min): you ({})\n",
            me.label()
        )),
        "{out}"
    );
    let empty = crate::jobs::JobList {
        jobs: vec![],
        next_cursor: None,
    };
    let down = Err(crate::oauth::StoreUnavailable);
    let (out, is_err) = result_text(&job_render::list(Ok(empty), Some(&me), down));
    assert!(
        !is_err && out.starts_with("(which agents are active is unavailable"),
        "{out}"
    );
}

#[test]
fn poll_and_kill_of_another_agents_job_say_whose_it_is() {
    let page = crate::jobs::TailPage {
        lines: vec!["hello".into()],
        older: None,
    };
    let id = JobId::from("theirs");
    let polled = Ok(Some((crate::jobs::JobState::Running, page)));
    let (out, is_err) = result_text(&job_render::poll(&id, polled, Some("cursor#9b1c")));
    assert!(!is_err);
    assert!(
        out.starts_with("[started by another agent: cursor#9b1c]\n{\"status\":\"running\"}"),
        "{out}"
    );

    let (out, is_err) = result_text(&job_render::kill(
        &id,
        Ok(KillOutcome::Killed),
        Some("cursor#9b1c"),
    ));
    assert!(!is_err);
    assert_eq!(
        out,
        "[started by another agent: cursor#9b1c]\nkilled theirs"
    );
    // Your own job reads as before.
    let (out, _) = result_text(&job_render::kill(&id, Ok(KillOutcome::Killed), None));
    assert_eq!(out, "killed theirs");
}
