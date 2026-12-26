//! What running models without another program takes: the engine
//! (llama.cpp's `llama-server`) and model files, both in Harxes' own folder.
//! Nothing is downloaded before the user has seen what and how large.

use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

const RELEASES: &str = "https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=5";
const MODELS: &str = "https://huggingface.co";
/// Names another engine to use, such as one the user built.
pub const ENGINE: &str = "HARXES_LLAMA_SERVER";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub name: String,
    pub url: String,
    pub size: u64,
    sha256: String,
}

impl Download {
    pub fn describe(&self) -> String {
        format!("{} ({}) from {}", self.name, size(self.size), self.url)
    }
}

pub fn size(bytes: u64) -> String {
    match bytes as f64 / 1e6 {
        megabytes if megabytes >= 1000.0 => format!("{:.1} GB", megabytes / 1000.0),
        megabytes => format!("{megabytes:.0} MB"),
    }
}

pub fn models_folder(home: &Path) -> PathBuf {
    home.join("models")
}

fn engine_folder(home: &Path) -> PathBuf {
    home.join("engine")
}

/// The engine: the one the user names, our own, or one that is installed.
pub fn engine(home: &Path) -> Option<PathBuf> {
    let program = if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    };
    let named = std::env::var_os(ENGINE).map(PathBuf::from);
    let own = find(&engine_folder(home), program, 3);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let installed = std::env::split_paths(&path).map(|folder| folder.join(program));
    named
        .into_iter()
        .chain(own)
        .chain(installed)
        .find(|file| file.is_file())
}

fn find(folder: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    let direct = folder.join(name);
    if direct.is_file() {
        return Some(direct);
    }
    if depth == 0 {
        return None;
    }
    let entries = std::fs::read_dir(folder).ok()?.flatten();
    let mut folders: Vec<_> = entries.map(|entry| entry.path()).collect();
    folders.sort();
    folders.iter().find_map(|one| find(one, name, depth - 1))
}

/// The user's models by name, with their files.
pub fn models(home: &Path) -> Vec<(String, PathBuf)> {
    let entries = std::fs::read_dir(models_folder(home)).into_iter().flatten();
    let mut all: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|file| file.extension().is_some_and(|kind| kind == "gguf"))
        .filter_map(|file| Some((file.file_stem()?.to_str()?.to_string(), file)))
        .collect();
    all.sort();
    all
}

/// Take in a model file the user already has. It is linked where that is
/// possible, so it takes no more room and stays when the other is deleted.
pub fn add(home: &Path, file: &Path) -> Result<String, String> {
    let failed = |error: std::io::Error| format!("{}: {error}", file.display());
    let mut start = [0u8; 4];
    let mut opened = std::fs::File::open(file).map_err(failed)?;
    std::io::Read::read_exact(&mut opened, &mut start).map_err(failed)?;
    if &start != b"GGUF" {
        return Err(format!("{} is not a GGUF model file", file.display()));
    }
    let name = file.file_stem().and_then(|name| name.to_str());
    let name = name.ok_or("the file name cannot be read")?;
    let folder = models_folder(home);
    std::fs::create_dir_all(&folder).map_err(failed)?;
    let to = folder.join(format!("{name}.gguf"));
    if to.exists() {
        return Err(format!("there is already a model {name}"));
    }
    // A link to a link would break along with it.
    let real = file.canonicalize().map_err(failed)?;
    std::fs::hard_link(&real, &to)
        .or_else(|_| std::fs::copy(&real, &to).map(drop))
        .map_err(failed)?;
    Ok(name.to_string())
}

pub fn remove(home: &Path, name: &str) -> Result<(), String> {
    let found = models(home).into_iter().find(|(known, _)| known == name);
    let (_, file) = found.ok_or_else(|| format!("there is no model {name}"))?;
    std::fs::remove_file(file).map_err(|error| error.to_string())
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("harxes")
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
        .unwrap_or_default()
}

async fn read(url: &str) -> Result<Value, String> {
    let failed = |error: reqwest::Error| format!("could not look it up: {error}");
    let reply = http().get(url).send().await.map_err(failed)?;
    let reply = reply.error_for_status().map_err(failed)?;
    reply.json().await.map_err(failed)
}

/// The newest engine for this computer.
pub async fn engine_download() -> Result<Download, String> {
    let kind = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "bin-macos-arm64.tar.gz",
        ("linux", "x86_64") => "bin-ubuntu-x64.tar.gz",
        ("linux", "aarch64") => "bin-ubuntu-arm64.tar.gz",
        _ => {
            return Err(format!(
                "there is no ready engine for this computer; install llama.cpp, or name its llama-server in {ENGINE}"
            ))
        }
    };
    pick_engine(&read(RELEASES).await?, kind).ok_or("no engine was found to download".into())
}

