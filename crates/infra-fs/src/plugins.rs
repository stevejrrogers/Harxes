//! Plugins: folders with commands, skills, hooks and MCP servers, laid out as
//! Claude Code does. They live in `~/.harxes/plugins/NAME`.

use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::context::front_matter;
use harxes_core_domain::ports::{AgentKind, HookRule, HooksConfig};
use serde_json::{Map, Value};

/// Where a plugin waits between being fetched and being allowed.
const WAITING: &str = ".waiting";

#[derive(Debug, Clone)]
pub struct Plugin {
    pub name: String,
    pub root: PathBuf,
    manifest: Value,
}

/// A command or skill: its name with the plugin's in front, and its file.
#[derive(Debug, Clone)]
pub struct Text {
    pub name: String,
    pub file: PathBuf,
}

/// Set to leave out the user's own skills, commands, agents, plugins, hooks
/// and MCP servers, such as to compare or to find out what causes a problem.
pub const PLAIN: &str = "HARXES_PLAIN";

pub fn plain() -> bool {
    std::env::var_os(PLAIN).is_some()
}

/// Folders outside the project that hold skills, which may be read.
pub fn skill_folders() -> Vec<PathBuf> {
    let user = std::env::var_os("HOME").map(|user| Path::new(&user).join(".claude/skills"));
    let own = [home().join("skills"), home().join("plugins")];
    own.into_iter().chain(user).collect()
}

pub fn home() -> PathBuf {
    match std::env::var_os("HARXES_HOME") {
        Some(home) => home.into(),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".harxes"),
    }
}

fn valid(name: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.';
    !name.is_empty() && !name.starts_with('.') && name.chars().all(plain) && !name.contains("__")
}

fn load(root: &Path) -> Option<Plugin> {
    let text = std::fs::read_to_string(root.join(".claude-plugin/plugin.json"));
    let manifest: Value = match text {
        Ok(text) => serde_json::from_str(&text).ok()?,
        Err(_) => Value::Null,
    };
    let folder = root.file_name()?.to_str()?;
    let name = manifest["name"].as_str().unwrap_or(folder).to_string();
    valid(&name).then(|| Plugin {
        name,
        root: root.to_path_buf(),
        manifest,
    })
}

