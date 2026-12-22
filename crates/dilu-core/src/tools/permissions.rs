use super::{AuthorizationDecision, ToolAction, ToolAuthorizer};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermissionTier {
    ReadOnly,
    WorkspaceWrite,
    CommandExecution,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AccessClass {
    Read,
    Write,
    Execute,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ApplicationAuthorizer {
    tier: PermissionTier,
}

impl ApplicationAuthorizer {
    pub const fn new(tier: PermissionTier) -> Self {
        Self { tier }
    }

    pub const fn tier(&self) -> PermissionTier {
        self.tier
    }
}

impl Default for ApplicationAuthorizer {
    fn default() -> Self {
        Self::new(PermissionTier::ReadOnly)
    }
}

impl ToolAuthorizer for ApplicationAuthorizer {
    fn authorize(&self, action: &ToolAction) -> AuthorizationDecision {
        let class = access_class(action);
        let allowed = match self.tier {
            PermissionTier::ReadOnly => class == AccessClass::Read,
            PermissionTier::WorkspaceWrite => class != AccessClass::Execute,
            PermissionTier::CommandExecution => true,
        };
        if allowed {
            AuthorizationDecision::Allowed
        } else {
            AuthorizationDecision::Denied
        }
    }
}

fn access_class(action: &ToolAction) -> AccessClass {
    match action {
        ToolAction::ReadFile { .. }
        | ToolAction::SearchFiles { .. }
        | ToolAction::ReadBackgroundTasks
        | ToolAction::ReadContextControl => AccessClass::Read,
        ToolAction::WriteFile { .. } | ToolAction::EditFile { .. } => AccessClass::Write,
        ToolAction::RunCommand { .. } | ToolAction::WebSearch { .. } => AccessClass::Execute,
    }
}
