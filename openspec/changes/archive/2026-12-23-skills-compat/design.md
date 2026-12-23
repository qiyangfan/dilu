# Design

## 上下文

技能开放标准的.minimum viable 读取面：dilu 只做「发现 + 索引入上下文」，正文按需
读取复用既有只读工具。解析器手写而非引 YAML 库——frontmatter 只需 name/description
两个键，引 `serde_yaml` 为两行配置不值（M0 依赖纪律）。

## 关键决策

### D0：索引常驻、正文按需

每技能一行（名字 + 描述 + 相对路径），几十字节；正文可能几万字节且多数用不到。
模型看到索引后可用 read_file 自取正文。这是「上下文预算」与「按需加载」的折中，
与 pi 的 skill 注入同型。

被否决备选：全文预载——上下文爆炸，否决；注册成工具让模型"调用技能"——M1 没有
工具面动态注册需求，且 description 已在索引里，调用即读文件，多一层无收益，否决。

### D1：frontmatter 手写解析，不引 YAML 依赖

SKILL.md frontmatter 是 `---` 围栏内的 `key: value` 行。只取 `name`/`description`，
其余键忽略。解析失败（无围栏、无 name）整条跳过。属测试先行域之外的纯解析，但
仍按红绿走（先写测试再实现，成本≈0）。

被否决备选：`serde_yaml`——165 包锁定面上加一个只为两个键的依赖，供应链与许可
审查成本大于收益；将来标准扩展需要完整 YAML 时再评估（翻转条件：frontmatter 出现
嵌套结构需求）。

### D2：只扫 workspace 单层，不做逐目录链

技能是 workspace 级资产（`.agents/skills/`），与 AGENTS.md 的逐目录语义不同；
单层扫描符合标准布局，也避免深层遍历的 IO 与意外面。

### D3：损坏条目跳过 + 注记，不整体失败

一个坏 SKILL.md 不该让技能面整体消失（同 mcp-client D6 的降级精神）。注记一行
「跳过 N 个无效技能」让模型知道有缺口。

## 测试策略（红→绿）

红：`cargo test -p dilu-core --locked skills` 首跑模块不存在 0 测试。绿：全分支
用例（双技能索引、空目录、损坏条目注记、frontmatter 边界、runtime 集成注入）。