pub fn installed(home: &Path) -> Vec<Plugin> {
    let folders = std::fs::read_dir(home.join("plugins"))
        .into_iter()
        .flatten();
    let folders = folders.flatten().map(|entry| entry.path());
    let mut all: Vec<Plugin> = folders
        .filter(|path| path.is_dir() && !path.ends_with(WAITING))
        .filter_map(|path| load(&path))
        .collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// The installed ones, unless they are to be left out.
pub fn active(home: &Path) -> Vec<Plugin> {
    match plain() {
        true => Vec::new(),
        false => installed(home),
    }
}

/// A path below `root`; None when it leads out of it.
fn inside(root: &Path, path: &str) -> Option<PathBuf> {
    let plain = |part: Component| matches!(part, Component::Normal(_) | Component::CurDir);
    Path::new(path)
        .components()
        .all(plain)
        .then(|| root.join(path))
}

impl Plugin {
    /// Paths a manifest key names, as one string or a list.
    fn paths(&self, key: &str) -> Vec<PathBuf> {
        let one = self.manifest[key].as_str().into_iter();
        let many = self.manifest[key].as_array().into_iter().flatten();
        one.chain(many.filter_map(Value::as_str))
            .filter_map(|path| inside(&self.root, path))
            .collect()
    }

    fn named(&self, name: &str) -> String {
        format!("{}:{name}", self.name)
    }

    pub fn commands(&self) -> Vec<Text> {
        let mut places = self.paths("commands");
        if self.manifest["commands"].is_null() {
            places.push(self.root.join("commands"));
        }
        let mut files: Vec<PathBuf> = places
            .into_iter()
            .flat_map(|place| {
                if place.is_dir() {
                    below(&place)
                } else {
                    vec![place]
                }
            })
            .filter(|file| file.extension().is_some_and(|extension| extension == "md"))
            .collect();
        files.sort();
        let stem = |file: &PathBuf| Some(file.file_stem()?.to_str()?.to_string());
        files
            .into_iter()
            .filter_map(|file| {
                Some(Text {
                    name: self.named(&stem(&file)?),
                    file,
                })
            })
            .collect()
    }

    pub fn skills(&self) -> Vec<Text> {
        let mut places = self.paths("skills");
        places.push(self.root.join("skills"));
        let mut found = Vec::new();
        for folder in places
            .iter()
            .flat_map(|place| below(place).into_iter().chain([place.clone()]))
        {
            let file = folder.join("SKILL.md");
            let name = folder.file_name().and_then(|name| name.to_str());
            if let (true, Some(name)) = (file.is_file(), name) {
                found.push(Text {
                    name: self.named(name),
                    file,
                });
            }
        }
        found.sort_by(|a, b| a.name.cmp(&b.name));
        found.dedup_by(|a, b| a.file == b.file);
        found
    }

    pub fn agents(&self) -> Vec<AgentKind> {
        let mut files = self.paths("agents");
        if self.manifest["agents"].is_null() {
            files = below(&self.root.join("agents"));
        }
        files.sort();
        let agents = files.iter().filter_map(|file| agent(file));
        let ours = agents.map(|one| AgentKind {
            name: self.named(&one.name),
            instructions: self.fill(&one.instructions),
            ..one
        });
        ours.collect()
    }

    /// JSON objects from a default file, and from a manifest key that holds
    /// them or names more files.
    fn objects(&self, default: &str, key: &str) -> Vec<Value> {
        let mut files = self.paths(key);
        files.insert(0, self.root.join(default));
        let read = |file: PathBuf| serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok();
        let mut all: Vec<Value> = files.into_iter().filter_map(read).collect();
        let own = &self.manifest[key];
        all.extend(
            own.as_array()
                .map_or(std::slice::from_ref(own), Vec::as_slice)
                .iter()
                .cloned(),
        );
        all.retain(Value::is_object);
        all
    }

    /// Its hooks, and those that Harxes cannot run.
    pub fn hooks(&self) -> (HooksConfig, Vec<String>) {
        let (mut hooks, mut left_out) = (HooksConfig::default(), Vec::new());
        for object in self.objects("hooks/hooks.json", "hooks") {
            let events = object.get("hooks").unwrap_or(&object).as_object().cloned();
            for (event, groups) in events.unwrap_or_default() {
                let list = match event.as_str() {
                    "PreToolUse" => &mut hooks.pre_tool,
                    "PostToolUse" => &mut hooks.post_tool,
                    "SessionStart" => &mut hooks.chat_start,
                    "UserPromptSubmit" => &mut hooks.message,
                    "Stop" => &mut hooks.stop,
                    "description" => continue,
                    _ => {
                        left_out.push(format!("{event} hook"));
                        continue;
                    }
                };
                for group in groups.as_array().into_iter().flatten() {
                    let matcher = group["matcher"]
                        .as_str()
                        .unwrap_or_default()
                        .replace(".*", "*");
                    let regex = matcher.contains(['^', '$', '(', '[', '+', '?', '\\', '.']);
                    for hook in group["hooks"].as_array().into_iter().flatten() {
                        let command = hook["command"]
                            .as_str()
                            .filter(|_| hook["type"] == "command");
                        let Some(command) = command.filter(|_| !regex && hook["if"].is_null())
                        else {
                            left_out.push(format!("a {event} hook for `{matcher}`"));
                            continue;
                        };
                        let arguments = hook["args"].as_array().into_iter().flatten();
                        let arguments = arguments.filter_map(Value::as_str);
                        // Exact arguments, except that the folder is filled in.
                        let quote =
                            |text: &str| format!("'{}'", self.fill(text).replace('\'', r"'\''"));
                        let command = match hook["args"].is_array() {
                            true => std::iter::once(command)
                                .chain(arguments)
                                .map(quote)
                                .collect::<Vec<_>>()
                                .join(" "),
                            false => command.to_string(),
                        };
                        list.push(HookRule {
                            matcher: theirs_to_ours(&matcher),
                            command,
                            plugin: Some(self.root.display().to_string()),
                        });
                    }
                }
            }
        }
        (hooks, left_out)
    }

    /// Its MCP servers by name, with the plugin's folder filled in.
    pub fn servers(&self) -> Map<String, Value> {
        let mut all = Map::new();
        for object in self.objects(".mcp.json", "mcpServers") {
            let servers = object
                .get("mcpServers")
                .unwrap_or(&object)
                .as_object()
                .cloned();
            for (name, mut server) in servers.unwrap_or_default() {
                self.fill_all(&mut server);
                let name = name.replace("__", "_");
                all.insert(format!("plugin_{}_{name}", self.name), server);
            }
        }
        all
    }

    /// `text` with the plugin's folder in place of its variable.
    pub fn fill(&self, text: &str) -> String {
        text.replace("${CLAUDE_PLUGIN_ROOT}", &self.root.display().to_string())
    }

    fn fill_all(&self, value: &mut Value) {
        match value {
            Value::String(text) => *text = self.fill(text),
            Value::Array(all) => all.iter_mut().for_each(|one| self.fill_all(one)),
            Value::Object(all) => all.values_mut().for_each(|one| self.fill_all(one)),
            _ => {}
        }
    }

    /// What it brings, for the user to judge.
    pub fn describe(&self) -> String {
        let mut lines = vec![format!("**{}**", self.name)];
        if let Some(about) = self.manifest["description"].as_str() {
            lines[0].push_str(&format!(": {about}"));
        }
        let names = |texts: Vec<Text>| texts.into_iter().map(|text| text.name).collect::<Vec<_>>();
        for (what, names) in [
            ("Commands", names(self.commands())),
            ("Skills", names(self.skills())),
            (
                "Agents",
                self.agents().into_iter().map(|one| one.name).collect(),
            ),
        ] {
            if !names.is_empty() {
                lines.push(format!("- {what}: {}", names.join(", ")));
            }
        }
        let (hooks, mut left_out) = self.hooks();
        for (when, rules) in [
            ("when a chat starts", hooks.chat_start),
            ("with every message", hooks.message),
            ("after every reply", hooks.stop),
        ] {
            lines.extend(
                rules
                    .iter()
                    .map(|rule| format!("- Runs {when}: `{}`", rule.command)),
            );
        }
        for (when, rules) in [("before", hooks.pre_tool), ("after", hooks.post_tool)] {
            for rule in rules {
                let tools = if rule.matcher.is_empty() {
                    "every tool"
                } else {
                    &rule.matcher
                };
                lines.push(format!("- Runs {when} {tools}: `{}`", rule.command));
            }
        }
        for (name, server) in self.servers() {
            let words = server["args"].as_array().into_iter().flatten();
            let words = [&server["command"], &server["url"]]
                .into_iter()
                .chain(words);
            let words: Vec<&str> = words.filter_map(Value::as_str).collect();
            lines.push(format!("- MCP server {name}: `{}`", words.join(" ")));
        }
        for (folder, what) in [
            (".lsp.json", "language servers"),
            ("output-styles", "output styles"),
            ("workflows", "workflows"),
            ("monitors", "monitors"),
            ("bin", "programs on the path"),
        ] {
            if self.root.join(folder).exists() {
                left_out.push(what.into());
            }
        }
        if self.manifest["commands"].is_object() {
            left_out.push("commands listed in its manifest".into());
        }
        if !left_out.is_empty() {
            lines.push(format!(
                "- Not supported, left out: {}",
                left_out.join(", ")
            ));
        }
        lines.join("\n")
    }
}

/// Every kind of subagent: the project's, the user's, then those of plugins.
pub fn agents(home: &Path, project: Option<&Path>) -> Vec<AgentKind> {
    let user = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|_| !plain());
    let mut all: Vec<AgentKind> = Vec::new();
    for place in project.map(Path::to_path_buf).into_iter().chain(user) {
        let mut files = below(&place.join(".claude/agents"));
        files.sort();
        all.extend(files.iter().filter_map(|file| agent(file)));
    }
    all.extend(active(home).iter().flat_map(Plugin::agents));
    let mut seen = std::collections::HashSet::new();
    all.retain(|one| seen.insert(one.name.clone()));
    all
}

