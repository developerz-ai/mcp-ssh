//! The `file` tool's dispatch: which arguments each `action` needs, and the op it
//! runs with them. A missing argument is refused here — this adapter's own
//! validation, not a file-op failure, so it never becomes a `FileError`.
use rmcp::model::CallToolResult;
use tracing::Instrument;

use super::args::{FileAction, FileArgs};
use super::files::FileGuards;
use super::render::{render_file, render_file_error};
use super::{err, files, non_empty, ok};

pub(super) async fn run(args: FileArgs, guards: &FileGuards) -> CallToolResult {
    if let FileAction::Read | FileAction::List | FileAction::Grep = args.action {
        return dispatch(args, guards).await;
    }
    // A change gets a task of its own, so that it ends even if the request is dropped.
    // Dropped halfway, it would release its lock while the rename or write it awaits
    // still runs on a blocking thread, and leave its temp file behind.
    let guards = guards.clone();
    let change = async move { dispatch(args, &guards).await };
    tokio::spawn(change.in_current_span())
        .await
        .unwrap_or_else(|_| err("internal error — the change may be incomplete, check the file"))
}

async fn dispatch(args: FileArgs, guards: &FileGuards) -> CallToolResult {
    let recursive = args.recursive.unwrap_or(false);
    // An empty string is as missing as an absent key (`path=""` used to surface as
    // a bare errno). `content` and `new` are exempt: writing "" is valid.
    let (path, pattern) = (non_empty(args.path), non_empty(args.pattern));
    let (src, dest) = (non_empty(args.src), non_empty(args.dest));
    let result = match args.action {
        FileAction::Read => {
            let Some(p) = path else {
                return err("read requires `path`");
            };
            files::read(
                guards,
                &p,
                args.cursor.unwrap_or(0),
                args.limit.unwrap_or(200),
            )
            .await
        }
        FileAction::Edit => {
            let (Some(p), Some(old), Some(new)) = (path, non_empty(args.old), args.new) else {
                return err("edit requires `path`, a non-empty `old`, and `new`");
            };
            if old == new {
                return err("`old` and `new` are the same — there is nothing to change");
            }
            files::edit(guards, &p, &old, &new, args.replace_all.unwrap_or(false)).await
        }
        FileAction::Write => {
            let (Some(p), Some(c)) = (path, args.content) else {
                return err("write requires `path` and `content`");
            };
            files::write(guards, &p, &c).await
        }
        FileAction::Append => {
            let (Some(p), Some(c)) = (path, args.content) else {
                return err("append requires `path` and `content`");
            };
            files::append(guards, &p, &c).await
        }
        FileAction::Delete => {
            let Some(p) = path else {
                return err("delete requires `path`");
            };
            files::delete(guards, &p, recursive).await
        }
        FileAction::List => {
            let Some(p) = path else {
                return err("list requires `path`");
            };
            files::list(&p, recursive).await
        }
        FileAction::Grep => {
            let (Some(pat), Some(p)) = (pattern, path) else {
                return err("grep requires `pattern` and `path`");
            };
            files::grep(&pat, &p, recursive).await
        }
        FileAction::Move => {
            let (Some(s), Some(d)) = (src, dest) else {
                return err("move requires `src` and `dest`");
            };
            files::rename(guards, &s, &d).await
        }
    };
    match result {
        Ok(outcome) => ok(render_file(outcome)),
        Err(e) => err(render_file_error(&e)),
    }
}
