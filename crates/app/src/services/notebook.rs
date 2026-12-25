//! Jupyter notebooks as plain text, so that they are read and edited like any
//! other file. A cell starts with a line such as `# %% [code] 3`; its number
//! ties it to the cell in the file, whose outputs and metadata are kept.

use std::borrow::Cow;

use serde_json::{json, Map, Value};

const MARK: &str = "# %% [";
const OUTPUT: &str = "output";
const LONGEST_OUTPUT: usize = 2_000;

pub fn is_notebook(path: &str) -> bool {
    path.trim().to_lowercase().ends_with(".ipynb")
}

/// What the model reads for a file: its content, or a notebook's cells.
pub fn shown(path: &str, content: String) -> String {
    if !is_notebook(path) {
        return content;
    }
    match serde_json::from_str(&content) {
        Ok(book) => to_text(&book, true),
        Err(_) => content,
    }
}

/// Replace exact text in a file or, for a notebook, in what is shown of it.
pub fn patched(path: &str, original: &str, old: &str, new: &str) -> Result<String, String> {
    let patch = super::file_edit::apply_exact_patch;
    if !is_notebook(path) {
        return patch(original, old, new);
    }
    let book: Value =
        serde_json::from_str(original).map_err(|error| format!("not a notebook: {error}"))?;
    let text = to_text(&book, true);
    // Outputs are shown but cannot be edited.
    if new.contains("# %% [output]") && !old.contains("# %% [output]") {
        return Err("outputs come from running the notebook; they cannot be added".into());
    }
    from_text(book, &patch(&text, old, new)?)
}

/// The file for what the model wrote: notebooks may be given as cells.
pub fn written<'a>(
    path: &str,
    original: Option<&str>,
    content: &'a str,
) -> Result<Cow<'a, str>, String> {
    if !is_notebook(path) || serde_json::from_str::<Map<String, Value>>(content).is_ok() {
        return Ok(Cow::Borrowed(content));
    }
    let blank = json!({ "cells": [], "metadata": {}, "nbformat": 4, "nbformat_minor": 5 });
    let book = original.and_then(|text| serde_json::from_str(text).ok());
    from_text(book.unwrap_or(blank), content).map(Cow::Owned)
}

