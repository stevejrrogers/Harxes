//! Session workflow shared by the terminal and desktop front ends: prompts,
//! `@file` mentions, slash commands, checklists, change review and export.

use std::path::Path;
use std::process::Command;

use harxes_core_domain::domain::services::tool_protocol::{parse_todo, TodoItem};
use harxes_core_domain::domain::value_objects::{Message, Role};
use harxes_core_domain::ports::SessionRecord;

const SUMMARY_PREFIX: &str = "Summary of the conversation so far:\n";
const ATTACHMENT_MARK: &str = "\n\n[attached ";

pub const COMPACT_PROMPT: &str = "Summarize this conversation so another agent can continue it with no other context. Keep the user's goal and constraints, decisions made, files read or changed and why, commands run with their results, and what is left to do. Return only the summary.";

/// System prompt for a turn. `context` is the project guide, memory and skills.
pub fn system_prompt(workspace: Option<&Path>, context: &str, mode_instructions: &str) -> String {
    let mut prompt = match workspace {
        Some(workspace) => format!(
            "You are Harxes, a coding agent working in the user's project at {}.\n\
             Platform: {}.\n\n\
             # How to work\n\
             - Know the relevant code before changing it, and follow the conventions already there. Files given in the message count as read.\n\
             - Do what was asked, no more. Do not add features, refactor or leave comments nobody asked for.\n\
             - Work until the request is finished. Ask only when you cannot go on without the user's decision.\n\
             - After changing code, check it with the project's own build or tests, and fix what you broke.\n\
             - Every reply with tool calls costs the user several seconds, so put all calls you can foresee in one reply. They run in the order you give them, so a reply can hold every edit of a change. Give the last edit the command that checks the change, as `then`. Read all the files you need in one reply too.\n\
             - One check that covers the change is enough. Do not repeat it, or look at a file again that you just wrote.\n\
             - Use the edit tool for changes to existing files. Use paths relative to the project.\n\
             - The user approves edits and commands in the app, so do not ask for permission in text. If something is denied, do not retry it; adjust or ask what they want.\n\
             - Never commit, push or delete work unless the user asked for it.\n\n\
             # How to reply\n\
             - Reply in the user's language. Lead with the result, and keep it short.\n\
             - Say plainly what failed or was not checked. Never claim a test passed without running it.\n\
             - Refer to code as `path:line`. Use Markdown, with a language on every code block.",
            workspace.display(),
            std::env::consts::OS,
        ),
        None => "You are Harxes, a helpful assistant. Reply in the user's language, lead with the answer, and keep it as short as the question allows. Use Markdown. You have no tools in this chat, so do not claim to have run anything.".to_string(),
    };
    prompt.push_str(mode_instructions);
    if !context.trim().is_empty() {
        prompt.push_str("\n\nThe project's AGENTS.md and CLAUDE.md, if it has them, are part of what follows, so do not read them again.\n\n");
        prompt.push_str(context.trim());
    }
    prompt
}

/// Replace the system prompt, keeping a compaction summary if there is one.
pub fn set_system_prompt(transcript: &mut Vec<Message>, prompt: String) {
    transcript.retain(|m| m.role != Role::System || m.content.starts_with(SUMMARY_PREFIX));
    transcript.insert(0, Message::new(Role::System, prompt));
}

/// The transcript that replaces a compacted conversation.
pub fn compacted(summary: &str) -> Vec<Message> {
    vec![Message::new(
        Role::System,
        format!("{SUMMARY_PREFIX}{summary}"),
    )]
}

/// The summary a compacted transcript starts from.
pub fn summary(transcript: &[Message]) -> Option<&str> {
    transcript
        .iter()
        .filter(|m| m.role == Role::System)
        .find_map(|m| m.content.strip_prefix(SUMMARY_PREFIX))
}

/// Text attached below a message for the model.
pub fn attachment(label: &str, text: &str) -> String {
    format!("{ATTACHMENT_MARK}{label}]\n```\n{text}\n```")
}

