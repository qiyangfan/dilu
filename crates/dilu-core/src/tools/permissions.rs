use std::str::FromStr;

use super::{AuthorizationDecision, ToolAction, ToolAuthorizer};
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PermissionTier {
    ReadOnly,
    WorkspaceWrite,
    CommandExecution,
}

impl FromStr for PermissionTier {
    /// 只接受 schema enum 里的三个 wire 名；其他串一律解析失败，
    /// 由调用方决定 fail closed 形态（门面返回 None / execute 返回类型化错误）。
    type Err = ();

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "read_only" => Ok(Self::ReadOnly),
            "workspace_write" => Ok(Self::WorkspaceWrite),
            "command_execution" => Ok(Self::CommandExecution),
            _ => Err(()),
        }
    }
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

    fn tier(&self) -> PermissionTier {
        self.tier
    }
}

fn access_class(action: &ToolAction) -> AccessClass {
    match action {
        ToolAction::ReadFile { .. }
        | ToolAction::SearchFiles { .. }
        | ToolAction::ReadBackgroundTasks
        | ToolAction::ReadContextControl => AccessClass::Read,
        ToolAction::WriteFile { .. } | ToolAction::EditFile { .. } => AccessClass::Write,
        // 删除改变用户资产、恢复向工作区取回文件：均按执行类审批，只读/写档不得调用
        // （recycle-bin-delete D3，权限只减不增）。
        ToolAction::DeleteFile { .. } | ToolAction::RestoreFile { .. } => AccessClass::Execute,
        ToolAction::RunCommand { .. } | ToolAction::WebSearch { .. }
        // MCP 服务器可执行任意操作，按执行类审批，不降级为只读（mcp-client D0）。
        // 委托子代理同型：子代理可携带工具任意执行，按执行类审批（subagent D0）。
        // 插件启停改变模型可见能力面，同按执行类审批（plugin-manager D0）。
        // code_mode 入口可批量驱动工具面，同按执行类审批（P2-5）。
        | ToolAction::McpCall { .. }
        | ToolAction::Delegate { .. }
        | ToolAction::ManagePlugins
        | ToolAction::RunCodeMode => AccessClass::Execute,
    }
}

impl PermissionTier {
    /// 权限只减不增的单调序：宽档 ≥ 严档（subagent-delegate D1）。
    pub fn rank(self) -> u8 {
        match self {
            PermissionTier::ReadOnly => 0,
            PermissionTier::WorkspaceWrite => 1,
            PermissionTier::CommandExecution => 2,
        }
    }

    /// 子代理档位判定：请求档只能比继承档严；请求缺失或更宽时压回继承档。
    /// 返回（生效档位，是否发生了压回）。
    pub fn resolve_delegation_tier(
        inherited: PermissionTier,
        requested: Option<PermissionTier>,
    ) -> (PermissionTier, bool) {
        match requested {
            Some(requested) if requested.rank() < inherited.rank() => (requested, false),
            _ => (inherited, requested.is_some()),
        }
    }
}
