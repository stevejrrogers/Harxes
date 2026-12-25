const CONTEXT_LINES: usize = 3;
const MAX_PREVIEW_CHARS: usize = 12_000;

pub fn apply_exact_patch(original: &str, old: &str, new: &str) -> Result<String, String> {
    if old.is_empty() {
        return Err("old_string must not be empty".into());
    }

    let mut search_from = 0;
    let mut first = None;
    while let Some(relative) = original[search_from..].find(old) {
        let start = search_from + relative;
        if first.is_some() {
            return Err("old_string matched more than once; make the patch more specific".into());
        }
        first = Some(start);
        let next_character_bytes = original[start..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
        search_from = start + next_character_bytes;
    }
    let Some(start) = first else {
        let mut error = "old_string was not found; no changes were made".to_string();
        if let Some(close) = closest_lines(original, old) {
            error.push_str(&format!(". The closest text in the file is:\n{close}"));
        }
        return Err(error);
    };

    let mut updated = String::with_capacity(original.len() + new.len());
    updated.push_str(&original[..start]);
    updated.push_str(new);
    updated.push_str(&original[start + old.len()..]);
    Ok(updated)
}

/// The part of `content` most like the first line of `wanted`, with line
/// numbers, so a missed edit can be corrected without reading the file again.
fn closest_lines(content: &str, wanted: &str) -> Option<String> {
    let pairs = |text: &str| -> std::collections::HashSet<(char, char)> {
        text.chars().zip(text.chars().skip(1)).collect()
    };
    let first = wanted
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let target = pairs(first);
    if target.len() < 3 {
        return None;
    }
    let lines: Vec<&str> = content.lines().collect();
    let score = |line: &str| {
        let line = pairs(line.trim());
        let shared = target.intersection(&line).count();
        shared * 100 / target.len().max(line.len())
    };
    let (best, likeness) = lines
        .iter()
        .enumerate()
        .map(|(index, line)| (index, score(line)))
        // The first of several equally close lines.
        .max_by_key(|(index, score)| (*score, std::cmp::Reverse(*index)))?;
    if likeness < 40 {
        return None;
    }
    let height = wanted.lines().count().clamp(1, 20);
    let start = best.saturating_sub(2);
    let end = (best + height + 2).min(lines.len());
    let numbered = (start..end).map(|index| {
        let line: String = lines[index].chars().take(300).collect();
        format!("{}: {line}", index + 1)
    });
    Some(numbered.collect::<Vec<_>>().join("\n"))
}

/// What to tell the model when the user changed its proposal.
pub fn revision_note(path: &str, proposed: &str, written: &str) -> String {
    let changes = unified_preview(path, Some(proposed), written);
    format!("\nThe user changed your proposal before accepting it. Keep their version. From yours to theirs:\n{changes}")
}

pub fn unified_preview(path: &str, original: Option<&str>, updated: &str) -> String {
    let old_text = original.unwrap_or_default();
    if original.is_some() && old_text == updated {
        return format!("No changes for {path}.");
    }

    let old_lines: Vec<&str> = old_text.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = updated.split_inclusive('\n').collect();
    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }

    let mut suffix = 0;
    while suffix < old_lines.len().saturating_sub(prefix)
        && suffix < new_lines.len().saturating_sub(prefix)
        && old_lines[old_lines.len() - suffix - 1] == new_lines[new_lines.len() - suffix - 1]
    {
        suffix += 1;
    }

    let old_end = old_lines.len() - suffix;
    let new_end = new_lines.len() - suffix;
    let context_start = prefix.saturating_sub(CONTEXT_LINES);
    let old_context_end = (old_end + CONTEXT_LINES).min(old_lines.len());
    let new_context_end = (new_end + CONTEXT_LINES).min(new_lines.len());

    let old_count = old_context_end - context_start;
    let new_count = new_context_end - context_start;
    let old_start_line = if old_count == 0 { 0 } else { context_start + 1 };
    let new_start_line = if new_count == 0 { 0 } else { context_start + 1 };
    let mut preview = String::new();
    preview.push_str(&format!(
        "--- {}\n+++ b/{path}\n@@ -{old_start_line},{old_count} +{new_start_line},{new_count} @@\n",
        original
            .map(|_| format!("a/{path}"))
            .unwrap_or_else(|| "/dev/null".into())
    ));

    for line in &old_lines[context_start..prefix] {
        preview.push(' ');
        preview.push_str(line.trim_end_matches('\n').trim_end_matches('\r'));
        preview.push('\n');
    }
    for (sign, line) in line_diff(&old_lines[prefix..old_end], &new_lines[prefix..new_end]) {
        preview.push(sign);
        preview.push_str(line.trim_end_matches('\n').trim_end_matches('\r'));
        preview.push('\n');
    }
    for line in &old_lines[old_end..old_context_end] {
        preview.push(' ');
        preview.push_str(line.trim_end_matches('\n').trim_end_matches('\r'));
        preview.push('\n');
    }

    let mut clipped = preview.chars().take(MAX_PREVIEW_CHARS).collect::<String>();
    if preview.chars().count() > MAX_PREVIEW_CHARS {
        clipped.push_str("\n... diff preview truncated ...");
    }
    clipped
}

