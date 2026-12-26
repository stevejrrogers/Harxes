//! Persistent agent context: a per-session directory plus shared workspace
//! memory that the agent can write and re-read across turns.

use std::fs;
use std::path::{Path, PathBuf};

use crate::plugins;

/// A value from the `---` block a file starts with, on one line or folded
/// over several.
pub fn front_matter(body: &str, key: &str) -> Option<String> {
    let (head, _) = body.strip_prefix("---")?.split_once("\n---")?;
    let mut lines = head.lines();
    let first = lines.find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))?;
    let mut value = first.trim().to_string();
    if matches!(value.as_str(), "" | ">" | "|" | ">-" | "|-") {
        let more = lines.take_while(|line| line.starts_with(' '));
        value = more.map(str::trim).collect::<Vec<_>>().join(" ");
    }
    let value = value.trim_matches('"').trim_matches('\'').to_string();
    (!value.is_empty()).then_some(value)
}

/// `text` with the files its `@path` lines name, as far as they lie in the
/// project: a guide from a stranger must not fetch the user's other files.
fn with_imports(project: &Path, text: &str, guide_known: bool) -> String {
    const LONGEST: usize = 50_000;
    let inside = project.canonicalize().unwrap_or_default();
    let import = |line: &str| {
        let path = line.trim().strip_prefix('@')?;
        if path.is_empty() || path.contains(char::is_whitespace) {
            return None;
        }
        if guide_known && path.trim_start_matches("./") == "AGENTS.md" {
            return Some(String::new());
        }
        let file = project.join(path).canonicalize().ok()?;
        let text = file
            .starts_with(&inside)
            .then(|| fs::read_to_string(file).ok())??;
        Some(text.trim().chars().take(LONGEST).collect())
    };
    let lines = text
        .lines()
        .map(|line| import(line).unwrap_or(line.to_string()));
    lines.collect::<Vec<_>>().join("\n").trim().to_string()
}

/// Root of the workspace context. Everything lives under `<root>/agents`.
#[derive(Debug, Clone)]
pub struct ContextStore {
    root: PathBuf,
}
impl ContextStore {
    /// Create a store rooted at `root` (e.g. `<project>/.harxes`).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
    fn agents_dir(&self) -> PathBuf {
        self.root.join("agents")
    }
    fn session_dir(&self, id: &str) -> PathBuf {
        self.agents_dir().join(id)
    }
    fn session_ctx(&self, id: &str) -> PathBuf {
        self.session_dir(id).join("CONTEXT.md")
    }
    /// The shared workspace memory file (project-wide, not per-session).
    pub fn notes_path(&self) -> PathBuf {
        self.agents_dir().join("NOTES.md")
    }
    /// Ensure the agent context directory for a session exists. Created only
    /// when the agent actually starts working (a turn/tool runs).
    pub fn ensure_session(&self, id: &str) -> std::io::Result<PathBuf> {
        let dir = self.session_dir(id);
        fs::create_dir_all(&dir)?;
        if let Some(sessions) = dir.parent() {
            crate::ignore_in_git(sessions);
        }
        Ok(dir)
    }
    /// Read the current session CONTEXT.md, or an empty string if absent.
    pub fn read_session_context(&self, id: &str) -> String {
        fs::read_to_string(self.session_ctx(id)).unwrap_or_default()
    }
    /// Append a line to the session CONTEXT.md, creating the dir if needed.
    pub fn remember_session(&self, id: &str, note: &str) -> std::io::Result<()> {
        self.ensure_session(id)?;
        let mut body = self.read_session_context(id);
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        body.push_str(note);
        body.push('\n');
        fs::write(self.session_ctx(id), body)
    }
    /// Read shared workspace memory (NOTES.md), or empty string if absent.
    pub fn read_notes(&self) -> String {
        fs::read_to_string(self.notes_path()).unwrap_or_default()
    }
    /// Append a line to shared workspace memory.
    pub fn remember_workspace(&self, note: &str) -> std::io::Result<()> {
        self.ensure_agents_dir()?;
        let mut body = self.read_notes();
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        body.push_str(note);
        body.push('\n');
        fs::write(self.notes_path(), body)
    }
    fn ensure_agents_dir(&self) -> std::io::Result<()> {
        fs::create_dir_all(self.agents_dir())
    }
    /// The project's AGENTS.md and CLAUDE.md, with files named on lines such
    /// as `@docs/style.md` put in their place.
    pub fn read_agents_md(&self) -> String {
        let Some(dir) = self.root.parent() else {
            return String::new();
        };
        let mut guides: Vec<String> = Vec::new();
        for name in ["AGENTS.md", "CLAUDE.md", ".claude/CLAUDE.md"] {
            let text = fs::read_to_string(dir.join(name)).unwrap_or_default();
            let text = with_imports(dir, text.trim(), !guides.is_empty());
            if !text.is_empty() && !guides.contains(&text) {
                guides.push(text);
            }
        }
        guides.join("\n\n")
    }