fn agent(file: &Path) -> Option<AgentKind> {
    let markdown = file.extension().is_some_and(|extension| extension == "md");
    let body = std::fs::read_to_string(file).ok().filter(|_| markdown)?;
    let (_, instructions) = body.strip_prefix("---")?.split_once("\n---")?;
    let tools = front_matter(&body, "tools").map(|list| {
        // One allowed only for some commands is left out: less, never more.
        let names = split_list(&list)
            .into_iter()
            .filter(|name| !name.contains('('));
        names.map(|name| theirs_to_ours(&name)).collect::<Vec<_>>()
    });
    Some(AgentKind {
        name: front_matter(&body, "name").or_else(|| Some(file.file_stem()?.to_str()?.into()))?,
        description: front_matter(&body, "description").unwrap_or_default(),
        instructions: instructions.trim().to_string(),
        tools: tools.filter(|tools| !tools.iter().any(|name| name == "*")),
    })
}

/// `Read, Bash(git *), Edit`, also in brackets or as a list with dashes. A
/// comma or space inside parentheses belongs to its entry.
fn split_list(list: &str) -> Vec<String> {
    let (mut all, mut depth) = (vec![String::new()], 0);
    for c in list.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        let between = matches!(c, ',' | ' ' | '[' | ']' | '"' | '\'');
        match all.last_mut() {
            Some(last) if !between || depth > 0 => last.push(c),
            _ => all.push(String::new()),
        }
    }
    all.retain(|one| !one.is_empty() && one != "-");
    all
}