/// What the user typed, without the file contents attached for the model.
pub fn typed_text(content: &str) -> &str {
    content
        .split_once(ATTACHMENT_MARK)
        .map_or(content, |(typed, _)| typed)
}

/// Drop the last user message and everything after it; returns what was typed.
pub fn undo_turn(transcript: &mut Vec<Message>) -> Option<String> {
    let index = transcript.iter().rposition(|m| m.role == Role::User)?;
    let typed = typed_text(&transcript[index].content).to_string();
    transcript.truncate(index);
    Some(typed)
}

/// The checklist of the current turn, from the agent's last `Todo` call.
pub fn current_todo<'a>(messages: impl DoubleEndedIterator<Item = &'a Message>) -> Vec<TodoItem> {
    messages
        .rev()
        .take_while(|m| m.role != Role::User)
        .flat_map(|m| m.tool_calls.iter().rev())
        .filter(|call| call.name == "Todo")
        .find_map(|call| parse_todo(&call.arguments))
        .unwrap_or_default()
}

/// The text that stands for an attached image in a message.
pub fn image_marker(number: usize) -> String {
    format!("[Image {number}]")
}

/// Numbers of the images a message mentions, in order, each once.
pub fn image_numbers(text: &str) -> Vec<usize> {
    let mut numbers = Vec::new();
    for part in text.split("[Image ").skip(1) {
        let number = part.split_once(']').and_then(|(n, _)| n.parse().ok());
        if let Some(number) = number.filter(|number| !numbers.contains(number)) {
            numbers.push(number);
        }
    }
    numbers
}

/// The path when `text` is just the path of an existing image, as terminals
/// paste a file dropped on them: quoted, or with escaped spaces.
pub fn pasted_image_path(text: &str) -> Option<std::path::PathBuf> {
    let text = text.trim();
    if text.contains('\n')
        || !harxes_app::services::listing::is_image(text.trim_matches(['\'', '"']))
    {
        return None;
    }
    let quoted = ['\'', '"']
        .iter()
        .find_map(|mark| text.strip_prefix(*mark)?.strip_suffix(*mark));
    let path = match quoted {
        Some(path) => path.to_string(),
        None if cfg!(windows) => text.to_string(),
        None => {
            let mut path = String::new();
            let mut letters = text.chars();
            while let Some(letter) = letters.next() {
                match letter {
                    '\\' => path.extend(letters.next()),
                    letter => path.push(letter),
                }
            }
            path
        }
    };
    let path = std::path::PathBuf::from(path);
    (path.is_absolute() && path.is_file()).then_some(path)
}

/// Images named as `@path` in a prompt.
pub fn image_mentions(root: &Path, prompt: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for token in prompt.split_whitespace() {
        let Some(path) = token.strip_prefix('@') else {
            continue;
        };
        let path = path.trim_end_matches([',', ';', ')', ']', '.', '?', '!', ':']);
        let target = root.join(path);
        if harxes_app::services::listing::is_image(path)
            && target.is_file()
            && !found.contains(&target)
        {
            found.push(target);
        }
    }
    found
}

/// Attach the files and folders named as `@path` below the prompt.
pub fn expand_file_mentions(root: &Path, prompt: &str) -> (String, Vec<String>) {
    const MAX_CHARS: usize = 20_000;
    const MAX_LISTED: usize = 200;
    let mut attached: Vec<String> = Vec::new();
    let mut out = prompt.to_string();
    for token in prompt.split_whitespace() {
        let Some(path) = token.strip_prefix('@') else {
            continue;
        };
        let path = path.trim_end_matches([',', ';', ')', ']', '.', '?', '!', ':']);
        if path.is_empty() || attached.iter().any(|seen| seen == path) {
            continue;
        }
        let target = root.join(path);
        if target.is_dir() {
            let mut names = walk(&target, MAX_LISTED);
            names.sort();
            out.push_str(&format!(
                "{ATTACHMENT_MARK}directory listing: {path}, {} files{}]\n```\n{}\n```",
                names.len(),
                if names.len() >= MAX_LISTED {
                    ", capped"
                } else {
                    ""
                },
                names.join("\n")
            ));
        } else if let Ok(content) = std::fs::read_to_string(&target) {
            let clipped: String = content.chars().take(MAX_CHARS).collect();
            let note = if clipped.len() < content.len() {
                "\n... (file truncated)"
            } else {
                ""
            };
            out.push_str(&format!(
                "{ATTACHMENT_MARK}file: {path}]\n```\n{clipped}{note}\n```"
            ));
        } else {
            continue;
        }
        attached.push(path.to_string());
    }
    (out, attached)
}

