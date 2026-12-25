//! Snapshots of a project before each message, so that everything a turn
//! changed can be put back, also what its commands did. They live in a Git
//! repository of our own outside the project; the project's own history,
//! index and hooks are never touched.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The state of the files before one message of a chat.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Checkpoint {
    /// The snapshot.
    pub id: String,
    /// Stands for the message; its text is not kept. None for the state just
    /// before files were put back.
    pub message: Option<String>,
    /// Seconds since 1970.
    pub time: u64,
}

/// A file that differs from a snapshot. None where it does not exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

pub struct Checkpoints {
    store: PathBuf,
    project: PathBuf,
}

/// One index is shared by all chats of a project.
static BUSY: Mutex<()> = Mutex::new(());

/// Folders that are made again by a build. A project under Git says itself
/// what to leave out.
const GENERATED: &str = "node_modules/\ntarget/\n.venv/\nvenv/\n__pycache__/\nbuild/\ndist/\n.gradle/\nDerivedData/\n.next/\n";

impl Checkpoints {
    /// None when `project` is the home folder or holds it: far too much.
    pub fn open(config_dir: &str, project: &Path) -> Option<Self> {
        let project = project.canonicalize().ok()?;
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
        if PathBuf::from(home).starts_with(&project) {
            return None;
        }
        let name = fingerprint(&project.to_string_lossy());
        let store = Path::new(config_dir).join("checkpoints").join(name);
        Some(Self { store, project })
    }

    /// Remember the files as they are now.
    pub fn take(&self, chat: &str, message: Option<&str>) -> Result<Checkpoint, String> {
        let _busy = BUSY.lock().unwrap_or_else(|busy| busy.into_inner());
        let checkpoint = Checkpoint {
            id: self.snapshot()?,
            message: message.map(fingerprint),
            time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        };
        let mut all = self.list(chat);
        all.push(checkpoint.clone());
        let list = self.chat_file(chat)?;
        let text = serde_json::to_string(&all).map_err(|error| error.to_string())?;
        std::fs::write(list, text).map_err(|error| error.to_string())?;
        Ok(checkpoint)
    }

