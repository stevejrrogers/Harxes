//! Driven port: lets an external caller decide whether a risky operation
//! (writing outside the allow list, or running a dangerous shell command)
//! may proceed. The CLI wires this to an interactive allow/deny prompt.

/// Returns whether an operation should be allowed.
pub trait PermissionDecider: Send + Sync {
    /// Called when a file mutation requires approval.
    fn decide_write(&self, path: &str) -> bool;
    /// Called before a proposed edit; implementations can show the preview.
    fn decide_write_with_preview(&self, path: &str, _preview: &str) -> bool {
        self.decide_write(path)
    }
    /// Called before running a command flagged as potentially dangerous.
    fn decide_bash(&self, command: &str) -> bool;
    /// How to try a command before asking about it. None to ask right away, or
    /// when it needs no approval at all.
    fn sandbox(&self, _command: &str) -> Option<super::SandboxAccess> {
        None
    }
    /// Called before an external tool (MCP, web) runs. Refused unless the
    /// caller knows how to ask.
    fn decide_tool(&self, _approval: &super::ToolApproval) -> bool {
        false
    }
}