/// Names Claude Code gives to tools that are called otherwise here.
fn theirs_to_ours(matcher: &str) -> String {
    let ours = |name: &str| match name.trim() {
        "Grep" => "Search".to_string(),
        "WebFetch" => "Fetch".into(),
        "MultiEdit" | "NotebookEdit" => "Edit".into(),
        other => other.into(),
    };
    matcher.split('|').map(ours).collect::<Vec<_>>().join("|")
}

/// Everything below a folder. Links are left out.
fn below(folder: &Path) -> Vec<PathBuf> {
    let (mut found, mut left) = (Vec::new(), vec![folder.to_path_buf()]);
    while let Some(folder) = left.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let kind = entry.file_type();
            if kind.as_ref().is_ok_and(|kind| kind.is_dir()) && entry.file_name() != ".git" {
                left.push(entry.path());
            }
            if kind.is_ok_and(|kind| !kind.is_symlink()) {
                found.push(entry.path());
            }
        }
    }
    found
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    const LARGEST: u64 = 100_000_000;
    let mut size = 0;
    std::fs::create_dir_all(to).map_err(|error| error.to_string())?;
    // A folder comes before what is in it.
    for path in below(from) {
        let Ok(name) = path.strip_prefix(from) else {
            continue;
        };
        if name.starts_with(".git") && !name.starts_with(".github") {
            continue;
        }
        let made = if path.is_dir() {
            std::fs::create_dir_all(to.join(name))
        } else {
            size += path.metadata().map_or(0, |data| data.len());
            if size > LARGEST {
                return Err("the plugin is larger than 100 MB".into());
            }
            std::fs::copy(&path, to.join(name)).map(drop)
        };
        made.map_err(|error| format!("{}: {error}", name.display()))?;
    }
    Ok(())
}

/// `owner/repo`, an address Git knows, or a folder.
fn address(source: &str) -> Result<String, String> {
    let known = ["https://", "ssh://", "git@"]
        .iter()
        .any(|start| source.starts_with(start));
    let short = source.split('/').count() == 2 && source.split('/').all(valid);
    match (known, short) {
        (true, _) => Ok(source.into()),
        (_, true) => Ok(format!("https://github.com/{source}.git")),
        _ => Err(format!(
            "{source} is no folder, owner/repo or https address"
        )),
    }
}