/// Releases appear before their files do, so the first may have none.
fn pick_engine(releases: &Value, kind: &str) -> Option<Download> {
    let assets = releases.as_array()?.iter();
    let mut assets = assets.filter_map(|one| one["assets"].as_array()).flatten();
    let found = assets.find(|one| {
        let name = one["name"].as_str();
        name.is_some_and(|name| name.ends_with(kind))
    })?;
    let url = found["browser_download_url"].as_str()?;
    url.starts_with("https://github.com/").then_some(())?;
    Some(Download {
        name: plain_name(found["name"].as_str()?)?,
        url: url.to_string(),
        size: found["size"].as_u64()?,
        sha256: found["digest"].as_str()?.strip_prefix("sha256:")?.into(),
    })
}

/// A model on Hugging Face: `owner/name`, and which of its files if the usual
/// one is not wanted.
pub async fn model_download(repository: &str, file: Option<&str>) -> Result<Download, String> {
    let good = |c: char| c.is_ascii_alphanumeric() || "-_./".contains(c);
    if repository.split('/').count() != 2
        || !repository.chars().all(good)
        || repository.contains("..")
    {
        return Err("name the model as OWNER/NAME, as on huggingface.co".into());
    }
    let list = read(&format!(
        "{MODELS}/api/models/{repository}/tree/main?recursive=true"
    ))
    .await?;
    pick_model(&list, repository, file)
}

fn pick_model(list: &Value, repository: &str, file: Option<&str>) -> Result<Download, String> {
    let files: Vec<Download> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|one| {
            let path = one["path"].as_str()?;
            let name = plain_name(path.rsplit('/').next()?)?;
            // Not a model of its own, or only a part of one.
            const HELPERS: [&str; 5] = ["mmproj", "-of-0", "eagle", "dflash", "mtp-"];
            let part = HELPERS.iter().any(|kind| name.contains(kind));
            (name.ends_with(".gguf") && !part).then_some(())?;
            Some(Download {
                url: format!("{MODELS}/{repository}/resolve/main/{path}"),
                size: one["lfs"]["size"].as_u64()?,
                sha256: one["lfs"]["oid"].as_str()?.to_string(),
                name,
            })
        })
        .collect();
    let names = || {
        let names = files
            .iter()
            .map(|one| format!("  {} ({})", one.name, size(one.size)));
        names.collect::<Vec<_>>().join("\n")
    };
    if files.is_empty() {
        return Err(format!("{repository} has no GGUF model file"));
    }
    // The usual balance of size and quality comes first.
    let usual = ["q4_k_m", "q4_k_s", "q4_k_xl", ".gguf"].map(String::from);
    let wanted = file.map_or(usual.to_vec(), |file| vec![file.to_lowercase()]);
    let only = wanted.iter().find_map(|wanted| {
        let matching = |one: &&Download| one.name.to_lowercase().contains(wanted.as_str());
        let mut matching = files.iter().filter(matching);
        let first = matching.next()?;
        matching.next().is_none().then_some(first)
    });
    let ask = || format!("add which of its files you want:\n{}", names());
    only.cloned().ok_or_else(ask)
}

/// A file name that cannot lead to another folder.
fn plain_name(name: &str) -> Option<String> {
    let good = |c: char| c.is_ascii_alphanumeric() || "-_.+".contains(c);
    (!name.is_empty() && !name.starts_with('.') && name.chars().all(good)).then(|| name.into())
}

/// Fetch to `to`, which appears only once the whole file is there and is what
/// its publisher says it is. `progress` gets the bytes so far. What arrived
/// before the connection was lost is kept, and the next try goes on from it.
async fn fetch(what: &Download, to: &Path, progress: impl Fn(u64)) -> Result<(), String> {
    const TRIES: u32 = 5;
    let io = |error: std::io::Error| error.to_string();
    // Named after the content, so that parts of two files never mix.
    let mark: String = what.sha256.chars().take(12).collect();
    let part = to.with_file_name(format!("{}.{mark}.part", what.name));
    if let Some(folder) = to.parent() {
        std::fs::create_dir_all(folder).map_err(io)?;
    }
    let mut tries = 0;
    loop {
        let before = std::fs::metadata(&part).map_or(0, |part| part.len());
        let Err(error) = more(what, &part, &progress).await else {
            break;
        };
        let after = std::fs::metadata(&part).map_or(0, |part| part.len());
        // Only tries in a row that bring nothing count.
        tries = if after > before { 0 } else { tries + 1 };
        if tries >= TRIES {
            return Err(format!("{error}. Try again to go on from here"));
        }
        tokio::time::sleep(std::time::Duration::from_millis(300 << tries)).await;
    }
    let (file, wanted) = (part.clone(), what.sha256.to_lowercase());
    let same = tokio::task::spawn_blocking(move || Ok(hash(&file)? == wanted))
        .await
        .map_err(|error| error.to_string())?
        .map_err(io)?;
    if !same {
        let _ = std::fs::remove_file(&part);
        return Err("the download is damaged or not the announced file".into());
    }
    std::fs::rename(&part, to).map_err(io)
}

