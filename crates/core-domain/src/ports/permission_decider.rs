//! Driven port: lets an external caller decide whether a risky operation
//! (writing outside the allow list, or running a dangerous shell command)
//! may proceed. The CLI wires this to an interactive allow/deny prompt.

/// Returns whether an operation should be allowed.
/// The user's word on a proposed change to a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Refused,
    Accepted,
    /// Accepted with this as the file's new contents.
    Revised(String),
}

pub trait PermissionDecider: Send + Sync {
    /// Called when a file mutation requires approval.
    fn decide_write(&self, path: &str) -> bool;
    /// Called before a proposed edit; implementations can show the preview.
    fn decide_write_with_preview(&self, path: &str, _preview: &str) -> bool {
        self.decide_write(path)
    }
    /// Like [`Self::decide_write_with_preview`], for `operation` "edit" or
    /// "write", where the user may also change what is written.
    fn decide_change(&self, _operation: &str, path: &str, preview: &str) -> Verdict {
        if self.decide_write_with_preview(path, preview) {
            Verdict::Accepted
        } else {
            Verdict::Refused
        }
    }
    /// Called before running a command flagged as potentially dangerous.
    fn decide_bash(&self, command: &str) -> bool;
    /// How to try a command before asking about it. None to ask right away, or
    /// when it needs no approval at all.
    fn sandbox(&self, _command: &str) -> Option<super::SandboxAccess> {
        None
    }
    /// Whether a command in the sandbox may connect to `host`, which includes
    /// the port unless it is the usual one.
    fn decide_host(&self, _host: &str) -> bool {
        false
    }
    /// Called before an external tool (MCP, web) runs. Refused unless the
    /// caller knows how to ask.
    fn decide_tool(&self, _approval: &super::ToolApproval) -> bool {
        false
    }
}
