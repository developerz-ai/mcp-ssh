//! CHANGELOG.md is an index: one line per page of docs/changelog/, newest first, unreleased.md on
//! top. `bin/release` writes a release's line; this keeps the whole list true to the pages, and
//! says what to fix when it is not.

use std::fs;
use std::path::Path;

const COMPARE: &str = "https://github.com/developerz-ai/mcp-ssh/compare";
const UNRELEASED: &str = "unreleased";

/// A page of docs/changelog/: its file name without `.md`, and its first line.
type Page = (String, String);

fn version(name: &str) -> Option<[u64; 3]> {
    let numbers: Option<Vec<u64>> = name.split('.').map(|n| n.parse().ok()).collect();
    numbers?.try_into().ok()
}

/// The page an index line is about: the target of the link it opens with.
fn page_of(line: &str) -> Option<&str> {
    let target = line.strip_prefix("- [")?.split_once("](")?.1;
    target
        .strip_prefix("docs/changelog/")?
        .split_once(".md)")
        .map(|(name, _)| name)
}

/// What a page's line opens and closes with; the sentence between them is free. `previous` is the
/// release before it, none for the first.
fn frame(name: &str, heading: &str, previous: Option<&str>) -> Result<(String, String), String> {
    if name == UNRELEASED {
        let since = previous.unwrap_or("0.0.0");
        let open = format!("- [Unreleased](docs/changelog/{UNRELEASED}.md): ");
        return Ok((open, format!(" [Diff]({COMPARE}/v{since}...HEAD)")));
    }
    let date = heading
        .strip_prefix(&format!("# {name} — "))
        .filter(|date| date.len() == 10 && date.chars().all(|c| c.is_ascii_digit() || c == '-'));
    let Some(date) = date else {
        return Err(format!(
            "docs/changelog/{name}.md must open with `# {name} — YYYY-MM-DD`, not `{heading}`"
        ));
    };
    let diff = match previous {
        Some(previous) => format!(" [Diff]({COMPARE}/v{previous}...v{name})"),
        None => format!(" [Tag](https://github.com/developerz-ai/mcp-ssh/releases/tag/v{name})"),
    };
    Ok((
        format!("- [{name}](docs/changelog/{name}.md) ({date}): "),
        diff,
    ))
}

/// Everything wrong with the index, each as what to do about it.
fn problems(index: &str, pages: &[Page]) -> Vec<String> {
    let mut found = Vec::new();
    let mut pages: Vec<&Page> = pages.iter().collect();
    for (name, _) in &pages {
        if name != UNRELEASED && version(name).is_none() {
            found.push(format!(
                "docs/changelog/{name}.md: name it X.Y.Z.md or {UNRELEASED}.md"
            ));
        }
    }
    pages.retain(|(name, _)| name == UNRELEASED || version(name).is_some());
    // Newest first; the page that has no version yet is newer than all of them.
    pages.sort_by_key(|(name, _)| std::cmp::Reverse(version(name).unwrap_or([u64::MAX; 3])));

    let lines: Vec<&str> = index
        .lines()
        .filter(|line| line.starts_with("- "))
        .collect();
    for line in &lines {
        match page_of(line) {
            None => found.push(format!(
                "CHANGELOG.md: a line must open with `- [X.Y.Z](docs/changelog/X.Y.Z.md)`: `{line}`"
            )),
            Some(name) if !pages.iter().any(|(page, _)| page == name) => found.push(format!(
                "CHANGELOG.md lists docs/changelog/{name}.md, which does not exist: \
                 remove the line or restore the page"
            )),
            Some(_) => {}
        }
    }
    for (at, (name, heading)) in pages.iter().enumerate() {
        let (open, close) = match frame(name, heading, pages.get(at + 1).map(|p| p.0.as_str())) {
            Ok(frame) => frame,
            Err(problem) => {
                found.push(problem);
                continue;
            }
        };
        let own: Vec<&&str> = lines
            .iter()
            .filter(|line| page_of(line) == Some(name))
            .collect();
        match own[..] {
            [] => found.push(format!(
                "CHANGELOG.md does not list docs/changelog/{name}.md: \
                 add `{open}<what the release is, in one sentence>{close}`"
            )),
            [line] => {
                let sentence = line
                    .strip_prefix(&open)
                    .and_then(|l| l.strip_suffix(&close));
                if sentence.is_none_or(|sentence| sentence.trim().is_empty()) {
                    found.push(format!(
                        "CHANGELOG.md, the line of {name}: it must read \
                         `{open}<one sentence>{close}`, with the date of the page's heading; \
                         it reads `{line}`"
                    ));
                }
            }
            _ => found.push(format!(
                "CHANGELOG.md lists docs/changelog/{name}.md {} times: keep one line",
                own.len()
            )),
        }
    }
    let listed: Vec<&str> = lines.iter().filter_map(|line| page_of(line)).collect();
    let sorted: Vec<&str> = pages.iter().map(|(name, _)| name.as_str()).collect();
    let place = |name: &str| sorted.iter().position(|page| *page == name);
    for pair in listed.windows(2) {
        if place(pair[0]) > place(pair[1]) && place(pair[1]).is_some() {
            found.push(format!(
                "CHANGELOG.md is newest first: move the line of {} above {}",
                pair[1], pair[0]
            ));
        }
    }
    found
}