    /// Oldest first.
    pub fn list(&self, chat: &str) -> Vec<Checkpoint> {
        self.chat_file(chat)
            .ok()
            .and_then(|file| std::fs::read_to_string(file).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn forget(&self, chat: &str) {
        if let Ok(file) = self.chat_file(chat) {
            let _ = std::fs::remove_file(file);
        }
    }

    /// What changed since a snapshot, by anyone.
    pub fn changes(&self, id: &str) -> Result<Vec<Change>, String> {
        let _busy = BUSY.lock().unwrap_or_else(|busy| busy.into_inner());
        let now = self.snapshot()?;
        self.differing(id, &now)?
            .into_iter()
            .map(|path| {
                let read = |tree: &str| -> Result<Option<String>, String> {
                    let spec = format!("{tree}:{path}");
                    if self.git(&["cat-file", "-e", &spec]).is_err() {
                        return Ok(None);
                    }
                    let bytes = self.git(&["cat-file", "blob", &spec])?;
                    let text = String::from_utf8(bytes);
                    Ok(Some(text.unwrap_or_else(|_| "(not text)\n".into())))
                };
                Ok(Change {
                    before: read(id)?,
                    after: read(&now)?,
                    path,
                })
            })
            .collect()
    }

    /// Put the files back as they were. Returns those that changed. The state
    /// before is kept too, so this can be taken back.
    pub fn restore(&self, chat: &str, id: &str) -> Result<Vec<String>, String> {
        if !is_id(id)
            || self
                .git(&["cat-file", "-e", &format!("{id}^{{tree}}")])
                .is_err()
        {
            return Err("This point is no longer kept".into());
        }
        let now = self.take(chat, None)?;
        let _busy = BUSY.lock().unwrap_or_else(|busy| busy.into_inner());
        let changed = self.differing(id, &now.id)?;
        self.git(&["read-tree", "--reset", "-u", id])?;
        Ok(changed)
    }

    /// Put back what the latest message changed. Again, and it goes back one
    /// message more.
    pub fn restore_latest(&self, chat: &str) -> Result<Option<Vec<String>>, String> {
        let now = {
            let _busy = BUSY.lock().unwrap_or_else(|busy| busy.into_inner());
            self.snapshot()?
        };
        let all = self.list(chat);
        // Passed over: what lies after the state that was put back last.
        let back = all.iter().rposition(|point| point.message.is_none());
        let from = match back {
            Some(_) => all
                .iter()
                .rposition(|point| point.message.is_some() && point.id == now)
                .unwrap_or(all.len()),
            None => all.len(),
        };
        let earlier = all[..from]
            .iter()
            .rev()
            .find(|point| point.message.is_some() && point.id != now);
        earlier
            .map(|point| self.restore(chat, &point.id))
            .transpose()
    }

    fn chat_file(&self, chat: &str) -> Result<PathBuf, String> {
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if chat.is_empty() || !chat.chars().all(plain) {
            return Err("not a chat id".into());
        }
        Ok(self.store.join("chats").join(format!("{chat}.json")))
    }

    fn differing(&self, from: &str, to: &str) -> Result<Vec<String>, String> {
        if !is_id(from) || !is_id(to) {
            return Err("not a snapshot".into());
        }
        let names = self.git(&[
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            from,
            to,
        ])?;
        let names = String::from_utf8_lossy(&names);
        let names = names.split('\0').filter(|name| !name.is_empty());
        Ok(names.map(str::to_string).collect())
    }

    fn snapshot(&self) -> Result<String, String> {
        self.prepare()?;
        self.git(&["add", "--all", "--ignore-errors", "."])
            .or_else(|error| {
                // A file that cannot be read must not cost the other ones.
                if error.contains("ermission denied") {
                    Ok(Vec::new())
                } else {
                    Err(error)
                }
            })?;
        let id = self.git(&["write-tree"])?;
        Ok(String::from_utf8_lossy(&id).trim().to_string())
    }

    fn prepare(&self) -> Result<(), String> {
        const KEPT: Duration = Duration::from_secs(7 * 86_400);
        let failed = |error: std::io::Error| error.to_string();
        let info = self.store.join("info");
        if !self.store.join("HEAD").exists() {
            std::fs::create_dir_all(self.store.join("chats")).map_err(failed)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let private = std::fs::Permissions::from_mode(0o700);
                std::fs::set_permissions(&self.store, private).map_err(failed)?;
            }
            self.git(&["init", "--quiet", "--template="])?;
            std::fs::create_dir_all(&info).map_err(failed)?;
            // Bytes as they are: no line ending changes, no filter programs.
            let raw = "* -text -filter -ident -working-tree-encoding\n";
            std::fs::write(info.join("attributes"), raw).map_err(failed)?;
        }
        let own = self.project.join(".git").join("info").join("exclude");
        let mut left_out = String::from(".harxes/\n");
        if self.project.join(".git").exists() {
            left_out.push_str(&std::fs::read_to_string(own).unwrap_or_default());
        } else {
            left_out.push_str(GENERATED);
        }
        std::fs::write(info.join("exclude"), left_out).map_err(failed)?;
        // Old snapshots go away about a month after they were taken.
        let marker = self.store.join("pruned");
        let age = std::fs::metadata(&marker).and_then(|file| file.modified());
        let due = age.map_or(true, |time| time.elapsed().unwrap_or_default() > KEPT);
        if due {
            std::fs::write(&marker, "").map_err(failed)?;
            let _ = self.git(&["prune", "--expire=30.days.ago"]);
        }
        Ok(())
    }

    fn git(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        const LONGEST: Duration = Duration::from_secs(20);
        let mut command = Command::new("git");
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        let nothing = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let mut child = command
            .env("GIT_CONFIG_GLOBAL", nothing)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_DIR", &self.store)
            .env("GIT_WORK_TREE", &self.project)
            .args(["-c", "core.autocrlf=false", "-c", "gc.auto=0"])
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .current_dir(&self.project)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("Git could not be started: {error}"))?;
        // Read while it runs: a full pipe would make it wait forever.
        let reader = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut bytes);
                }
                bytes
            })
        };
        let output = reader(child.stdout.take().map(|pipe| Box::new(pipe) as _));
        let errors = reader(child.stderr.take().map(|pipe| Box::new(pipe) as _));
        let started = Instant::now();
        let status = loop {
            match child.try_wait().map_err(|error| error.to_string())? {
                Some(status) => break status,
                None if started.elapsed() > LONGEST => {
                    let _ = child.kill();
                    let _ = child.wait();
                    // Left behind by a Git that was stopped, and only ours.
                    let _ = std::fs::remove_file(self.store.join("index.lock"));
                    return Err("the project is too large to keep snapshots of".into());
                }
                None => std::thread::sleep(Duration::from_millis(3)),
            }
        };
        let output = output.join().unwrap_or_default();
        if status.success() {
            return Ok(output);
        }
        let errors = errors.join().unwrap_or_default();
        Err(String::from_utf8_lossy(&errors).trim().to_string())
    }
}