fn walk(root: &Path, limit: usize) -> Vec<String> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            let path = entry.path();
            // `file_type` does not follow links, so a link cycle cannot loop.
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                stack.push(path);
            } else if let Ok(relative) = path.strip_prefix(root) {
                files.push(relative.display().to_string());
                if files.len() >= limit {
                    return files;
                }
            }
        }
    }
    files
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.quotepath=off"])
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Files offered by the `@` picker, respecting .gitignore when possible.
pub fn workspace_files(root: &Path) -> Vec<String> {
    let tracked: Vec<String> = git(
        root,
        &["ls-files", "--cached", "--others", "--exclude-standard"],
    )
    .map(|out| out.lines().take(20_000).map(str::to_string).collect())
    .unwrap_or_default();
    if tracked.is_empty() {
        walk(root, 5_000)
    } else {
        tracked
    }
}

/// All files with their text, when that is less than it takes to ask for them.
/// None as soon as one is not plainly text that may be shown.
fn whole_project(root: &Path, files: &[&String]) -> Option<String> {
    const MOST_FILES: usize = 12;
    const MOST_BYTES: u64 = 8_000;
    if files.len() > MOST_FILES {
        return None;
    }
    let mut all = String::from(
        "These are all files with their full text, read just now. Do not read them again.\n",
    );
    let mut size = 0;
    for file in files {
        const PRIVATE: [&str; 5] = ["secret", "credential", "password", "token", "key"];
        let name = file.to_lowercase();
        let hidden = name.split('/').any(|part| part.starts_with('.'));
        if hidden || PRIVATE.iter().any(|word| name.contains(word)) {
            all.push_str(&format!("\n== {file} (not shown)\n"));
            continue;
        }
        let path = root.join(file);
        // A link could lead out of the project.
        let about = std::fs::symlink_metadata(&path).ok()?;
        size += about.len();
        if !about.is_file() || size > MOST_BYTES {
            return None;
        }
        let text = std::fs::read_to_string(&path).ok()?;
        all.push_str(&format!("\n== {file}\n{text}"));
    }
    Some(all)
}

/// What the project holds, for the first message, so that the model need not
/// start by looking around: its files, or its folders when there are many.
pub fn project_outline(root: &Path) -> Option<String> {
    const MOST: usize = 150;
    let files = workspace_files(root);
    let own = |file: &&String| !file.starts_with(".harxes/");
    let files: Vec<&String> = files.iter().filter(own).collect();
    if files.is_empty() {
        return None;
    }
    if let Some(all) = whole_project(root, &files) {
        return Some(all);
    }
    if files.len() <= MOST {
        let names: Vec<&str> = files.iter().map(|file| file.as_str()).collect();
        return Some(names.join("\n"));
    }
    let mut folders = std::collections::BTreeMap::<&str, usize>::new();
    for file in &files {
        *folders
            .entry(file.split_inclusive('/').next().unwrap_or(file))
            .or_default() += 1;
    }
    let line = |(name, count): (&str, usize)| match name.ends_with('/') {
        true => format!("{name} ({count} files)"),
        false => name.to_string(),
    };
    Some(
        folders
            .into_iter()
            .take(MOST)
            .map(line)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// Best matches for `needle`: file name, then path, then the letters in order in the name.
pub fn match_files(files: &[String], needle: &str, limit: usize) -> Vec<String> {
    let needle = needle.to_lowercase();
    let mut ranked: Vec<(u8, usize, &String)> = files
        .iter()
        .filter_map(|file| {
            let path = file.to_lowercase();
            let name = path.rsplit('/').next().unwrap_or(&path);
            let rank = if name.starts_with(&needle) {
                0
            } else if name.contains(&needle) {
                1
            } else if path.contains(&needle) {
                2
            } else {
                let mut letters = name.chars();
                if !needle.chars().all(|c| letters.any(|l| l == c)) {
                    return None;
                }
                3
            };
            Some((rank, file.len(), file))
        })
        .collect();
    ranked.sort();
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, _, file)| file.clone())
        .collect()
}

