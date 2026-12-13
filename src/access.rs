//! Operator selection captured on the resident snapshot of each accepted run.
use crate::{Result, residents::Resident, runtime::Backend};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Access {
    #[default]
    Full,
    Ask,
    AutoReview,
    Workspace,
    DontAsk,
    DenyRequests,
    Conversation,
}

impl Access {
    pub fn for_run(r: Option<&Resident>) -> Self {
        r.map(|r| r.access).unwrap_or_default()
    }
    pub fn full(&self) -> bool {
        *self == Self::Full
    }
    pub fn validate(self, backend: Backend) -> Result<()> {
        match (backend, self) {
            (_, Self::Full)
            | (Backend::Codex, Self::Ask | Self::AutoReview | Self::Workspace)
            | (Backend::Claude, Self::DontAsk)
            | (Backend::Antigravity, Self::DenyRequests)
            | (Backend::OpenRouter | Backend::ChatCompletions, Self::Conversation) => Ok(()),
            _ => Err("resident access mode is unavailable for this backend".into()),
        }
    }
    pub fn codex(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Full => ("danger-full-access", "on-request", "user"),
            Self::Ask => ("workspace-write", "on-request", "user"),
            Self::AutoReview => ("workspace-write", "on-request", "auto_review"),
            Self::Workspace => ("workspace-write", "never", "user"),
            _ => unreachable!("validated Codex access"),
        }
    }
    pub fn verify_codex(self, result: &Value) -> Result<()> {
        if self.full() {
            return Ok(());
        }
        let (_, policy, reviewer) = self.codex();
        let sandbox = &result["sandbox"];
        if sandbox["type"] != "workspaceWrite"
            || sandbox["networkAccess"] != false
            || sandbox
                .get("writableRoots")
                .is_some_and(|roots| !roots.as_array().is_some_and(Vec::is_empty))
            || result["approvalPolicy"] != policy
            || !(result["approvalsReviewer"] == reviewer
                || (self == Self::AutoReview && result["approvalsReviewer"] == "guardian_subagent"))
        {
            return Err("Codex did not confirm the requested resident execution policy; no turn was started".into());
        }
        Ok(())
    }
    // Host tools run outside native permission prompts. Both the catalogue and
    // the dispatch path must enforce this, including stale native sessions.
    pub fn offers(self, name: &str) -> bool {
        self.full() || matches!(name, "boxen_history" | "boxen_mailbox" | "boxen_continuity")
    }
    pub fn check(self, name: &str, args: &Value) -> Result<()> {
        if !self.offers(name)
            || (!self.full() && name == "boxen_continuity" && args.get("memory_file").is_some())
        {
            return Err("resident access excludes this host operation".into());
        }
        Ok(())
    }
}

pub fn choices(backend: &str) -> Value {
    use Access::*;
    let modes = [
        (
            Full,
            "Full access",
            "Default backend access and Boxen host tools.",
        ),
        (
            Ask,
            "Ask for approval",
            "Codex workspace write, network off. Escalations go to the user.",
        ),
        (
            AutoReview,
            "Approve for me",
            "Codex workspace write, network off. Codex reviews escalation requests automatically.",
        ),
        (
            Workspace,
            "Workspace · no escalation",
            "Codex workspace write, network off, no approval requests. Reads may extend outside the workspace.",
        ),
        (
            DontAsk,
            "Deny prompts",
            "Claude Code denies requests requiring a prompt. Previously permitted tools remain available.",
        ),
        (
            DenyRequests,
            "Deny requests",
            "Boxen declines Antigravity permission requests. Unprompted operations remain available.",
        ),
        (
            Conversation,
            "Conversation only",
            "Built-in history, inbox and inline continuity. No shell or file tools.",
        ),
    ];
    Value::Array(modes.into_iter().filter(|(mode,_,_)|Backend::parse(backend).is_ok_and(|b|mode.validate(b).is_ok())).map(|(mode,label,detail)|serde_json::json!({"id":mode,"label":label,"detail":detail})).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn workspace_refuses_incomplete_or_expanded_confirmation() {
        let policy = json!({"sandbox":{"type":"workspaceWrite","networkAccess":false,"writableRoots":[]},"approvalPolicy":"on-request","approvalsReviewer":"user"});
        Access::Ask.verify_codex(&policy).unwrap();
        for path in [
            "/sandbox/networkAccess",
            "/sandbox/type",
            "/approvalPolicy",
            "/approvalsReviewer",
        ] {
            let mut invalid = policy.clone();
            *invalid.pointer_mut(path).unwrap() = Value::Null;
            assert!(Access::Ask.verify_codex(&invalid).is_err());
        }
        let mut expanded = policy;
        expanded["sandbox"]["writableRoots"] = json!(["/extra"]);
        assert!(Access::Ask.verify_codex(&expanded).is_err());
    }

    #[test]
    fn local_inference_and_managed_residents_share_the_host_boundary() {
        for backend in [
            "chat-completions:local",
            "openrouter",
            "antigravity",
            "claude",
            "codex",
        ] {
            let catalog = choices(backend);
            let modes = catalog.as_array().unwrap();
            assert!(modes.len() > 1);
            for choice in modes {
                let mode: Access = serde_json::from_value(choice["id"].clone()).unwrap();
                mode.validate(Backend::parse(backend).unwrap()).unwrap();
                mode.check(
                    "boxen_continuity",
                    &json!({"action":"write","memory":"note"}),
                )
                .unwrap();
                if !mode.full() {
                    assert!(
                        mode.check(
                            "boxen_continuity",
                            &json!({"action":"write","memory_file":"file"})
                        )
                        .is_err()
                    );
                    for name in [
                        "boxen_work",
                        "boxen_thread_request",
                        "boxen_read",
                        "boxen_shell",
                        "boxen_schedule",
                        "future_tool",
                    ] {
                        assert!(mode.check(name, &json!({})).is_err());
                    }
                }
            }
        }
    }
}