fn is_id(text: &str) -> bool {
    text.len() >= 40 && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// A short stand-in for a text (64-bit FNV-1a). The VS Code extension makes
/// the same one, to find the message a checkpoint belongs to.
pub fn fingerprint(text: &str) -> String {
    let start = 0xcbf2_9ce4_8422_2325_u64;
    let mix = |hash: u64, byte: u8| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    format!("{:016x}", text.bytes().fold(start, mix))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(name: &str) -> (String, PathBuf) {
        let root = std::env::temp_dir().join(format!("hx-points-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let config = root.join("config").to_string_lossy().into_owned();
        (config, project.canonicalize().unwrap())
    }

    #[test]
    fn everything_a_turn_did_can_be_put_back() {
        let (config, project) = folders("restore");
        let read = |name: &str| std::fs::read_to_string(project.join(name)).ok();
        let write = |name: &str, text: &str| std::fs::write(project.join(name), text).unwrap();
        write("kept.txt", "one\r\n");
        write("gone.txt", "gone");
        write(".gitignore", "ignored\n");
        write("ignored", "a");
        let points = Checkpoints::open(&config, &project).unwrap();
        let first = points.take("sess-1", Some("do it")).unwrap();
        assert_eq!(first.message, Some(fingerprint("do it")));

        write("kept.txt", "two");
        write("made.txt", "new");
        write("ignored", "b");
        std::fs::remove_file(project.join("gone.txt")).unwrap();
        let changes = points.changes(&first.id).unwrap();
        let names: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(names, ["gone.txt", "kept.txt", "made.txt"]);
        assert_eq!(changes[0].after, None);
        assert_eq!(changes[1].before.as_deref(), Some("one\r\n"));
        assert_eq!(changes[2].before, None);

        assert_eq!(points.restore("sess-1", &first.id).unwrap().len(), 3);
        assert_eq!(read("kept.txt").as_deref(), Some("one\r\n"));
        assert_eq!(read("gone.txt").as_deref(), Some("gone"));
        assert_eq!(read("made.txt"), None);
        assert_eq!(read("ignored").as_deref(), Some("b"));

        // Putting back can itself be taken back.
        let before = points.list("sess-1").pop().unwrap();
        assert_eq!(before.message, None);
        points.restore("sess-1", &before.id).unwrap();
        assert_eq!(read("made.txt").as_deref(), Some("new"));
        assert!(points.restore("sess-1", "--help").is_err());
        assert!(points.take("../x", None).is_err());
        points.forget("sess-1");
        assert!(points.list("sess-1").is_empty());
        std::fs::remove_dir_all(Path::new(&config).parent().unwrap()).unwrap();
    }

    #[test]
    fn going_back_again_goes_back_further() {
        let (config, project) = folders("latest");
        let file = project.join("a.txt");
        let read = || std::fs::read_to_string(&file).unwrap();
        let points = Checkpoints::open(&config, &project).unwrap();
        for text in ["0", "1", "2"] {
            std::fs::write(&file, text).unwrap();
            points.take("s", Some(text)).unwrap();
        }
        std::fs::write(&file, "3").unwrap();
        for expected in ["2", "1", "0"] {
            assert!(points.restore_latest("s").unwrap().is_some());
            assert_eq!(read(), expected);
        }
        assert!(points.restore_latest("s").unwrap().is_none());
        assert_eq!(read(), "0");
        std::fs::remove_dir_all(Path::new(&config).parent().unwrap()).unwrap();
    }

    #[test]
    fn the_projects_own_repository_is_left_alone() {
        let (config, project) = folders("git");
        let git = |args: &[&str]| {
            let mut command = Command::new("git");
            command.args(["-c", "user.name=t", "-c", "user.email=t@example.com"]);
            let output = command.args(args).current_dir(&project).output().unwrap();
            assert!(output.status.success());
            String::from_utf8(output.stdout).unwrap()
        };
        git(&["init", "-q"]);
        std::fs::write(project.join("a.txt"), "a").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "a"]);
        std::fs::write(project.join("a.txt"), "b").unwrap();
        let before = git(&["status", "--porcelain"]);
        let points = Checkpoints::open(&config, &project).unwrap();
        let point = points.take("s", Some("x")).unwrap();
        std::fs::write(project.join("a.txt"), "c").unwrap();
        points.restore("s", &point.id).unwrap();
        assert_eq!(git(&["status", "--porcelain"]), before);
        assert_eq!(git(&["count-objects"]).split(' ').next(), Some("3"));
        std::fs::remove_dir_all(Path::new(&config).parent().unwrap()).unwrap();
    }

    #[test]
    fn fingerprints_match_the_extension() {
        assert_eq!(fingerprint("chào"), "575adf746c1dffce");
    }
}