/// Line-by-line difference: `-` removed, `+` added, a space for kept lines.
pub fn line_diff<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(char, &'a str)> {
    // The table below grows with old times new; past this, show the change as
    // one block instead of stalling the caller.
    const MAX_CELLS: usize = 1_000_000;
    let whole = |sign: char, lines: &[&'a str]| -> Vec<(char, &'a str)> {
        lines.iter().map(|line| (sign, *line)).collect()
    };
    if old.len().saturating_mul(new.len()) > MAX_CELLS {
        return [whole('-', old), whole('+', new)].concat();
    }
    // common[i][j]: longest common run of lines in old[i..] and new[j..].
    let width = new.len() + 1;
    let mut common = vec![0u32; (old.len() + 1) * width];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            common[i * width + j] = if old[i] == new[j] {
                common[(i + 1) * width + j + 1] + 1
            } else {
                common[(i + 1) * width + j].max(common[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            out.push((' ', old[i]));
            i += 1;
            j += 1;
        } else if common[(i + 1) * width + j] >= common[i * width + j + 1] {
            out.push(('-', old[i]));
            i += 1;
        } else {
            out.push(('+', new[j]));
            j += 1;
        }
    }
    out.extend(whole('-', &old[i..]));
    out.extend(whole('+', &new[j..]));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missed_edit_points_at_the_closest_lines() {
        let file = "fn main() {\n    let total = compute();\n    print(total);\n}\n";
        let error = super::apply_exact_patch(file, "let total = compute_all();", "x").unwrap_err();
        assert!(error.contains("2:     let total = compute();"), "{error}");
        let error = super::apply_exact_patch(file, "zzzz qqqq wwww", "x").unwrap_err();
        assert!(!error.contains("closest"), "{error}");
    }

    #[test]
    fn only_changed_lines_are_marked() {
        let diff = line_diff(&["a", "b", "c", "d"], &["a", "x", "c", "d", "e"]);
        let expected = [
            (' ', "a"),
            ('-', "b"),
            ('+', "x"),
            (' ', "c"),
            (' ', "d"),
            ('+', "e"),
        ];
        assert_eq!(diff, expected);
        let preview = unified_preview("f", Some("1\n2\n3\n4\n"), "0\n2\n3\n5\n");
        assert!(
            preview.ends_with("@@ -1,4 +1,4 @@\n-1\n+0\n 2\n 3\n-4\n+5\n"),
            "{preview}"
        );
    }

    #[test]
    fn applies_only_unique_nonempty_patches() {
        assert_eq!(
            apply_exact_patch("before\nold\nafter\n", "old\n", "new\n").unwrap(),
            "before\nnew\nafter\n"
        );
        assert!(apply_exact_patch("text", "", "replacement").is_err());
        assert!(apply_exact_patch("text", "missing", "replacement").is_err());
        assert!(apply_exact_patch("same same", "same", "new").is_err());
        assert!(apply_exact_patch("aaa", "aa", "new").is_err());
    }

    #[test]
    fn preview_shows_changed_lines_and_context() {
        let preview = unified_preview(
            "src/main.rs",
            Some("fn main() {\n    old();\n}\n"),
            "fn main() {\n    new();\n}\n",
        );

        assert!(preview.contains("--- a/src/main.rs"));
        assert!(preview.contains("+++ b/src/main.rs"));
        assert!(preview.contains("-    old();"));
        assert!(preview.contains("+    new();"));
    }

    #[test]
    fn preview_identifies_new_files() {
        let preview = unified_preview("new.txt", None, "hello\n");
        assert!(preview.contains("--- /dev/null"));
        assert!(preview.contains("+hello"));
    }
}
