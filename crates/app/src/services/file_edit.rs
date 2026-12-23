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
        return Err("old_string was not found; no changes were made".into());
    };

    let mut updated = String::with_capacity(original.len() + new.len());
    updated.push_str(&original[..start]);
    updated.push_str(new);
    updated.push_str(&original[start + old.len()..]);
    Ok(updated)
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
    for line in &old_lines[prefix..old_end] {
        preview.push('-');
        preview.push_str(line.trim_end_matches('\n').trim_end_matches('\r'));
        preview.push('\n');
    }
    for line in &new_lines[prefix..new_end] {
        preview.push('+');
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

#[cfg(test)]
mod tests {
    use super::*;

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