/// The `@token` being typed at the end of the input, without the `@`.
pub fn mention_token(input: &str) -> Option<&str> {
    input
        .rsplit(char::is_whitespace)
        .next()
        .and_then(|tail| tail.strip_prefix('@'))
        .filter(|rest| !rest.contains('@'))
}

/// User-defined commands as (name, prompt): `commands/*.md` in the project's
/// `.harxes` and `.claude`, then in the user's, then those of plugins. The
/// first wins on a name clash.
pub fn custom_commands(root: Option<&Path>, config_dir: &Path) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let plain = harxes_infra_fs::plugins::plain();
    let users = std::env::var_os("HOME").map(|home| Path::new(&home).join(".claude"));
    let dirs = root
        .into_iter()
        .flat_map(|root| [root.join(".harxes"), root.join(".claude")])
        .chain(
            [config_dir.to_path_buf()]
                .into_iter()
                .chain(users)
                .filter(|_| !plain),
        );
    for dir in dirs {
        let mut paths: Vec<_> = std::fs::read_dir(dir.join("commands"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
            .collect();
        paths.sort();
        for path in paths {
            let Some(name) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            if out.iter().any(|(seen, _)| seen == name) {
                continue;
            }
            if let Ok(body) = std::fs::read_to_string(&path) {
                out.push((name.to_string(), without_front_matter(&body)));
            }
        }
    }
    for plugin in harxes_infra_fs::plugins::active(config_dir) {
        for text in plugin.commands().into_iter().chain(plugin.skills()) {
            // A plugin may offer one thing as a command and as a skill.
            if out.iter().any(|(seen, _)| *seen == text.name) {
                continue;
            }
            if let Ok(body) = std::fs::read_to_string(&text.file) {
                out.push((text.name, plugin.fill(&without_front_matter(&body))));
            }
        }
    }
    out
}

/// Settings at the top of a command are not part of the prompt.
fn without_front_matter(body: &str) -> String {
    let rest = body
        .strip_prefix("---\n")
        .and_then(|body| body.split_once("\n---\n"));
    rest.map_or(body, |(_, rest)| rest).trim().to_string()
}

/// The prompt behind `/name arguments`, when `name` is a custom command.
pub fn expand_command(input: &str, commands: &[(String, String)]) -> Option<String> {
    let rest = input.strip_prefix('/')?;
    let (name, arguments) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let (_, body) = commands.iter().find(|(known, _)| known == name)?;
    let arguments = arguments.trim();
    if body.contains("$ARGUMENTS") || arguments.is_empty() {
        return Some(body.replace("$ARGUMENTS", arguments));
    }
    Some(format!("{body}\n\nArguments: {arguments}"))
}

/// One changed file in the working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    /// Hunks only; the file headers are dropped because `path` names the file.
    pub diff: String,
}

