//! Patterns users write in their settings for tool names and commands.

/// Whether `text` fits `pattern`, where `*` stands for anything.
pub fn wildcard(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let Some(mut rest) = text.strip_prefix(parts.next().unwrap_or_default()) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return rest.is_empty();
    };
    for part in parts {
        let Some(at) = rest.find(part) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    rest.ends_with(last)
}

/// Whether a hook's matcher, such as `Edit|Write`, covers a tool.
pub fn covers_tool(matcher: &str, tool: &str) -> bool {
    let matcher = matcher.trim();
    matcher.is_empty() || matcher.split('|').any(|name| wildcard(name.trim(), tool))
}

/// Whether a plain command fits a pattern: `git push` covers `git push origin`
/// but not `git pushx`; `* --force` covers any forced command.
pub fn covers_command(pattern: &str, command: &str) -> bool {
    let tidy = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let (pattern, command) = (tidy(pattern), tidy(command));
    if pattern.is_empty() {
        return false;
    }
    if pattern.contains('*') {
        // `git push *` means the bare command too.
        return wildcard(&pattern, &command) || pattern.strip_suffix(" *") == Some(&command);
    }
    command
        .strip_prefix(pattern.as_str())
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

/// Whether any command inside a shell line fits a pattern. It catches what is
/// written plainly; it cannot see through scripts, variables or encoding.
pub fn line_contains(pattern: &str, line: &str) -> bool {
    let parts = line.split(['\n', ';', '&', '|', '(', ')', '`', '{', '}']);
    parts.into_iter().any(|part| {
        let mut words: Vec<&str> = part.split_whitespace().collect();
        // Settings before a command, and commands that only start another.
        while words.first().is_some_and(|word| {
            word.contains('=')
                || [
                    "$", "env", "command", "exec", "nohup", "time", "then", "do", "else", "!",
                ]
                .contains(word)
        }) {
            words.remove(0);
        }
        covers_command(pattern, &words.join(" "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_match_whole_text() {
        for (pattern, text, fits) in [
            ("abc", "abc", true),
            ("abc", "abcd", false),
            ("a*", "abc", true),
            ("*c", "abc", true),
            ("a*b*c", "a-b-b-c", true),
            ("a*a", "a", false),
            ("*", "", true),
            ("a*x*c", "abc", false),
        ] {
            assert_eq!(wildcard(pattern, text), fits, "{pattern} {text}");
        }
        assert!(covers_tool("", "Bash"));
        assert!(covers_tool("Edit | Write", "Write"));
        assert!(covers_tool("mcp__github__*", "mcp__github__open"));
        assert!(!covers_tool("Edit", "EditMore"));
    }

    #[test]
    fn command_patterns_stop_at_words() {
        assert!(covers_command("git push", "git  push origin"));
        assert!(covers_command("git push *", "git push"));
        assert!(covers_command("* --force", "git push --force"));
        assert!(!covers_command("ls", "lsof -i"));
        assert!(!covers_command("", "ls"));
        for line in [
            "cd x && git push",
            "A=1 git push -f",
            "echo $(git push)",
            "if true; then git push; fi",
        ] {
            assert!(line_contains("git push", line), "{line}");
        }
        assert!(!line_contains("git push", "echo git push"));
    }
}