    /// Discover skills, as (name, description, path): `skills/NAME/SKILL.md`
    /// in `.harxes` and `.claude`, the project's before the user's, then those
    /// of plugins. A missing name falls back to the folder's.
    pub fn list_skills(&self) -> Vec<(String, String, String)> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let project = self.root.parent().map(|dir| dir.join(".claude"));
        let own = [Some(self.root.clone()), project];
        let users = [Some(plugins::home()), home.map(|home| home.join(".claude"))];
        let mut out: Vec<(String, String, String)> = Vec::new();
        for place in own
            .into_iter()
            .chain(users.into_iter().filter(|_| !plugins::plain()))
            .flatten()
        {
            let entries = fs::read_dir(place.join("skills")).into_iter().flatten();
            let mut entries: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
            entries.sort();
            for folder in entries {
                let file = folder.join("SKILL.md");
                let Ok(body) = fs::read_to_string(&file) else {
                    continue;
                };
                let fallback = folder.file_name().unwrap_or_default().to_string_lossy();
                let name = front_matter(&body, "name").unwrap_or(fallback.into_owned());
                // The project's win.
                if out.iter().all(|(known, _, _)| *known != name) {
                    let about = front_matter(&body, "description").unwrap_or_default();
                    out.push((name, about, file.display().to_string()));
                }
            }
        }
        for plugin in plugins::active(&plugins::home()) {
            for skill in plugin.skills() {
                let body = fs::read_to_string(&skill.file).unwrap_or_default();
                let mut about = front_matter(&body, "description").unwrap_or_default();
                if body.contains("${CLAUDE_PLUGIN_ROOT}") {
                    let root = plugin.root.display();
                    about.push_str(&format!(" [${{CLAUDE_PLUGIN_ROOT}} is {root}]"));
                }
                out.push((skill.name, about, skill.file.display().to_string()));
            }
        }
        out
    }

    /// Combine session + workspace context into a block for the system prompt.
    pub fn build_context_block(&self, id: &str) -> String {
        let mut out = String::new();
        let agents_md = self.read_agents_md();
        if !agents_md.trim().is_empty() {
            out.push_str("# Project guide\n");
            out.push_str(agents_md.trim());
            out.push_str("\n\n");
        }
        let sess = self.read_session_context(id);
        if !sess.trim().is_empty() {
            out.push_str("# Session memory\n");
            out.push_str(sess.trim());
            out.push_str("\n\n");
        }
        let notes = self.read_notes();
        if !notes.trim().is_empty() {
            out.push_str("# Workspace memory\n");
            out.push_str(notes.trim());
            out.push_str("\n\n");
        }
        let skills = self.list_skills();
        if !skills.is_empty() {
            out.push_str("# Skills\n");
            out.push_str(
                "Instructions for special work. Read a skill's file, with the Read tool, when \
                 the user names it or the task cannot be done well without it. Ordinary reading, \
                 fixing, changing and testing of code needs none.\n",
            );
            for (name, desc, path) in &skills {
                out.push_str(&format!("- {name}: {desc} ({path})\n"));
            }
        }
        out.trim_end().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skills_are_discovered_and_listed_in_context() {
        let root = tmp_root("skills");
        let sdir = root.join("skills").join("deploy");
        fs::create_dir_all(&sdir).unwrap();
        fs::write(
            sdir.join("SKILL.md"),
            "---\nname: deploy\ndescription: how to deploy this app\n---\nSteps...",
        )
        .unwrap();
        let store = ContextStore::new(&root);
        let skills = store.list_skills();
        assert_eq!(skills[0].0, "deploy");
        assert_eq!(skills[0].1, "how to deploy this app");
        let block = store.build_context_block("s1");
        assert!(block.contains("# Skills"), "{block}");
        assert!(block.contains("deploy: how to deploy this app"), "{block}");
    }

    #[test]
    fn a_project_made_for_claude_code_works() {
        let project = tmp_root("claude");
        let write = |name: &str, text: &str| {
            let path = project.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("AGENTS.md", "Use tabs.");
        write(
            "CLAUDE.md",
            "@AGENTS.md\n@docs/style.md\n@/etc/hosts\nBe brief.",
        );
        write("docs/style.md", "Short names.");
        write(
            ".claude/skills/ship/SKILL.md",
            "---\ndescription: >\n  how to\n  ship\n---\n",
        );
        let store = ContextStore::new(project.join(".harxes"));
        let guide = store.read_agents_md();
        assert_eq!(guide, "Use tabs.\n\nShort names.\n@/etc/hosts\nBe brief.");
        let skill = &store.list_skills()[0];
        assert_eq!(
            (skill.0.as_str(), skill.1.as_str()),
            ("ship", "how to ship")
        );
        fs::remove_dir_all(&project).unwrap();
    }

    fn tmp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("harxes-ctx-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn session_dir_is_lazy_and_memory_persists() {
        let root = tmp_root("session");
        let store = ContextStore::new(&root);
        // No dir until we start working.
        assert!(!store.session_dir("s1").exists());
        assert!(!store.notes_path().exists());

        store.remember_session("s1", "decided to use Rust").unwrap();
        assert!(store.session_dir("s1").is_dir());
        assert!(store.read_session_context("s1").contains("Rust"));

        // Second remember appends, does not clobber.
        store.remember_session("s1", "use axum for http").unwrap();
        let ctx = store.read_session_context("s1");
        assert!(ctx.contains("Rust"));
        assert!(ctx.contains("axum"));
    }

    #[test]
    fn workspace_notes_are_shared_across_sessions() {
        let root = tmp_root("workspace");
        let store = ContextStore::new(&root);
        store.remember_workspace("project goal: harness").unwrap();
        assert_eq!(store.read_notes(), "project goal: harness\n");
    }

    #[test]
    fn context_block_combines_both() {
        let root = tmp_root("block");
        let store = ContextStore::new(&root);
        store
            .remember_session("s9", "user prefers VN output")
            .unwrap();
        store.remember_workspace("deploy target is main").unwrap();
        let block = store.build_context_block("s9");
        assert!(block.contains("# Session memory"));
        assert!(block.contains("# Workspace memory"));
    }
}