/// Uncommitted changes, new files included. None outside a git repository.
pub fn git_changes(root: &Path) -> Option<Vec<FileChange>> {
    const MAX_NEW_FILE: u64 = 200_000;
    git(root, &["rev-parse", "--is-inside-work-tree"])?;
    // A repository without commits has no HEAD; its staged files still count.
    let diff = git(root, &["diff", "--no-ext-diff", "--relative", "HEAD"])
        .or_else(|| git(root, &["diff", "--no-ext-diff", "--relative", "--cached"]))
        .unwrap_or_default();
    let mut changes = parse_diff(&diff);
    let new_files = git(root, &["ls-files", "--others", "--exclude-standard"]).unwrap_or_default();
    for path in new_files.lines().take(200) {
        let full = root.join(path);
        let small = std::fs::metadata(&full).is_ok_and(|meta| meta.len() <= MAX_NEW_FILE);
        let text = if small {
            std::fs::read_to_string(&full).unwrap_or_default()
        } else {
            String::new()
        };
        changes.push(FileChange {
            path: path.to_string(),
            added: text.lines().count(),
            removed: 0,
            diff: text.lines().map(|line| format!("+{line}\n")).collect(),
        });
    }
    Some(changes)
}

fn parse_diff(diff: &str) -> Vec<FileChange> {
    let mut changes: Vec<FileChange> = Vec::new();
    let mut in_hunk = false;
    for line in diff.lines() {
        if let Some(header) = line.strip_prefix("diff --git ") {
            in_hunk = false;
            changes.push(FileChange {
                path: header
                    .rsplit_once(" b/")
                    .map_or(header, |(_, path)| path)
                    .to_string(),
                added: 0,
                removed: 0,
                diff: String::new(),
            });
            continue;
        }
        let Some(change) = changes.last_mut() else {
            continue;
        };
        in_hunk |= line.starts_with("@@");
        if !in_hunk {
            continue;
        }
        change.added += usize::from(line.starts_with('+'));
        change.removed += usize::from(line.starts_with('-'));
        change.diff.push_str(line);
        change.diff.push('\n');
    }
    changes
}

/// A chat's own title, or one taken from its first message.
pub fn session_title(record: &SessionRecord) -> String {
    record.title.clone().unwrap_or_else(|| {
        record
            .transcript
            .iter()
            .find(|m| m.role == Role::User)
            .map(|m| title_from_message(typed_text(&m.content)))
            .unwrap_or_else(|| "New chat".into())
    })
}

pub fn title_from_message(message: &str) -> String {
    const LONGEST: usize = 48;
    // An image says nothing in a title, unless there is nothing else.
    let mut words = message.to_string();
    for number in image_numbers(message) {
        words = words.replace(&image_marker(number), "");
    }
    let message = if words.trim().is_empty() {
        message
    } else {
        &words
    };
    let line = message.lines().find(|line| !line.trim().is_empty());
    let line = line.unwrap_or_default().trim_start_matches(['#', '>', ' ']);
    let text = line.replace('`', "");
    let mut title = String::new();
    let mut length = 0;
    for word in text.split_whitespace() {
        let count = word.chars().count();
        if length > 0 && length + 1 + count > LONGEST {
            let kept = title.trim_end_matches([',', ';', ':', '-']).len();
            title.truncate(kept);
            title.push('…');
            break;
        }
        if length > 0 {
            title.push(' ');
            length += 1;
        }
        // Only a single endless word, such as a link, is cut inside.
        title.extend(word.chars().take(LONGEST));
        length += count.min(LONGEST);
        // One sentence says what the chat is about.
        if word.ends_with(['.', '?', '!']) && length >= 12 {
            break;
        }
    }
    let title = title.trim_end_matches('.');
    let mut chars = title.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "New chat".into(),
    }
}

