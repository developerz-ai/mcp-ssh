//! Deserializable argument structs for the three MCP tools, plus the leniency
//! shim `job`'s `action` needs. Split out of `mod.rs` to keep the dispatcher
//! (the tool bodies + presentation) focused on behavior, not schema shape.

// ---- bash ----

/// Longest `bash` `timeout` and `poll` `wait` honoured, in seconds: the job runs
/// on in the background anyway, so a request needn't sit open for hours.
pub const MAX_WAIT_SECS: u64 = 600;

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BashArgs {
    /// Shell command to run; not empty.
    pub cmd: String,
    /// Directory to run in; must exist.
    pub cwd: Option<String>,
    /// Seconds to wait for the output before backgrounding (default 2, at most
    /// 600). It never kills the command.
    pub timeout: Option<u64>,
    /// Return a job id at once, without waiting.
    pub bg: Option<bool>,
    /// Source `~/.bashrc`, for aliases and version managers (mise/nvm/rbenv).
    /// Default false: a faster, bare `sh -c`.
    pub interactive: Option<bool>,
    /// Short label, e.g. "build-api": the job id becomes `<title>-HH-MM-SS`, so
    /// you can tell your jobs apart.
    pub title: Option<String>,
}

// ---- job ----

/// The `job` tool's `action`. Deserialized only through [`lenient_action`], and
/// its schema is written by hand (below) because it must advertise exactly the
/// three real actions while `Unknown` carries a string no derive would leave out
/// cleanly.
#[derive(Debug, Default)]
pub enum JobAction {
    Poll,
    // Read-only and id-free, so it's the safe fallback when `action` arrives as a
    // non-string placeholder or is absent — see `lenient_action`.
    #[default]
    List,
    Kill,
    // A string naming no action (`"stop"`, `"KILL"`): an error naming the valid
    // ones, never a guess. Not advertised in the schema.
    Unknown(String),
}

/// A flat, inlined `{"type":"string","enum":[...]}` — never a `$ref` into `$defs`
/// and never a `oneOf`. Clients (Claude Desktop, codex, n8n) drop `$defs` and
/// mishandle `oneOf`, then send a garbage placeholder (`null`, `true`) that fails
/// before dispatch (MCP python-sdk #1373 has the same fix).
impl schemars::JsonSchema for JobAction {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        "JobAction".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "enum": ["poll", "list", "kill"]
        })
    }
}

impl JobAction {
    /// The action's name for a log line — fixed words only, never the raw string
    /// an unknown action carried.
    pub fn name(&self) -> &'static str {
        match self {
            JobAction::Poll => "poll",
            JobAction::List => "list",
            JobAction::Kill => "kill",
            JobAction::Unknown(_) => "unknown",
        }
    }
}

/// Tolerate the malformed `action` clients send despite the inlined schema: a
/// literal `null`, a bare `true`, a number — anything non-string — and an omitted
/// key (via `#[serde(default)]`) become the read-only `list`, instead of
/// dead-ending the whole call; it's id-free and side-effect-free, so the model
/// just gets the job list back. A *string* is the model's real intent, though: one
/// that names no action is kept as [`JobAction::Unknown`] and refused, never
/// silently turned into a listing.
pub fn lenient_action<'de, D>(de: D) -> Result<JobAction, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize as _;
    Ok(match Option::<serde_json::Value>::deserialize(de)? {
        Some(serde_json::Value::String(s)) => match s.as_str() {
            "poll" => JobAction::Poll,
            "list" => JobAction::List,
            "kill" => JobAction::Kill,
            _ => JobAction::Unknown(s),
        },
        // null, bool, number, object, or array — the client bug. Default safely.
        _ => JobAction::List,
    })
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobArgs {
    /// Default list.
    #[serde(default, deserialize_with = "lenient_action")]
    pub action: JobAction,
    /// [poll, kill] job id.
    pub id: Option<String>,
    /// [poll, list] the cursor the previous reply named, for older output or
    /// jobs. Omit for the newest.
    pub cursor: Option<u64>,
    /// [poll] seconds to wait for the job to finish before replying (default 0, at
    /// most 600).
    pub wait: Option<u64>,
    /// [poll] max lines (default 200); [list] max jobs (default and most 200).
    pub limit: Option<usize>,
}

// ---- file ----

// `#[schemars(inline)]` for the same reason as `JobAction`: keep the enum on the
// `action` property instead of a `$ref` clients drop. No lenient fallback here —
// `file` actions are destructive (delete/write/move) with no safe default, so a
// malformed `action` must error rather than be guessed.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum FileAction {
    Read,
    Edit,
    Write,
    Append,
    Delete,
    List,
    Grep,
    Move,
}

// `deny_unknown_fields`: a misspelt param (`recurse=true`, `offset=200`) must
// error, not be silently ignored — for `delete` that would change what's removed.
#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileArgs {
    pub action: FileAction,
    /// [every action but move] target path.
    pub path: Option<String>,
    /// [edit] exact text to replace, whitespace included. It must occur once,
    /// unless replace_all=true.
    pub old: Option<String>,
    /// [edit] replacement text; "" deletes `old`.
    pub new: Option<String>,
    /// [edit] replace every occurrence of `old` (default false).
    pub replace_all: Option<bool>,
    /// [write, append] text to write; missing parent directories are created.
    pub content: Option<String>,
    /// [grep] basic regular expression, as grep takes by default.
    pub pattern: Option<String>,
    /// [list, grep, delete] include everything below a directory. grep needs it
    /// for any directory, delete for a non-empty one.
    pub recursive: Option<bool>,
    /// [move] source path.
    pub src: Option<String>,
    /// [move] the full new path, not a directory to move into.
    pub dest: Option<String>,
    /// [read] line to start at (default 0): the previous reply's next_cursor.
    pub cursor: Option<usize>,
    /// [read] max lines (default 200, at most 1000; a page stops at 64 KiB).
    pub limit: Option<usize>,
}