fn clone(source: &str, to: &Path) -> Result<(), String> {
    let output = Command::new("git")
        .args([
            "-c",
            "http.lowSpeedLimit=1000",
            "-c",
            "http.lowSpeedTime=20",
        ])
        .args(["clone", "--quiet", "--depth", "1", "--", &address(source)?])
        .arg(to)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("could not start git: {error}"))?;
    match output.status.success() {
        true => Ok(()),
        false => Err(String::from_utf8_lossy(&output.stderr).trim().to_string()),
    }
}

/// Fetch a plugin and set it aside until `allow`. `which` picks one from a
/// marketplace.
pub fn fetch(home: &Path, source: &str, which: Option<&str>) -> Result<Plugin, String> {
    let fetched = home
        .join("plugins")
        .join(format!(".fetched-{}", std::process::id()));
    let done = fetch_into(home, source, which, &fetched);
    let _ = std::fs::remove_dir_all(&fetched);
    done
}

fn fetch_into(
    home: &Path,
    source: &str,
    which: Option<&str>,
    fetched: &Path,
) -> Result<Plugin, String> {
    let clean = |path: &Path| {
        let _ = std::fs::remove_dir_all(path);
        std::fs::create_dir_all(path).map_err(|error| error.to_string())
    };
    let waiting = home.join("plugins").join(WAITING);
    clean(&waiting)?;
    let get = |source: &str| -> Result<PathBuf, String> {
        if Path::new(source).is_dir() {
            return Ok(source.into());
        }
        clean(fetched)?;
        clone(source, fetched).map(|()| fetched.to_path_buf())
    };
    let mut root = get(source)?;
    let mut fallback = source
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("plugin");
    let market = std::fs::read_to_string(root.join(".claude-plugin/marketplace.json"));
    let market: Value = market
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let plugins = market["plugins"].as_array().cloned().unwrap_or_default();
    if !plugins.is_empty() {
        let names: Vec<&str> = plugins
            .iter()
            .filter_map(|one| one["name"].as_str())
            .collect();
        let which = which.or(if names.len() == 1 {
            names.first().copied()
        } else {
            None
        });
        let entry = plugins
            .iter()
            .find(|one| which.is_some() && one["name"].as_str() == which);
        let entry =
            entry.ok_or_else(|| format!("choose one of its plugins: {}", names.join(", ")))?;
        let place = &entry["source"];
        let folder = place["path"].as_str().or(place.as_str()).unwrap_or(".");
        if !place["ref"].is_null() || !place["sha"].is_null() {
            return Err("it asks for a fixed version, which Harxes cannot fetch yet".into());
        }
        if place.is_object() {
            let kind = place["source"].as_str().unwrap_or_default();
            let from = place["repo"].as_str().or(place["url"].as_str());
            let from = from.filter(|_| ["github", "git-subdir", "url"].contains(&kind));
            // Never a folder here: a stranger's list must not name one.
            let from =
                address(from.ok_or_else(|| format!("plugins from `{kind}` are not supported"))?)?;
            clean(fetched)?;
            clone(&from, fetched)?;
            root = fetched.to_path_buf();
        }
        root = inside(&root, folder).ok_or("its folder lies outside the marketplace")?;
        fallback = which.unwrap_or(fallback);
    }
    let real = root
        .canonicalize()
        .map_err(|_| "the plugin's folder is missing".to_string())?;
    let fallback = fallback.trim_end_matches(".git");
    if !valid(fallback) {
        return Err(format!("`{fallback}` is not a valid name for a plugin"));
    }
    let staged = waiting.join(fallback);
    copy(&real, &staged)?;
    let plugin = load(&staged).ok_or("its plugin.json is not valid")?;
    let (hooks, _) = plugin.hooks();
    let empty = plugin.commands().is_empty()
        && plugin.skills().is_empty()
        && plugin.servers().is_empty()
        && plugin.agents().is_empty();
    if empty && hooks == HooksConfig::default() {
        return Err("it has no commands, skills, agents, hooks or MCP servers".into());
    }
    Ok(plugin)
}