#[test]
fn the_index_lists_every_page_once_newest_first() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let index = fs::read_to_string(root.join("CHANGELOG.md")).expect("read CHANGELOG.md");
    let pages: Vec<Page> = fs::read_dir(root.join("docs/changelog"))
        .expect("read docs/changelog")
        .map(|entry| {
            let path = entry.expect("read docs/changelog").path();
            let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
            let name = path.file_name().unwrap().to_string_lossy();
            let name = name.strip_suffix(".md").unwrap_or(&name).to_owned();
            (name, text.lines().next().unwrap_or_default().to_owned())
        })
        .collect();
    assert!(pages.iter().any(|(name, _)| name == UNRELEASED));
    assert!(pages.len() > 17, "found only {} pages", pages.len());
    let problems = problems(&index, &pages);
    assert!(
        problems.is_empty(),
        "fix the changelog:\n{}",
        problems.join("\n")
    );
}

/// Three releases, one of them past 1.9 (which sorts after 1.10 as text), and their index.
fn fixture() -> (Vec<String>, Vec<Page>) {
    let page = |name: &str, heading: &str| (name.to_owned(), heading.to_owned());
    let pages = vec![
        page("1.10.0", "# 1.10.0 — 2030-03-01"),
        page("1.9.0", "# 1.9.0 — 2030-02-01"),
        page("1.0.0", "# 1.0.0 — 2030-01-01"),
        page(UNRELEASED, "# Unreleased"),
    ];
    let lines = vec![
        format!(
            "- [Unreleased](docs/changelog/unreleased.md): Soon. [Diff]({COMPARE}/v1.10.0...HEAD)"
        ),
        format!(
            "- [1.10.0](docs/changelog/1.10.0.md) (2030-03-01): Ten, after \
             [nine](docs/changelog/1.9.0.md). [Diff]({COMPARE}/v1.9.0...v1.10.0)"
        ),
        format!(
            "- [1.9.0](docs/changelog/1.9.0.md) (2030-02-01): Nine. [Diff]({COMPARE}/v1.0.0...v1.9.0)"
        ),
        "- [1.0.0](docs/changelog/1.0.0.md) (2030-01-01): One. \
         [Tag](https://github.com/developerz-ai/mcp-ssh/releases/tag/v1.0.0)"
            .to_owned(),
    ];
    (lines, pages)
}

#[test]
fn a_wrong_index_says_what_to_fix() {
    let (good, pages) = fixture();
    assert_eq!(problems(&good.join("\n"), &pages), Vec::<String>::new());

    let broken = |change: &dyn Fn(&mut Vec<String>), wanted: &str| {
        let mut lines = good.clone();
        change(&mut lines);
        let found = problems(&lines.join("\n"), &pages);
        assert!(
            found.len() == 1 && found[0].contains(wanted),
            "wanted one problem with {wanted:?}: {found:#?}"
        );
    };
    broken(
        &|lines| drop(lines.remove(2)),
        "does not list docs/changelog/1.9.0.md: add `- [1.9.0](docs/changelog/1.9.0.md) (2030-02-01): ",
    );
    broken(
        &|lines| lines.insert(2, lines[2].clone()),
        "1.9.0.md 2 times: keep one",
    );
    broken(
        &|lines| lines.push("- [0.9.0](docs/changelog/0.9.0.md) (2029-01-01): Old.".to_owned()),
        "0.9.0.md, which does not exist",
    );
    broken(
        &|lines| lines.swap(1, 2),
        "move the line of 1.10.0 above 1.9.0",
    );
    broken(
        &|lines| lines.swap(0, 1),
        "move the line of unreleased above 1.10.0",
    );
    broken(
        &|lines| lines[2] = lines[2].replace("2030-02-01", "2030-02-02"),
        "the line of 1.9.0: it must read `- [1.9.0](docs/changelog/1.9.0.md) (2030-02-01): ",
    );
    broken(
        &|lines| lines[0] = lines[0].replace("v1.10.0...HEAD", "v1.9.0...HEAD"),
        "the line of unreleased: it must read",
    );
    broken(
        &|lines| lines[2] = lines[2].replace("Nine.", ""),
        "the line of 1.9.0",
    );
    broken(
        &|lines| lines.push("- A change.".to_owned()),
        "a line must open with",
    );

    let mut undated = pages.clone();
    undated[1].1 = "# 1.9.0".to_owned();
    let found = problems(&good.join("\n"), &undated);
    assert!(
        found[0].contains("1.9.0.md must open with `# 1.9.0 — YYYY-MM-DD`"),
        "{found:#?}"
    );
}
