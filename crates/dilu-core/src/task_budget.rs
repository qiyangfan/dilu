//! 任务预算（built-in-subagent-roles 1.4 / design D6）：按 token 与模型轮次熔断。
//! 从 agent.rs 抽出的叶子类型；`dilu_core::agent::TaskBudget` 经 agent.rs re-export
//! 保持原引用路径不变。

use std::sync::{Arc, Mutex};

/// 任务预算：按 token 与模型轮次熔断，不按工具次数截断。父任务建一份，
/// 子代理共享同一 Arc（消耗计入同一预算）；显式子预算 = fork 出更小的独立预算，
/// 剩余部分结算时归还父预算。
#[derive(Debug, Default)]
pub struct TaskBudget {
    inner: Mutex<TaskBudgetInner>,
}

#[derive(Debug, Default)]
struct TaskBudgetInner {
    /// 剩余 token 上限；None = 本层不限（跟随父链向上查找）。
    remaining_tokens: Option<u64>,
    /// 剩余模型轮次上限；None = 本层不限。
    remaining_rounds: Option<u64>,
    /// 显式 fork 的子预算基数：结算时把未用部分归还父预算。
    forked_base: Option<ForkedBase>,
}

#[derive(Debug)]
struct ForkedBase {
    parent: Arc<TaskBudget>,
    tokens: u64,
    rounds: u64,
}

impl TaskBudget {
    /// 主任务预算：None 字段 = 不限该项（只按另一项熔断）。
    pub fn new(max_tokens: Option<u64>, max_rounds: Option<u64>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(TaskBudgetInner {
                remaining_tokens: max_tokens,
                remaining_rounds: max_rounds,
                forked_base: None,
            }),
        })
    }

    /// 从父预算 fork 显式子预算：预扣父预算对应额度（父额度不足按剩余全额扣），
    /// 子预算耗尽或委托结束时由 settle_fork 把未用部分归还父预算。
    pub fn fork(parent: &Arc<Self>, max_tokens: Option<u64>, max_rounds: Option<u64>) -> Arc<Self> {
        let mut parent_inner = parent
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let take =
            |parent_remaining: &mut Option<u64>, requested: Option<u64>| -> (Option<u64>, u64) {
                match (parent_remaining, requested) {
                    // 父不限：子预算按请求数发放，基数记 0（无预扣）。
                    (None, requested) => (requested, 0),
                    // 父有限且子不限：子预扣父全部剩余。
                    (Some(parent_value), None) => {
                        let taken = *parent_value;
                        *parent_value = 0;
                        (Some(taken), taken)
                    }
                    // 双方有限：预扣 min(请求, 父剩余)。
                    (Some(parent_value), Some(requested_value)) => {
                        let taken = requested_value.min(*parent_value);
                        *parent_value -= taken;
                        (Some(taken), taken)
                    }
                }
            };
        let (child_tokens, base_tokens) = take(&mut parent_inner.remaining_tokens, max_tokens);
        let (child_rounds, base_rounds) = take(&mut parent_inner.remaining_rounds, max_rounds);
        Arc::new(Self {
            inner: Mutex::new(TaskBudgetInner {
                remaining_tokens: child_tokens,
                remaining_rounds: child_rounds,
                forked_base: Some(ForkedBase {
                    parent: Arc::clone(parent),
                    tokens: base_tokens,
                    rounds: base_rounds,
                }),
            }),
        })
    }

    /// 回合预算检查：任一项耗尽即 Some（调用方停止后续模型与工具执行）。
    pub fn exhausted(&self) -> bool {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.remaining_tokens == Some(0) || inner.remaining_rounds == Some(0)
    }

    /// 记账一次模型回合的消耗（usage 缺失按 0 token 计，只扣轮次）。
    pub fn record_round(&self, usage: Option<crate::TokenUsage>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(remaining) = inner.remaining_rounds.as_mut() {
            *remaining = remaining.saturating_sub(1);
        }
        if let Some(usage) = usage {
            let used = usage.input_tokens.saturating_add(usage.output_tokens);
            if let Some(remaining) = inner.remaining_tokens.as_mut() {
                *remaining = remaining.saturating_sub(used);
            }
        }
    }

    /// 委托结束结算：fork 子预算未用部分归还父预算（只归还，不追加）。
    /// 测试读取剩余额用 `remaining()`（inner 私有）。
    pub fn remaining(&self) -> (Option<u64>, Option<u64>) {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (inner.remaining_tokens, inner.remaining_rounds)
    }

    pub fn settle_fork(&self) {
        let base = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.forked_base.take()
        };
        let Some(base) = base else { return };
        let (return_tokens, return_rounds) = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let tokens = match inner.remaining_tokens {
                Some(remaining) => remaining.min(base.tokens),
                None => base.tokens,
            };
            let rounds = match inner.remaining_rounds {
                Some(remaining) => remaining.min(base.rounds),
                None => base.rounds,
            };
            (tokens, rounds)
        };
        let mut parent_inner = base
            .parent
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(parent_remaining) = parent_inner.remaining_tokens.as_mut() {
            *parent_remaining = parent_remaining.saturating_add(return_tokens);
        }
        if let Some(parent_remaining) = parent_inner.remaining_rounds.as_mut() {
            *parent_remaining = parent_remaining.saturating_add(return_rounds);
        }
        drop(parent_inner);
        // 归还后子预算基数清零，防重复结算。
        if let Some(inner) = self.inner.lock().ok().as_mut() {
            inner.forked_base = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TaskBudget;

    /// fork 子预算：显式更小子预算耗尽即停，未用部分归还父预算（1.4）。
    #[test]
    fn forked_child_budget_stops_and_returns_unused_to_parent()
    -> Result<(), Box<dyn std::error::Error>> {
        let parent = TaskBudget::new(Some(1_000), Some(10));
        // 子预算 400 token / 4 轮：fork 即从父预扣，父仍有余量不熔断。
        let child = TaskBudget::fork(&parent, Some(400), Some(4));
        assert_eq!(parent.remaining(), (Some(600), Some(6)));
        assert!(!parent.exhausted());

        // 三轮各花 100 token（子剩 100），第四轮把轮次耗光 → 轮次熔断。
        for _ in 0..3 {
            child.record_round(Some(crate::TokenUsage {
                input_tokens: 60,
                output_tokens: 40,
            }));
        }
        assert!(!child.exhausted());
        child.record_round(None);
        assert!(child.exhausted());

        child.settle_fork();
        // 子未花完的 100 token 归还父：600+100=700；轮次全部用完归还 0：6 不变。
        assert_eq!(parent.remaining(), (Some(700), Some(6)));
        Ok(())
    }
}
