# ADR-0005：安全 P0 底座——搬 sandbox-runtime；Linux 默认 Landlock+seccomp；Windows 简版

- 状态：部分取代（Linux 的网络目标限制与 `.git` 只读由 ADR-0020 取代；其余决策保留）
- 依据：技术附录-安全与协议 §一/§三/§六；立项报告 §六 安全专项结论

## 决策

M2 安全 P0 的底座策略：

1. **搬 `anthropics/sandbox-runtime`（Apache-2.0，7.6 千星）为底座**，参考 codex-rs（Apache-2.0）
   的沙箱实现；搬入代码保留原许可声明与归属（AGENTS.md 参考项目纪律）。
2. **macOS**：Seatbelt 动态生成 SBPL 策略（默认全拒绝再逐项放行）；接受苹果「不承诺行为兼容」的真实风险。
3. **Linux**：原决策为默认后端 **Landlock + seccomp**（内核自带、免特权、绕开 Ubuntu 23.10+/24.04 的
   AppArmor userns 限制）。M2 发现其不能按目标地址过滤，也不能撤销工作区对 `.git` 的写授权；
   Linux 网络出口与 `.git` 只读改按 ADR-0020 采用命名空间与受控代理桥。
4. **Windows**：首版只做受限令牌 + 防火墙简版，文档**明示弱点**，不承诺对齐 macOS/Linux 强度
   （三家竞品都在 Windows 沙箱翻车的直接教训）。
5. 「默认不可读全盘」的读权限差异化**单列工期**，不藏在「沙箱」一个任务点里（隐藏大工作量的诚实预估）。
6. 开工即预留每月安全响应带宽（14 个月公开逃逸 10+ 起是持续成本）。

## 被否决的备选

- **bubblewrap 作 Linux 默认**：Ubuntu 24.04 默认配置下起不来，否决（降为备选）。
- **全部自研沙箱原语**：合法底座现成，自研只留给出口代理等差异点，否决。
- **Windows 首版对齐 macOS/Linux 强度**：工作量不可控且竞品反复翻车，否决。

## 翻转触发条件

- sandbox-runtime 许可变更或停止维护 → codex-rs 升为主参考（同为 Apache-2.0）。
- 微软 MXC 库成熟且企业管理盲区解决 → Windows 升档（新 ADR）。
- Landlock 在目标发行版出现不可绕过的回归 → 回到 bwrap + userns 方案（新 ADR）。

## 后果

- unsafe 集中封装在沙箱模块，逐块 SAFETY 注释（宪法 Article 9）。
- 沙箱档位 × 审批策略正交设计从 M0 的应用层权限就预留结构，M2 不重构。
- 安全模型文档随 M2 发布，诚实写明各平台强度差异（宪法 Article 8）。