/// The conversation as Markdown, for export.
pub fn export_markdown(title: &str, model: &str, transcript: &[Message]) -> String {
    let mut out = format!("# {title}\n\nModel: {model}\n");
    for message in transcript {
        match message.role {
            Role::System => continue,
            Role::User => out.push_str(&format!("\n## User\n\n{}\n", message.content)),
            Role::Assistant if !message.content.trim().is_empty() => {
                out.push_str(&format!("\n## Assistant\n\n{}\n", message.content));
            }
            Role::Assistant => {}
            Role::Tool => out.push_str(&format!("\n````text\n{}\n````\n", message.content)),
        }
        for call in &message.tool_calls {
            out.push_str(&format!(
                "\n**{}**\n\n````json\n{}\n````\n",
                call.name, call.arguments
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use harxes_core_domain::domain::services::tool_protocol::TodoStatus;
    use harxes_core_domain::domain::value_objects::ToolCall;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hx-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn images_are_found_in_text() {
        assert_eq!(
            image_numbers("[Image 2] and [Image 1], [Image 2] [Image x]"),
            [2, 1]
        );
        assert_eq!(title_from_message("[Image 1] what broke?"), "What broke?");
        assert_eq!(title_from_message("[Image 1]"), "[Image 1]");

        let dir = temp_dir("images");
        let file = dir.join("my shot.png");
        std::fs::write(&file, "x").unwrap();
        let path = file.display().to_string();
        for pasted in [
            format!("{} ", path.replace(' ', "\\ ")),
            format!("'{path}'"),
        ] {
            assert_eq!(pasted_image_path(&pasted).as_ref(), Some(&file), "{pasted}");
        }
        assert_eq!(pasted_image_path("see /tmp/none.png"), None);
        std::fs::write(dir.join("a.png"), "x").unwrap();
        assert_eq!(
            image_mentions(&dir, "look at @a.png, @a.png and @b.png"),
            [dir.join("a.png")]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mentions_attach_files_and_stay_out_of_the_typed_text() {
        let dir = temp_dir("mention");
        std::fs::write(dir.join("a.txt"), "body").unwrap();
        let (prompt, attached) = expand_file_mentions(&dir, "read @a.txt, and @missing");
        assert_eq!(attached, ["a.txt"]);
        assert!(prompt.contains("body"));
        assert_eq!(typed_text(&prompt), "read @a.txt, and @missing");
        assert_eq!(mention_token("see @src/ma"), Some("src/ma"));
        assert_eq!(mention_token("mail a@b.c"), None);
    }

    #[test]
    fn file_matches_prefer_the_file_name() {
        let files: Vec<String> = ["src/domain/x.rs", "src/main.rs", "docs/readme.md"]
            .map(String::from)
            .to_vec();
        assert_eq!(match_files(&files, "main", 5)[0], "src/main.rs");
        assert_eq!(match_files(&files, "rdm", 5), ["docs/readme.md"]);
        assert!(match_files(&files, "zzz", 5).is_empty());
    }

    #[test]
    fn a_new_system_prompt_keeps_the_summary() {
        let mut transcript = compacted("we chose X");
        set_system_prompt(&mut transcript, "one".into());
        set_system_prompt(&mut transcript, "two".into());
        assert_eq!(transcript.len(), 2);
        assert_eq!(transcript[0].content, "two");
        assert_eq!(summary(&transcript), Some("we chose X"));
    }

    #[test]
    fn undo_returns_what_was_typed() {
        let mut transcript = vec![
            Message::new(Role::User, "one"),
            Message::new(Role::Assistant, "1"),
            Message::new(Role::User, "two\n\n[attached file: x]\n```\n```"),
            Message::new(Role::Assistant, "2"),
        ];
        assert_eq!(undo_turn(&mut transcript).as_deref(), Some("two"));
        assert_eq!(transcript.len(), 2);
    }

    #[test]
    fn checklist_belongs_to_the_current_turn() {
        let todo = Message::assistant_with_tools(vec![ToolCall {
            id: "1".into(),
            name: "Todo".into(),
            arguments: r#"{"items":[{"text":"a","status":"completed"}]}"#.into(),
        }]);
        let mut messages = vec![Message::new(Role::User, "go"), todo];
        assert_eq!(
            current_todo(messages.iter())[0].status,
            TodoStatus::Completed
        );
        messages.push(Message::new(Role::User, "next"));
        assert!(current_todo(messages.iter()).is_empty());
    }

    #[test]
    fn diffs_are_split_per_file_and_counted() {
        let changes = parse_diff(
            "diff --git a/x b/x\nindex 1..2\n--- a/x\n+++ b/x\n@@ -1 +1,2 @@\n--- old\n+new\n+more\ndiff --git a/y z b/y z\n--- a/y z\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n",
        );
        assert_eq!(changes.len(), 2);
        assert_eq!((changes[0].added, changes[0].removed), (2, 1));
        assert_eq!(changes[1].path, "y z");
        assert_eq!((changes[1].added, changes[1].removed), (0, 1));
    }

    #[test]
    fn changes_include_new_files_before_the_first_commit() {
        let dir = temp_dir("changes");
        assert!(git_changes(&dir).is_none());
        git(&dir, &["init", "-q"]).unwrap();
        std::fs::write(dir.join("new.txt"), "a\nb\n").unwrap();
        let changes = git_changes(&dir).unwrap();
        assert_eq!((changes[0].path.as_str(), changes[0].added), ("new.txt", 2));
    }

    #[test]
    fn custom_commands_fill_in_arguments() {
        let commands = [("fix".to_string(), "Fix issue $ARGUMENTS now".to_string())];
        assert_eq!(
            expand_command("/fix 12", &commands).as_deref(),
            Some("Fix issue 12 now")
        );
        assert_eq!(expand_command("/other", &commands), None);
        let plain = [(
            "a:b".to_string(),
            without_front_matter("---\nx: y\n---\nDo it"),
        )];
        assert_eq!(
            expand_command("/a:b now", &plain).as_deref(),
            Some("Do it\n\nArguments: now")
        );
    }

    #[test]
    fn an_outline_lists_files_or_folders() {
        let root = std::env::temp_dir().join(format!("hx-outline-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        assert_eq!(project_outline(&root), None);
        std::fs::write(root.join("a.py"), "").unwrap();
        std::fs::write(root.join("src/b.py"), "").unwrap();
        let shown = project_outline(&root).unwrap();
        assert!(
            shown.contains("a.py") && shown.contains("src/b.py"),
            "{shown}"
        );
        // A small project is given whole, but for what looks private.
        std::fs::write(root.join("a.py"), "print(1)").unwrap();
        std::fs::write(root.join("api_key.txt"), "hush").unwrap();
        let shown = project_outline(&root).unwrap();
        assert!(
            shown.contains("print(1)") && !shown.contains("hush"),
            "{shown}"
        );
        assert!(shown.contains("api_key.txt (not shown)"), "{shown}");
        std::fs::write(root.join("src/long.py"), "x".repeat(9_000)).unwrap();
        let shown = project_outline(&root).unwrap();
        assert!(!shown.contains("print(1)"), "{shown}");
        assert!(shown.contains("src/long.py"), "{shown}");
        std::fs::remove_file(root.join("src/long.py")).unwrap();
        std::fs::remove_file(root.join("api_key.txt")).unwrap();
        for number in 0..200 {
            std::fs::write(root.join(format!("src/{number}.py")), "").unwrap();
        }
        assert_eq!(project_outline(&root).unwrap(), "a.py\nsrc/ (201 files)");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn titles_are_whole_words_from_the_first_sentence() {
        let title = title_from_message;
        assert_eq!(title("sửa lỗi đăng nhập"), "Sửa lỗi đăng nhập");
        assert_eq!(
            title("Fix the `login` page. Then run the tests."),
            "Fix the login page"
        );
        assert_eq!(
            title("Make a 3-step checklist, then in src/main.rs add a farewell function"),
            "Make a 3-step checklist, then in src/main.rs add…"
        );
        assert_eq!(title(&"é".repeat(80)).chars().count(), 48);
        assert_eq!(title("  \n"), "New chat");
    }
}