/// Add to `part` until it is as long as announced.
async fn more(what: &Download, part: &Path, progress: impl Fn(u64)) -> Result<(), String> {
    let io = |error: std::io::Error| error.to_string();
    let net = |error: reqwest::Error| format!("the download was cut off: {}", error.without_url());
    let mut got = std::fs::metadata(part).map_or(0, |part| part.len());
    if got == what.size {
        return Ok(());
    }
    let mut request = http().get(&what.url);
    if got > 0 {
        request = request.header("range", format!("bytes={got}-"));
    }
    let reply = request.send().await.map_err(net)?;
    let mut reply = reply.error_for_status().map_err(net)?;
    let goes_on = reply.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    if !goes_on {
        got = 0;
    }
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(goes_on)
        .truncate(!goes_on)
        .open(part)
        .await
        .map_err(io)?;
    let done = async {
        while let Some(bytes) = reply.chunk().await.map_err(net)? {
            got += bytes.len() as u64;
            if got > what.size {
                // Not the file that was announced; the hash will say so.
                break;
            }
            file.write_all(&bytes).await.map_err(io)?;
            progress(got);
        }
        Ok(())
    }
    .await;
    file.flush().await.map_err(io)?;
    match done {
        Ok(()) if got < what.size => Err("the download was cut off".into()),
        done => done,
    }
}

