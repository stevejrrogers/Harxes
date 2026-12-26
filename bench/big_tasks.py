"""Tasks on a large project: the source of Harxes itself, at COMMIT.

Each run gets a copy without bench/ and without the git history, already
built, so that the compiler only has to do what an agent's change needs.
`broken` are the replacements (file, old, new) that put a bug in before the
agent starts, `solved` those of a sample solution. `tests` are files the agent
never sees; they are added afterwards and run with `cargo test` and `cargo`'s
arguments. `check` is Python, as in tasks.py.
"""

COMMIT = "19876d4"
BIG = {}


def big(name, prompt, broken=(), solved=(), tests=None, cargo=(), check="", reply=""):
    BIG[name] = dict(prompt=prompt, broken=broken, solved=solved, tests=tests or {},
                     cargo=cargo, check=check, reply=reply)


VALUES = "crates/core-domain/src/domain/value_objects/"
SESSION = "crates/infra-session/src/lib.rs"

KEPT = """            session.created_at = self
                .load(&session.id)
                .map(|r| r.created_at)
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs().to_string())
                        .unwrap_or_default()
                });
"""
LOST = """            session.created_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs().to_string())
                .unwrap_or_default();
"""

big("big-fix-chat-date",
    "Users report that the creation date of an old saved chat jumps to today as soon as they "
    "continue the chat. Find and fix the bug.",
    broken=[(SESSION, KEPT, LOST),
            (SESSION, "        // Callers routinely pass a blank created_at; keep the original stamp\n"
                      "        // (or set one now) instead of blanking it on every save.\n", "")],
    solved=[(SESSION, LOST, KEPT)],
    tests={"crates/infra-session/tests/hidden.rs": '''
use harxes_core_domain::ports::{SessionRecord, SessionStorePort};
use harxes_infra_session::JsonSessionStore;

#[test]
fn the_first_date_stays() {
    let dir = std::env::temp_dir().join(format!("hx-hidden-{}", std::process::id()));
    let store = JsonSessionStore::new(&dir);
    let record = |created: &str| SessionRecord {
        id: "s1".into(), created_at: created.into(), transcript: vec![],
        turn_usage: vec![], title: None, workspace: None,
    };
    store.save(&record("1000")).unwrap();
    store.save(&record("")).unwrap();
    assert_eq!(store.load("s1").unwrap().created_at, "1000");
    let mut fresh = record("");
    fresh.id = "s2".into();
    store.save(&fresh).unwrap();
    assert!(store.load("s2").unwrap().created_at.parse::<u64>().unwrap() > 1_700_000_000);
    std::fs::remove_dir_all(dir).unwrap();
}
'''}, cargo=["-p", "harxes-infra-session"])

big("big-fix-outside-write",
    "The file permissions of a user allow writing to `src/**` only. Still, a write to "
    "`../src/notes.rs`, which is outside the project, was permitted. Find and fix the bug.",
    broken=[(VALUES + "permission.rs", """                if parts.pop().is_none() {
                    escapes += 1;
                }
""", """                parts.pop();
"""),
            (VALUES + "permission.rs", "    let mut escapes = 0usize;\n", ""),
            (VALUES + "permission.rs", """    for _ in 0..escapes {
        out.push_str("../");
    }
""", ""),
            (VALUES + "permission.rs", """lexically. A path that escapes upward keeps
/// a leading `..` so it can never match a same-tree allow glob.
""", """lexically.
""")],
    solved=[(VALUES + "permission.rs", "    let mut parts: Vec<&str> = Vec::new();\n",
             "    let mut parts: Vec<&str> = Vec::new();\n    let mut escapes = 0usize;\n"),
            (VALUES + "permission.rs", "                parts.pop();\n",
             "                if parts.pop().is_none() {\n                    escapes += 1;\n                }\n"),
            (VALUES + "permission.rs", '    out.push_str(&parts.join("/"));\n',
             '    out.push_str(&"../".repeat(escapes));\n    out.push_str(&parts.join("/"));\n')],
    tests={"crates/core-domain/tests/hidden.rs": '''
use harxes_core_domain::domain::value_objects::{FsOp, PermissionPolicy};

#[test]
fn nothing_outside_is_writable() {
    let policy = PermissionPolicy {
        allow_globs: vec!["src/**".into()],
        deny_globs: vec!["src/private/**".into()],
    };
    let writes = |path: &str| policy.permits(FsOp::Write, path);
    for path in ["../src/notes.rs", "../../src/a.rs", "src/../../src/a.rs", "./../src/a.rs",
                 "src/private/a.rs", "src/x/../private/a.rs"] {
        assert!(!writes(path), "{path}");
    }
    for path in ["src/a.rs", "./src/a.rs", "docs/../src/a.rs", "src/x/../a.rs"] {
        assert!(writes(path), "{path}");
    }
}
'''}, cargo=["-p", "harxes-core-domain"])

big("big-read-shortening",
    "How does this project keep the old tool outputs of a long conversation from filling the "
    "requests to the model? Name the function and its file, from how many estimated tokens it "
    "acts, and how many of the newest results always stay whole. Do not change anything.",
    check='''import re
assert "shorten_old_results" in REPLY and "context_window.rs" in REPLY, "wrong place: " + REPLY[:300]
assert re.search(r"40[,._ ]?000|40 ?k", REPLY, re.I), "no limit: " + REPLY[:300]
assert re.search(r"\\\\b(8|eight)\\\\b", REPLY, re.I), "no count: " + REPLY[:300]
assert unchanged(), "changed files"
'''.replace("\\\\", "\\"),
    reply="`shorten_old_results` in context_window.rs acts above 40,000 tokens and keeps the newest 8.")