/// Text that a notebook keeps as one string or as a list of lines.
fn joined(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(lines) => lines.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

fn cells(book: &Value) -> &[Value] {
    book["cells"].as_array().map_or(&[], Vec::as_slice)
}

fn to_text(book: &Value, outputs: bool) -> String {
    let mut out = String::new();
    for (index, cell) in cells(book).iter().enumerate() {
        let kind = cell["cell_type"].as_str().unwrap_or("raw");
        out.push_str(&format!("{MARK}{kind}] {}\n", index + 1));
        out.push_str(&joined(&cell["source"]));
        out.push('\n');
        let said = cell["outputs"].as_array().into_iter().flatten().map(output);
        let said = said.collect::<Vec<_>>().join("\n");
        if outputs && !said.trim().is_empty() {
            let mut short: String = said.trim_end().chars().take(LONGEST_OUTPUT).collect();
            if short.len() < said.trim_end().len() {
                short.push_str("\n[output cut short]");
            }
            out.push_str(&format!("{MARK}{OUTPUT}]\n{short}\n"));
        }
    }
    out
}

fn output(value: &Value) -> String {
    if let Some(name) = value["ename"].as_str() {
        return format!("{name}: {}", value["evalue"].as_str().unwrap_or_default());
    }
    if !value["text"].is_null() {
        return joined(&value["text"]);
    }
    let Some(data) = value["data"].as_object() else {
        return String::new();
    };
    match data.get("text/plain") {
        Some(text) => joined(text),
        None => format!("[{}]", data.keys().cloned().collect::<Vec<_>>().join(", ")),
    }
}

/// The start of a cell: its kind, and its number in the file if it was there.
fn mark(line: &str) -> Option<(&str, Option<usize>)> {
    let (kind, number) = line.strip_prefix(MARK)?.split_once(']')?;
    let known = ["code", "markdown", "raw", OUTPUT].contains(&kind);
    known.then(|| (kind, number.trim().parse().ok()))
}

fn from_text(mut book: Value, text: &str) -> Result<String, String> {
    let old = cells(&book).to_vec();
    // A cell whose own text looks like the start of another would be split.
    let unclear = |cell: &Value| {
        joined(&cell["source"])
            .split('\n')
            .any(|l| mark(l).is_some())
    };
    if old.iter().any(unclear) {
        return Err(
            "a cell contains a line like `# %% [code]`, so it cannot be edited here".into(),
        );
    }
    let mut parts: Vec<(&str, Option<usize>, Vec<&str>)> = Vec::new();
    for line in text.strip_suffix('\n').unwrap_or(text).split('\n') {
        match (mark(line), parts.last_mut()) {
            (Some((kind, number)), _) => parts.push((kind, number, Vec::new())),
            (None, Some((_, _, lines))) => lines.push(line),
            (None, None) if line.trim().is_empty() => {}
            (None, None) => {
                return Err("start each cell with a line `# %% [code]` or `# %% [markdown]`".into())
            }
        }
    }
    let ids = book["nbformat"].as_u64() > Some(4)
        || (book["nbformat"] == 4 && book["nbformat_minor"].as_u64() >= Some(5));
    let mut used = vec![false; old.len()];
    let mut made = Vec::new();
    for (kind, number, lines) in parts {
        if kind == OUTPUT {
            continue;
        }
        let source = lines.join("\n");
        let place = number.and_then(|number| number.checked_sub(1));
        let place = place.filter(|place| used.get(*place) == Some(&false));
        let mut cell = match place {
            Some(place) => {
                used[place] = true;
                old[place].clone()
            }
            None => {
                let mut cell = json!({ "cell_type": kind, "metadata": {} });
                if ids {
                    let taken = |id: &str| old.iter().chain(&made).any(|one| one["id"] == id);
                    let mut names = (1..).map(|number| format!("harxes-{number}"));
                    cell["id"] = names.find(|id| !taken(id)).into();
                }
                cell
            }
        };
        let changed =
            place.is_none() || cell["cell_type"] != kind || joined(&cell["source"]) != source;
        if changed {
            cell["cell_type"] = kind.into();
            cell["source"] = source.split_inclusive('\n').collect::<Vec<_>>().into();
            // What it printed was for the old code.
            if let Some(cell) = cell.as_object_mut() {
                if kind == "code" {
                    cell.insert("outputs".into(), json!([]));
                    cell.insert("execution_count".into(), Value::Null);
                } else {
                    cell.remove("outputs");
                    cell.remove("execution_count");
                }
            }
        }
        made.push(cell);
    }
    book["cells"] = made.into();
    // As Jupyter writes it: one space, and a new line at the end.
    let mut bytes = Vec::new();
    let format = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut writer = serde_json::Serializer::with_formatter(&mut bytes, format);
    serde::Serialize::serialize(&book, &mut writer).map_err(|error| error.to_string())?;
    let text = String::from_utf8(bytes).map_err(|error| error.to_string())?;
    Ok(text + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> String {
        json!({
            "cells": [
                { "cell_type": "markdown", "id": "a", "metadata": {}, "source": ["# Title\n", "text"] },
                { "cell_type": "code", "id": "b", "metadata": {"tags": ["x"]}, "execution_count": 4,
                  "source": "x = 1\n\n", "outputs": [{"output_type": "stream", "name": "stdout", "text": ["one\n"]}] },
                { "cell_type": "code", "id": "c", "metadata": {}, "execution_count": 5, "source": ["y = 2"],
                  "outputs": [{"output_type": "display_data", "metadata": {}, "data": {"image/png": "AAAA"}}] }
            ],
            "metadata": {}, "nbformat": 4, "nbformat_minor": 5
        })
        .to_string()
    }

    #[test]
    fn an_edit_changes_one_cell_and_keeps_the_rest() {
        let text = shown("a.ipynb", book());
        assert!(text.contains("# %% [output]\none"), "{text}");
        assert!(text.contains("[image/png]") && !text.contains("AAAA"));
        let new = patched("a.ipynb", &book(), "y = 2", "y = 3\nprint(y)").unwrap();
        let (before, after): (Value, Value) = (
            serde_json::from_str(&book()).unwrap(),
            serde_json::from_str(&new).unwrap(),
        );
        assert_eq!(after["cells"][0], before["cells"][0]);
        assert_eq!(after["cells"][1], before["cells"][1]);
        assert_eq!(after["cells"][2]["source"], json!(["y = 3\n", "print(y)"]));
        assert_eq!(after["cells"][2]["outputs"], json!([]));
        assert_eq!(after["cells"][2]["id"], "c");
    }

    #[test]
    fn cells_are_added_and_removed() {
        let add = "# Title\ntext\n# %% [code]\nimport os";
        let new = patched("a.ipynb", &book(), "# Title\ntext", add).unwrap();
        let new: Value = serde_json::from_str(&new).unwrap();
        assert_eq!(new["cells"].as_array().unwrap().len(), 4);
        assert_eq!(new["cells"][1]["id"], "harxes-1");
        assert_eq!(new["cells"][2]["execution_count"], 4);
        let gone = patched("a.ipynb", &book(), "# %% [markdown] 1\n# Title\ntext\n", "").unwrap();
        let gone: Value = serde_json::from_str(&gone).unwrap();
        assert_eq!(gone["cells"][0]["id"], "b");
        assert_eq!(gone["cells"][0]["execution_count"], 4);
    }

    #[test]
    fn a_new_notebook_is_written_as_cells() {
        let new = written(
            "n.ipynb",
            None,
            "# %% [markdown]\n# Hi\n# %% [code]\n1 + 1\n",
        )
        .unwrap();
        let new: Value = serde_json::from_str(&new).unwrap();
        assert_eq!(new["cells"][1]["source"], json!(["1 + 1"]));
        assert_ne!(new["cells"][0]["id"], new["cells"][1]["id"]);
        assert!(written("n.ipynb", None, "no cells").is_err());
        assert_eq!(written("n.txt", None, "as is").unwrap(), "as is");
    }

    #[test]
    fn unclear_cells_are_refused() {
        let text = json!({ "cells": [{ "cell_type": "code", "source": "# %% [code]\nx" }], "nbformat": 4 });
        assert!(patched("a.ipynb", &text.to_string(), "x", "y").is_err());
    }
}