fn hash(file: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(file)?;
    let mut hash = Sha256::new();
    let mut bytes = vec![0; 1 << 20];
    loop {
        match std::io::Read::read(&mut file, &mut bytes)? {
            0 => break,
            read => hash.update(&bytes[..read]),
        }
    }
    let hash = hash.finalize();
    Ok(hash.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub async fn fetch_model(
    home: &Path,
    what: &Download,
    progress: impl Fn(u64),
) -> Result<String, String> {
    let to = models_folder(home).join(&what.name);
    if to.exists() {
        return Err(format!("{} is already here", what.name));
    }
    fetch(what, &to, progress).await?;
    Ok(what.name.trim_end_matches(".gguf").to_string())
}

pub async fn fetch_engine(
    home: &Path,
    what: &Download,
    progress: impl Fn(u64),
) -> Result<(), String> {
    let folder = engine_folder(home);
    let archive = folder.join(&what.name);
    fetch(what, &archive, progress).await?;
    let unpacked = unpack(&folder, &archive);
    let _ = std::fs::remove_file(&archive);
    unpacked
}

/// Put the engine in `current`, and the one before away only once the new one
/// is complete.
fn unpack(folder: &Path, archive: &Path) -> Result<(), String> {
    let io = |error: std::io::Error| error.to_string();
    let (new, current) = (folder.join("new"), folder.join("current"));
    if new.exists() {
        std::fs::remove_dir_all(&new).map_err(io)?;
    }
    std::fs::create_dir_all(&new).map_err(io)?;
    let done = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(&new)
        .output()
        .map_err(io)?;
    if !done.status.success() || find(&new, "llama-server", 3).is_none() {
        let _ = std::fs::remove_dir_all(&new);
        return Err("the engine could not be unpacked".into());
    }
    if current.exists() {
        std::fs::remove_dir_all(&current).map_err(io)?;
    }
    std::fs::rename(&new, &current).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn home(name: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("hx-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    #[test]
    fn the_right_files_are_offered() {
        let asset = |name: &str, url: &str| json!({ "name": name, "size": 5, "digest": "sha256:ab", "browser_download_url": url });
        let good = "https://github.com/x/a-bin-macos-arm64.tar.gz";
        let releases = json!([
            { "assets": [] },
            { "assets": [asset("a-bin-ubuntu-x64.tar.gz", good), asset("a-bin-macos-arm64.tar.gz", good)] }
        ]);
        let found = pick_engine(&releases, "macos-arm64.tar.gz").unwrap();
        assert_eq!(found.name, "a-bin-macos-arm64.tar.gz");
        let elsewhere = json!([{ "assets": [asset("a-macos", "https://example.com/a")] }]);
        assert_eq!(pick_engine(&elsewhere, "macos"), None);

        let file = |path: &str| json!({ "path": path, "lfs": { "oid": "ab", "size": 9 } });
        let list = json!([
            file("m-Q4_K_M.gguf"),
            file("m-Q8_0.gguf"),
            file("mmproj-Q4_K_M.gguf"),
            file("sub/m-Q4_K_M-00001-of-00002.gguf"),
            file("README.md")
        ]);
        assert_eq!(
            pick_model(&list, "a/b", None).unwrap().name,
            "m-Q4_K_M.gguf"
        );
        assert_eq!(
            pick_model(&list, "a/b", Some("q8")).unwrap().name,
            "m-Q8_0.gguf"
        );
        let error = pick_model(&list, "a/b", Some("Q2")).unwrap_err();
        assert!(error.contains("m-Q8_0.gguf"), "{error}");
        assert!(pick_model(&json!([]), "a/b", None).is_err());
        assert_eq!(plain_name("../x"), None);
    }

    #[test]
    fn an_added_model_outlives_the_file_it_came_from() {
        let home = home("add");
        let given = home.join("tiny.gguf");
        std::fs::write(&given, "GGUF and more").unwrap();
        assert_eq!(add(&home, &given).unwrap(), "tiny");
        assert!(add(&home, &given).is_err());
        std::fs::remove_file(&given).unwrap();
        assert_eq!(models(&home)[0].0, "tiny");
        assert!(models(&home)[0].1.is_file());
        remove(&home, "tiny").unwrap();
        assert!(models(&home).is_empty());
        std::fs::write(&given, "text").unwrap();
        assert!(add(&home, &given).unwrap_err().contains("not a GGUF"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn only_the_announced_file_is_kept() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/m", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = std::io::Read::read(&mut stream, &mut [0; 2048]);
                let reply =
                    "HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nhello";
                let _ = std::io::Write::write_all(&mut stream, reply.as_bytes());
            }
        });
        let home = home("fetch");
        let mut what = Download {
            name: "m.gguf".into(),
            url,
            size: 5,
            sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".into(),
        };
        assert_eq!(fetch_model(&home, &what, |_| {}).await.unwrap(), "m");
        assert_eq!(models(&home).len(), 1);
        remove(&home, "m").unwrap();
        what.sha256 = "00".into();
        let error = fetch_model(&home, &what, |_| {}).await.unwrap_err();
        assert!(error.contains("damaged"), "{error}");
        what.size = 3;
        assert!(fetch_model(&home, &what, |_| {}).await.is_err());
        assert_eq!(std::fs::read_dir(models_folder(&home)).unwrap().count(), 0);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn a_cut_download_goes_on_where_it_stopped() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/m", listener.local_addr().unwrap());
        let asked = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for mut stream in listener.incoming().flatten().take(2) {
                let mut bytes = [0; 2048];
                let length = std::io::Read::read(&mut stream, &mut bytes).unwrap();
                asked.push(String::from_utf8_lossy(&bytes[..length]).to_lowercase());
                // The first promises five bytes and hangs up after two.
                let reply = match asked.len() {
                    1 => "HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nhe",
                    _ => "HTTP/1.1 206 Partial Content\r\ncontent-length: 3\r\n\r\nllo",
                };
                std::io::Write::write_all(&mut stream, reply.as_bytes()).unwrap();
            }
            asked
        });
        let home = home("resume");
        let what = Download {
            name: "m.gguf".into(),
            url,
            size: 5,
            sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".into(),
        };
        fetch_model(&home, &what, |_| {}).await.unwrap();
        let asked = asked.join().unwrap();
        assert!(!asked[0].contains("range:"), "{}", asked[0]);
        assert!(asked[1].contains("range: bytes=2-"), "{}", asked[1]);
        assert_eq!(std::fs::read(&models(&home)[0].1).unwrap(), b"hello");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_broken_engine_leaves_the_old_one() {
        let home = home("engine");
        let folder = engine_folder(&home);
        let source = home.join("source/llama-b1");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(source.join("llama-server"), "x").unwrap();
        let archive = folder.join("a.tar.gz");
        let mut tar = std::process::Command::new("tar");
        tar.arg("-czf").arg(&archive).arg("-C");
        tar.arg(home.join("source")).arg("llama-b1");
        assert!(tar.status().unwrap().success());
        unpack(&folder, &archive).unwrap();
        let ours = folder.join("current/llama-b1/llama-server");
        assert_eq!(find(&folder, "llama-server", 3), Some(ours.clone()));
        std::fs::write(&archive, "broken").unwrap();
        assert!(unpack(&folder, &archive).is_err());
        assert!(ours.is_file());
        std::fs::remove_dir_all(home).unwrap();
    }
}
