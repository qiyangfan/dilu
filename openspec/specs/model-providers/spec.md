# model-providers Specification

## Purpose

This capability sends model requests through the supported provider protocols while giving the agent one stable contract for text, tool calls, model metadata, and provider failures.

## Requirements

### Requirement: Supported providers return the shared model result
The system SHALL support Anthropic Messages, OpenAI Chat Completions, OpenAI Responses, Gemini, and DeepSeek Chat Completions requests through a shared contract that preserves returned text, tool calls, usage when supplied, and provider errors.

#### Scenario: Each supported protocol returns a text answer
- **WHEN** a valid text request is sent through any supported protocol adapter and the provider returns a successful response
- **THEN** the caller receives the returned text and any supplied usage through the shared result

#### Scenario: Provider returns tool calls
- **WHEN** a successful response contains one or more tool calls
- **THEN** the caller receives each tool name and its arguments without provider-specific JSON envelope fields

#### Scenario: Provider rejects or cannot complete a request
- **WHEN** the provider returns an HTTP error, the request fails at transport or decoding, or a successful response exceeds 16 MiB
- **THEN** the caller receives a typed error category and HTTP status when available, without credentials or response-body text

#### Scenario: Gemini tool-call IDs remain distinct across responses
- **WHEN** Gemini returns tool calls in separate responses during a conversation
- **THEN** each returned tool call has an ID distinct from the other returned calls

#### Scenario: DeepSeek reasoning and cache-split usage stay out of the shared result
- **WHEN** the DeepSeek adapter receives a response with provider-specific `reasoning_content` or a usage object that splits input tokens into cache-hit and cache-miss fields
- **THEN** the shared result carries only the shared-contract fields, and the reported input usage still equals the provider's real input total

### Requirement: Local OpenAI-compatible endpoints can be configured
The system SHALL allow a caller to configure a local endpoint implementing the supported OpenAI request format, including its base URL and optional credential, without requiring a hosted provider account.

#### Scenario: Local endpoint succeeds
- **WHEN** the caller sends a valid request to a configured local OpenAI-compatible endpoint
- **THEN** the system sends it to that endpoint and returns the response through the shared model result

#### Scenario: Loopback custom endpoint remains available
- **WHEN** a caller configures a loopback OpenAI-compatible endpoint
- **THEN** the system sends the request to that endpoint and does not fall back elsewhere

#### Scenario: Local endpoint is unavailable
- **WHEN** the configured local endpoint cannot be reached or returns an invalid response
- **THEN** the system returns a typed provider error and does not silently route the request elsewhere

### Requirement: Provider credentials are restricted to approved endpoints
The system SHALL use fixed official HTTPS URLs for hosted provider defaults, SHALL allow caller-defined endpoint URLs only for localhost or loopback IP addresses, and SHALL send credentials in protocol-defined headers, never in request URLs.

#### Scenario: Remote custom endpoint is rejected for every adapter
- **WHEN** a caller configures any provider adapter with a custom endpoint whose host is not loopback
- **THEN** the provider rejects the configuration before sending a request or credential

#### Scenario: Gemini model request authenticates without a key in its URL
- **WHEN** the Gemini adapter sends a model request
- **THEN** it sends the API key in the `x-goog-api-key` header and leaves the key out of the URL

#### Scenario: Gemini Search authenticates without a key in its URL
- **WHEN** the Gemini Search adapter sends a request
- **THEN** it sends the API key in the `x-goog-api-key` header and leaves the key out of the URL

### Requirement: Model metadata is explicit
The system SHALL expose provider and model identifiers plus declared capability, context-window, and pricing metadata when known, and SHALL represent unknown metadata as unknown rather than inventing values.

#### Scenario: Metadata is unavailable
- **WHEN** a model has no declared value for a metadata field
- **THEN** the registry reports that field as unknown

#### Scenario: Protocol cannot represent requested capability
- **WHEN** a request asks for a capability that the selected adapter does not support
- **THEN** the adapter rejects the request with an explicit unsupported-capability error before sending it

### Requirement: Request body serialization is deterministic

模型请求体的 JSON 序列化 SHALL 逐字节确定：同一请求对象在依赖图不变的前提下重复序列化产出的键序与内容一致。该确定性 SHALL 以显式声明的序列化库特性保证，不得依赖传递依赖的特性统一。

#### Scenario: Repeated serialization is byte-identical
- **WHEN** 同一模型请求对象序列化两次
- **THEN** 两次产出逐字节一致（键序稳定）

#### Scenario: Determinism survives feature unification changes
- **GIVEN** 仓库显式声明序列化确定性特性
- **WHEN** 依赖图中任一依赖增删其自身特性声明
- **THEN** 请求体键序仍稳定（显式声明不被传递特性覆盖）
