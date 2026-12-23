# 的卢质量门禁——与 GATES.md / AGENTS.md / .github/workflows/ 同源单源。
# 口径（GATES.md）：只有阻断才算门禁；阈值先实测基线，向下取整，只升不降；
# 前置工具缺失时报错并给安装提示，不静默跳过。

CARGO ?= cargo

.PHONY: check fmt lint test deny secrets doclink tool-docs spec-check ci-lint hooks

## 全量门禁 = 完成的唯一标准（开发与提交前必跑）
check: fmt lint test deny secrets tool-docs doclink spec-check ci-lint

fmt: ## 格式校验
	$(CARGO) fmt --all --check

lint: ## clippy：默认 lint 全量 -D warnings；unwrap/expect 在根 Cargo.toml 里 deny
	$(CARGO) clippy --workspace --all-targets --locked -- -D warnings

test: ## 单测（--locked：依赖精确锁版，供应链纪律）
	$(CARGO) test --workspace --locked

deny: ## cargo-deny：许可证白名单 + RustSec 漏洞 + 依赖来源管控
	@command -v cargo-deny >/dev/null 2>&1 || { echo "缺 cargo-deny: cargo install cargo-deny --locked"; exit 1; }
	$(CARGO) deny check

secrets: ## gitleaks 扫工作区未提交内容（全历史扫描在 security.yml）
	@command -v gitleaks >/dev/null 2>&1 || { echo "缺 gitleaks: brew install gitleaks"; exit 1; }
	gitleaks detect --no-banner --redact --no-git -c .gitleaks.toml

doclink: ## 文档死链检查（本地路径与锚点）
	@python3 scripts/linkcheck.py

tool-docs: ## 工具文档强校验（ADR-0016：生成器真启动插件读定义，漂移即红）
	$(CARGO) run --quiet -p dilu --locked -- tool-docs check

spec-check: ## openspec 规格校验（缺失报错，不静默跳过）
	@command -v openspec >/dev/null 2>&1 || { echo "缺 openspec: npm i -g @fission-ai/openspec"; exit 1; }
	openspec validate --all --strict

ci-lint: ## workflow 语法校验
	@command -v actionlint >/dev/null 2>&1 || { echo "缺 actionlint: brew install actionlint"; exit 1; }
	actionlint .github/workflows/*.yml

hooks: ## 安装 pre-commit 钩子（gitleaks + 仓库卫生 + cargo fmt）
	pre-commit install
