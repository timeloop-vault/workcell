//! The rule itself: line counts and the allowlist in, problems out. No git and no files.

use std::collections::BTreeMap;

/// The most lines a file that is not on the allowlist may have.
const LIMIT: usize = 1000;

/// Counts newline bytes, as `wc -l` does.
pub fn line_count(content: &[u8]) -> usize {
    content.split(|&byte| byte == b'\n').count() - 1
}

/// Everything that breaks the rule. `counts` maps each file, with `/` separators, to its lines.
pub fn problems(counts: &BTreeMap<String, usize>, allowlist: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let entries = parse_allowlist(allowlist, &mut problems);

    for (&path, &entry) in &entries {
        let Some(&count) = counts.get(path) else {
            problems.push(format!(
                "{path}: 0 lines, the file is gone (entry {entry}, limit {LIMIT}). \
                 Remove the entry."
            ));
            continue;
        };
        if count <= LIMIT {
            problems.push(format!(
                "{path}: {count} lines, within the limit of {LIMIT}. Remove the entry."
            ));
        } else if count > entry {
            problems.push(format!(
                "{path}: {count} lines, limit {entry}. A listed file may only shrink. \
                 Split the file."
            ));
        } else if count < entry {
            problems.push(format!(
                "{path}: {count} lines, limit {entry}. The file shrank. \
                 Lower the entry to {count}."
            ));
        }
    }

    for (path, &count) in counts {
        if count > LIMIT && !entries.contains_key(path.as_str()) {
            problems.push(format!(
                "{path}: {count} lines, limit {LIMIT}. Split the file."
            ));
        }
    }
    problems
}

/// Reads one `<count> <path>` entry per line; `#` comments and blank lines are skipped.
fn parse_allowlist<'a>(text: &'a str, problems: &mut Vec<String>) -> BTreeMap<&'a str, usize> {
    let mut entries = BTreeMap::new();
    for (number, line) in (1..).zip(text.lines()) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let entry = line
            .split_once(' ')
            .and_then(|(count, path)| Some((count.parse::<usize>().ok()?, path)))
            .filter(|(_, path)| !path.is_empty() && path.trim() == *path);
        let Some((count, path)) = entry else {
            problems.push(format!(
                "allowlist line {number}: {line:?} is not `<count> <path>`."
            ));
            continue;
        };
        if entries.insert(path, count).is_some() {
            problems.push(format!(
                "allowlist line {number}: {path} is listed twice. Remove one entry."
            ));
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(files: &[(&str, usize)], allowlist: &str) -> Vec<String> {
        let counts = files
            .iter()
            .map(|&(path, count)| (path.to_owned(), count))
            .collect();
        problems(&counts, allowlist)
    }

    #[test]
    fn an_unlisted_file_may_reach_the_limit() {
        assert_eq!(check(&[("crates/a.rs", 1000)], ""), [""; 0]);
    }

    #[test]
    fn an_unlisted_file_over_the_limit_fails() {
        assert_eq!(
            check(&[("crates/a.rs", 1001)], ""),
            ["crates/a.rs: 1001 lines, limit 1000. Split the file."]
        );
    }

    #[test]
    fn a_listed_file_at_its_entry_passes() {
        let allowlist = "# comment\n\n1200 crates/a.rs\n";
        assert_eq!(check(&[("crates/a.rs", 1200)], allowlist), [""; 0]);
    }

    #[test]
    fn a_listed_file_that_grew_fails() {
        let found = check(&[("crates/a.rs", 1201)], "1200 crates/a.rs\n");
        assert_eq!(
            found,
            [
                "crates/a.rs: 1201 lines, limit 1200. A listed file may only shrink. \
              Split the file."
            ]
        );
    }

    #[test]
    fn a_listed_file_that_shrank_needs_a_lower_entry() {
        let found = check(&[("crates/a.rs", 1100)], "1200 crates/a.rs\n");
        assert_eq!(
            found,
            ["crates/a.rs: 1100 lines, limit 1200. The file shrank. Lower the entry to 1100."]
        );
    }

    #[test]
    fn a_listed_file_now_within_the_limit_leaves_the_list() {
        let found = check(&[("crates/a.rs", 1000)], "1200 crates/a.rs\n");
        assert_eq!(
            found,
            ["crates/a.rs: 1000 lines, within the limit of 1000. Remove the entry."]
        );
    }

    #[test]
    fn a_listed_file_that_is_gone_leaves_the_list() {
        let found = check(&[], "1200 crates/a.rs\n");
        assert_eq!(
            found,
            ["crates/a.rs: 0 lines, the file is gone (entry 1200, limit 1000). Remove the entry."]
        );
    }

    #[test]
    fn a_malformed_line_fails_with_its_number() {
        let found = check(&[], "# comment\ncrates/a.rs 1200\n");
        assert_eq!(
            found,
            ["allowlist line 2: \"crates/a.rs 1200\" is not `<count> <path>`."]
        );
    }

    #[test]
    fn a_duplicate_entry_fails_with_its_number() {
        let allowlist = "1200 crates/a.rs\n1200 crates/a.rs\n";
        let found = check(&[("crates/a.rs", 1200)], allowlist);
        assert_eq!(
            found,
            ["allowlist line 2: crates/a.rs is listed twice. Remove one entry."]
        );
    }

    #[test]
    fn every_problem_is_reported() {
        let found = check(&[("crates/a.rs", 1001), ("crates/b.rs", 1002)], "bad\n");
        assert_eq!(found.len(), 3);
    }

    #[test]
    fn lines_are_newline_bytes() {
        assert_eq!(line_count(b""), 0);
        assert_eq!(line_count(b"a"), 0);
        assert_eq!(line_count(b"a\n"), 1);
        assert_eq!(line_count(b"a\r\nb\n\nc"), 3);
    }
}