big("big-feature-question-mark",
    "Let the patterns of the file permissions (allow and deny) use `?` for exactly one character "
    "other than `/`, anywhere in a pattern, also before a final `/**` or `/*`. All other patterns "
    "must keep working as they do now. Add tests.",
    solved=[(VALUES + "permission.rs", '        return path == rest || path.starts_with(&format!("{}/", rest));\n',
             "        return within(rest, path);\n"),
            (VALUES + "permission.rs", "            return &path[..idx] == prefix;\n",
             "            return same(prefix, &path[..idx]);\n"),
            (VALUES + "permission.rs", '    glob == path || path.starts_with(&format!("{}/", glob))\n}\n', '''    within(glob, path)
}

fn one(pattern: char, c: char) -> bool {
    pattern == c || (pattern == '?' && c != '/')
}

fn same(pattern: &str, path: &str) -> bool {
    pattern.chars().count() == path.chars().count()
        && pattern.chars().zip(path.chars()).all(|(p, c)| one(p, c))
}

fn within(pattern: &str, path: &str) -> bool {
    same(pattern, path) || path.match_indices('/').any(|(at, _)| same(pattern, &path[..at]))
}
'''),
            (VALUES + "permission.rs", "return star(glob.as_bytes(), path.as_bytes());",
             "let (glob, path): (Vec<char>, Vec<char>) = (glob.chars().collect(), path.chars().collect());\n"
             "        return star(&glob, &path);"),
            (VALUES + "permission.rs", "fn star(p: &[u8], t: &[u8])", "fn star(p: &[char], t: &[char])"),
            (VALUES + "permission.rs", "        if p[i - 1] == b'*' {\n            dp[i][0]",
             "        if p[i - 1] == '*' {\n            dp[i][0]"),
            (VALUES + "permission.rs", "            if p[i - 1] == b'*' {\n                dp[i][j]",
             "            if p[i - 1] == '*' {\n                dp[i][j]"),
            (VALUES + "permission.rs", "(p[i - 1] == t[j - 1])", "one(p[i - 1], t[j - 1])")],
    tests={"crates/core-domain/tests/hidden.rs": '''
use harxes_core_domain::domain::value_objects::{FsOp, PermissionPolicy};

fn allows(glob: &str, path: &str) -> bool {
    let allow_globs = vec![glob.to_string()];
    PermissionPolicy { allow_globs, deny_globs: vec![] }.permits(FsOp::Write, path)
}

#[test]
fn a_question_mark_is_one_character() {
    for (glob, path) in [("a?.rs", "ab.rs"), ("a?.rs", "a\\u{e9}.rs"), ("src?/**", "src1/x/y.rs"),
                         ("src?/*", "src1/y.rs"), ("*/a?.rs", "x/ab.rs"), ("**/a?.rs", "ab.rs"),
                         ("**/a?.rs", "x/y/ab.rs"), ("v?", "v1")] {
        assert!(allows(glob, path), "{glob} {path}");
    }
    for (glob, path) in [("a?.rs", "a.rs"), ("a?.rs", "abc.rs"), ("a?b", "a/b"), ("*a?b", "xa/b"),
                         ("src?/**", "src/x.rs"), ("src?/**", "src12/x.rs"), ("src?/*", "src1/x/y.rs"),
                         ("v?", "v12/x.rs")] {
        assert!(!allows(glob, path), "{glob} {path}");
    }
    let deny = PermissionPolicy { allow_globs: vec!["**".into(), "*".into()], deny_globs: vec!["key?/**".into()] };
    assert!(!deny.permits(FsOp::Read, "key1/a"));
    assert!(deny.permits(FsOp::Read, "keys12/a"));
}

#[test]
fn the_rest_works_as_before() {
    for (glob, path) in [("src/**", "src/a/b.rs"), ("src/*", "src/a.rs"), ("*.env", "a/b.env"),
                         ("src", "src/a.rs"), ("**/x", "x")] {
        assert!(allows(glob, path), "{glob} {path}");
    }
    for (glob, path) in [("src/**", "srcs/a.rs"), ("src/*", "src/a/b.rs"), ("src", "srcs/a.rs")] {
        assert!(!allows(glob, path), "{glob} {path}");
    }
}
'''}, cargo=["-p", "harxes-core-domain"])

NAMES = ["context_window.rs", "mod.rs"]
big("big-refactor-rename",
    "Rename the function `estimate_tokens` to `approximate_tokens` everywhere in this repository. "
    "Leave no alias behind. Everything must still compile.",
    solved=[(path, "estimate_tokens", "approximate_tokens") for path in
            [VALUES + name for name in NAMES] +
            ["crates/infra-llm/src/providers/openai.rs", "crates/infra-llm/src/providers/anthropic.rs"]],
    check='''import pathlib
text = "".join(p.read_text() for p in pathlib.Path("crates").rglob("*.rs"))
assert "estimate_tokens" not in text, "the old name is still there"
assert text.count("approximate_tokens") >= 10, "not every place was renamed"
''', cargo=["-p", "harxes-core-domain", "-p", "harxes-infra-llm"])