/// Install what `fetch` set aside, in place of an older one.
pub fn allow(home: &Path) -> Result<Plugin, String> {
    let waiting = home.join("plugins").join(WAITING);
    let folders = std::fs::read_dir(&waiting).into_iter().flatten().flatten();
    let plugin = folders.filter_map(|entry| load(&entry.path())).next();
    let plugin = plugin.ok_or("no plugin is waiting; add one first")?;
    let place = home.join("plugins").join(&plugin.name);
    let _ = std::fs::remove_dir_all(&place);
    std::fs::rename(&plugin.root, &place).map_err(|error| error.to_string())?;
    let _ = std::fs::remove_dir_all(&waiting);
    load(&place).ok_or_else(|| "it could not be read".into())
}

pub fn remove(home: &Path, name: &str) -> Result<(), String> {
    let plugin = installed(home).into_iter().find(|one| one.name == name);
    let plugin = plugin.ok_or_else(|| format!("there is no plugin {name}"))?;
    std::fs::remove_dir_all(plugin.root).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn a_marketplace_plugin_is_looked_at_then_installed_then_removed() {
        let base = std::env::temp_dir().join(format!("harxes-plugins-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (market, home) = (base.join("market"), base.join("home"));
        write(
            market.join(".claude-plugin/marketplace.json"),
            r#"{"name":"m","plugins":[{"name":"tidy","source":"./p/tidy"},{"name":"out","source":"../x"},
                {"name":"local","source":{"source":"url","url":"/etc"}}]}"#,
        );
        let root = market.join("p/tidy");
        write(root.join("commands/fix.md"), "Fix $ARGUMENTS");
        write(
            root.join("agents/checker.md"),
            "---\nname: checker\ndescription: checks\ntools: Read, Bash(git log, git *), Grep\n---\nCheck it.",
        );
        write(root.join("skills/lint/SKILL.md"), "---\nname: lint\n---\n");
        write(
            root.join("hooks/hooks.json"),
            r#"{"hooks":{"PreToolUse":[{"matcher":"Edit|Grep","hooks":[{"type":"command","command":"${CLAUDE_PLUGIN_ROOT}/a.sh"}]}],
                "Stop":[{"hooks":[{"type":"command","command":"true"}]}],"PreCompact":[]}}"#,
        );
        write(
            root.join(".mcp.json"),
            r#"{"mcpServers":{"db":{"command":"${CLAUDE_PLUGIN_ROOT}/db"}}}"#,
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hosts", root.join("commands/hosts.md")).unwrap();
        let from = market.to_str().unwrap();
        assert!(fetch(&home, from, None)
            .unwrap_err()
            .contains("tidy, out, local"));
        assert!(fetch(&home, from, Some("out")).is_err());
        assert!(fetch(&home, from, Some("local")).is_err());

        let about = fetch(&home, from, Some("tidy")).unwrap().describe();
        for part in [
            "tidy:fix",
            "tidy:lint",
            "before Edit|Search",
            "plugin_tidy_db",
            "after every reply",
            "PreCompact hook",
        ] {
            assert!(about.contains(part), "{part}: {about}");
        }
        assert!(installed(&home).is_empty());
        let plugin = allow(&home).unwrap();
        assert_eq!(plugin.commands().len(), 1);
        let checker = &plugin.agents()[0];
        assert_eq!(checker.name, "tidy:checker");
        assert_eq!(checker.instructions, "Check it.");
        assert_eq!(checker.tools, Some(vec!["Read".into(), "Search".into()]));
        let server = &plugin.servers()["plugin_tidy_db"]["command"];
        assert_eq!(server, plugin.root.join("db").to_str().unwrap());
        assert_eq!(installed(&home).len(), 1);
        remove(&home, "tidy").unwrap();
        assert!(installed(&home).is_empty());
        assert!(remove(&home, "../home").is_err());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
