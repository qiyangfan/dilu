# Spec Delta

## ADDED Requirements

### Requirement: Provider usage preserves reported zero and missing values
Provider 归一化 SHALL 保留厂商明确回报的零值与字段缺失之间的区别。缓存拆分字段缺失 SHALL 保持 unknown，不得转换成零或通过其他字段推测。

#### Scenario: Explicit zero cache read
- **WHEN** provider 响应包含数值为零的缓存读取字段
- **THEN** 共享 usage 保留为已知的零值

#### Scenario: Missing cache read
- **WHEN** provider 响应没有缓存读取字段
- **THEN** 共享 usage 将缓存读取保留为 unknown

## MODIFIED Requirements

### Requirement: Model metadata is explicit
The system SHALL expose provider and model identifiers plus declared capability, context-window, and pricing metadata when known. Context-window and pricing metadata SHALL correspond to an exact provider/model match and a verifiable provider-published source; the registry entry SHALL record the source reference and verification date. Unknown metadata SHALL stay unknown rather than be inferred from model names, compatible endpoints, or local context guards.

#### Scenario: Metadata is unavailable
- **WHEN** a model has no declared value for a metadata field or no verifiable provider-published source
- **THEN** the registry reports that field as unknown

#### Scenario: Protocol cannot represent requested capability
- **WHEN** a request asks for a capability that the selected adapter does not support
- **THEN** the adapter rejects the request with an explicit unsupported-capability error before sending it

#### Scenario: Metadata matches the selected provider and model
- **WHEN** the selected provider and model exactly match a verifiable provider-published metadata entry
- **THEN** the registry exposes the declared context-window and available pricing values for that model and its entry records their source reference and verification date

#### Scenario: Compatible endpoint has no matching vendor metadata
- **WHEN** a caller uses a custom compatible endpoint or model alias without an exact verifiable provider/model entry
- **THEN** the registry reports context-window and pricing metadata as unknown

## ADDED Requirements

### Requirement: Context-window scope is explicit
A registry context-window entry SHALL record one of three scopes: input only, input-and-output combined, or unspecified by the provider. Only an input-only limit is input-comparable for an input window ratio; combined and unspecified limits SHALL be exposed with their scope and SHALL NOT be used to compute an input window ratio.

#### Scenario: Scope is recorded with the limit
- **WHEN** a verifiable entry declares a context window
- **THEN** the registry exposes the limit together with its input-only, input-and-output-combined, or unspecified scope and its source reference

#### Scenario: Combined window is not input-comparable
- **WHEN** a verifiable entry's published limit covers input and output combined
- **THEN** the registry exposes the limit with its combined scope so callers do not compute an input/limit input window ratio from it

#### Scenario: Unspecified window scope is not guessed
- **WHEN** a provider publishes a context-window number without stating whether output is included
- **THEN** the registry exposes the limit with `unspecified` scope and callers do not compute or infer an input window ratio
