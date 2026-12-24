//! How reads and file lists are worded for the model, for every engine.

use harxes_core_domain::ports::FileList;

/// Whether a path names an image a model can look at.
pub fn is_image(path: &str) -> bool {
    let extension = path.trim().rsplit_once('.').map(|(_, extension)| extension);
    extension.is_some_and(|extension| {
        ["png", "jpg", "jpeg", "gif", "webp"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

/// `limit` lines of a file from line `offset` (counting from 1). A part of a
/// longer file says which part it is.
pub fn file_part(content: String, offset: usize, limit: usize) -> String {
    let total = content.lines().count();
    if offset == 1 && total <= limit {
        return content;
    }
    if offset > total {
        return format!("read error: line {offset} is past the end ({total} lines)");
    }
    let part: Vec<&str> = content.lines().skip(offset - 1).take(limit).collect();
    let last = offset - 1 + part.len();
    let mut out = format!("[lines {offset}-{last} of {total}");
    if last < total {
        out.push_str(&format!("; continue with offset {}", last + 1));
    }
    out.push_str("]\n");
    out.push_str(&part.join("\n"));
    out
}

pub fn file_list(list: FileList) -> String {
    let mut out = if list.paths.is_empty() {
        "No files match.".to_string()
    } else {
        list.paths.join("\n")
    };
    if list.truncated {
        out.push_str("\nThe list is incomplete; use a narrower pattern.");
    }
    out
}
