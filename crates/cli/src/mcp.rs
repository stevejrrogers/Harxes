//! Which MCP servers a chat uses: the user's own, the project's once the user
//! has allowed them, and those an editor brings along.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use harxes_core_domain::ports::ConfigStorePort;
use harxes_infra_mcp::{McpConfig, McpServerConfig};
use harxes_infra_session::JsonConfigStore;

use crate::compose::default_config_dir;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    User,
    Project,
    Plugin,
    Editor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Its number of tools, where that is known.
    Ready(Option<usize>),
    Failed(String),
    /// Named by the project, and not started before the user allows it.
    Waiting,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub scope: Scope,
    pub config: McpServerConfig,
    pub state: State,
}

impl Entry {
    /// What starting it does: the command, or the address.
    pub fn target(&self) -> String {
        match &self.config.url {
            Some(url) => url.clone(),
            None => [vec![self.config.command.clone()], self.config.args.clone()]
                .concat()
                .join(" "),
        }
    }
}

pub fn file(scope: Scope, project: Option<&Path>) -> Option<PathBuf> {
    match scope {
        Scope::User => Some(Path::new(&default_config_dir()).join("mcp.json")),
        Scope::Project => Some(project?.join(".harxes").join("mcp.json")),
        Scope::Plugin | Scope::Editor => None,
    }
}

fn read(scope: Scope, project: Option<&Path>) -> Option<(PathBuf, String, McpConfig)> {
    let path = file(scope, project)?;
    let text = std::fs::read_to_string(&path).ok()?;
    let config = serde_json::from_str(&text).ok()?;
    Some((path, text, config))
}

/// All servers for a chat, by name; a project's win over the user's, and an
/// editor's over both.
pub fn entries(
    project: Option<&Path>,
    editor: &HashMap<String, McpServerConfig>,
) -> BTreeMap<String, Entry> {
    let mut all = BTreeMap::new();
    let mut add = |scope, servers: HashMap<String, McpServerConfig>, state: State| {
        for (name, config) in servers {
            let state = state.clone();
            let entry = Entry {
                name: name.clone(),
                scope,
                config,
                state,
            };
            all.insert(name, entry);
        }
    };
    for plugin in harxes_infra_fs::plugins::installed(Path::new(&default_config_dir())) {
        let servers = plugin.servers().into_iter();
        let servers =
            servers.filter_map(|(name, one)| Some((name, serde_json::from_value(one).ok()?)));
        add(Scope::Plugin, servers.collect(), State::Ready(None));
    }
    if let Some((_, _, config)) = read(Scope::User, project) {
        add(Scope::User, config.servers, State::Ready(None));
    }
    if let Some((path, text, config)) = read(Scope::Project, project) {
        let known = JsonConfigStore::new(default_config_dir())
            .load()
            .trusted_mcp;
        let allowed = known.get(&*path.to_string_lossy()) == Some(&text);
        let state = if allowed {
            State::Ready(None)
        } else {
            State::Waiting
        };
        add(Scope::Project, config.servers, state);
    }
    add(Scope::Editor, editor.clone(), State::Ready(None));
    all
}

/// Those that may be started.
pub fn allowed(entries: &BTreeMap<String, Entry>) -> McpConfig {
    let ready = entries.values().filter(|one| one.state != State::Waiting);
    McpConfig {
        servers: ready
            .map(|one| (one.name.clone(), one.config.clone()))
            .collect(),
    }
}

/// Allow the project's servers, as its file names them now. A change to the
/// file has to be allowed again.
pub fn trust(project: &Path) -> Result<(), String> {
    let (path, text, _) =
        read(Scope::Project, Some(project)).ok_or("This project names no MCP servers.")?;
    let store = JsonConfigStore::new(default_config_dir());
    let mut config = store.load();
    config
        .trusted_mcp
        .insert(path.to_string_lossy().into_owned(), text);
    store.save(&config).map_err(|error| error.to_string())
}

/// Add, replace or (with None) remove a server.
#[allow(dead_code)] // Only editors have a form for this.
pub fn save(
    scope: Scope,
    project: Option<&Path>,
    name: &str,
    server: Option<McpServerConfig>,
) -> Result<(), String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    // The name becomes part of its tools' names, split at two underscores.
    if name.is_empty() || !name.chars().all(plain) || name.contains("__") {
        return Err("Use letters, digits, - and _ in the name".into());
    }
    let path = file(scope, project).ok_or("There is no file for this server")?;
    let waiting = entries(project, &HashMap::new())
        .values()
        .any(|one| one.scope == Scope::Project && one.state == State::Waiting);
    if scope == Scope::Project && waiting {
        return Err("Allow this project's servers first".into());
    }
    let mut config = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<McpConfig>(&text)
            .map_err(|error| format!("{} is not valid: {error}", path.display()))?,
        Err(_) => McpConfig::default(),
    };
    match server {
        Some(server) => config.servers.insert(name.to_string(), server),
        None => config.servers.remove(name),
    };
    let text = serde_json::to_string_pretty(&config).map_err(|error| error.to_string())?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    }
    std::fs::write(&path, text + "\n").map_err(|error| error.to_string())?;
    match project {
        Some(project) if scope == Scope::Project => trust(project),
        _ => Ok(()),
    }
}

/// The servers of a chat as text, for the terminal and the desktop app.
#[allow(dead_code)] // Editors show a list of their own.
pub fn describe(entries: &BTreeMap<String, Entry>) -> String {
    if entries.is_empty() {
        return "No MCP servers. Add them to ~/.harxes/mcp.json, or to .harxes/mcp.json in the project.".into();
    }
    let mut lines: Vec<String> = entries
        .values()
        .map(|one| {
            let state = match &one.state {
                State::Ready(Some(1)) => "1 tool".to_string(),
                State::Ready(Some(count)) => format!("{count} tools"),
                State::Ready(None) => "on".into(),
                State::Failed(error) => format!("failed: {error}"),
                State::Waiting => "waits for you to allow it".into(),
            };
            format!("- **{}**, {state}: `{}`", one.name, one.target())
        })
        .collect();
    if entries.values().any(|one| one.state == State::Waiting) {
        lines.push("\nStart what this project asks for with `/mcp allow`.".into());
    }
    lines.join("\n")
}
