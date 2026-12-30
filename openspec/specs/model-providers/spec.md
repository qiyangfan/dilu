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

### Requirement: Model metadata SHALL declare image input capability
Model metadata SHALL explicitly declare whether a model accepts image input alongside its existing capabilities. Built-in catalog entries SHALL record image support from official provider documentation with a source and verification date. Custom endpoints SHALL be able to declare image input support or lack of support through user configuration. Models without a catalog entry or explicit declaration SHALL keep image input capability unknown rather than inferred from model name or provider.

#### Scenario: Built-in catalog declares image support
- **GIVEN** an image-capable model has an entry in the built-in catalog
- **WHEN** its metadata is loaded
- **THEN** it declares image input support together with the catalog source and verification date

#### Scenario: Custom endpoint declares image capability
- **GIVEN** a user configures image input support or lack of support for a custom endpoint model
- **WHEN** the model metadata is loaded
- **THEN** the explicit declaration overrides the absent catalog entry for capability validation

#### Scenario: Unknown model capability stays unknown
- **GIVEN** a model has no catalog entry and no explicit declaration
- **WHEN** its metadata is loaded
- **THEN** its image input capability remains unknown and is not guessed from its name or provider

### Requirement: Provider adapters SHALL serialize image attachments natively
For a user message containing image attachments, each supported provider adapter SHALL emit protocol-native image content blocks carrying the declared media type and base64 data, ordered after any non-empty text block and preserving attachment order. Requests without image attachments SHALL remain unchanged. An adapter that cannot represent images SHALL fail before sending instead of dropping attachments.

#### Scenario: Anthropic Messages image request
- **GIVEN** an image-capable Anthropic Messages model receives a user message with text and images
- **WHEN** the adapter serializes the request
- **THEN** the message content is a block array with the text block followed by image blocks using base64 sources with the declared media types

#### Scenario: OpenAI Chat Completions image request
- **GIVEN** an image-capable OpenAI Chat Completions or compatible model receives a user message with text and images
- **WHEN** the adapter serializes the request
- **THEN** the message content is a block array with the text block followed by image URL blocks carrying base64 data URLs in attachment order

#### Scenario: OpenAI Responses image request
- **GIVEN** an image-capable OpenAI Responses model receives a user message with text and images
- **WHEN** the adapter serializes the request
- **THEN** the input content is a block array with the input text block followed by input image blocks carrying base64 data URLs in attachment order

#### Scenario: Gemini image request
- **GIVEN** an image-capable Gemini model receives a user message with text and images
- **WHEN** the adapter serializes the request
- **THEN** the user parts contain the text part followed by inline data parts with the declared MIME types and base64 data in attachment order

#### Scenario: Text-only request remains unchanged
- **GIVEN** a request contains no image attachments
- **WHEN** any provider adapter serializes it
- **THEN** the serialized request body is identical to the behavior before image input support

#### Scenario: Adapter cannot represent images
- **GIVEN** a request contains image attachments and the selected adapter cannot serialize image content
- **WHEN** the adapter is asked to serialize or send the request
- **THEN** it returns an unsupported capability error before any network request and does not omit the images

### Requirement: Request body serialization is deterministic

模型请求体的 JSON 序列化 SHALL 逐字节确定：同一请求对象在依赖图不变的前提下重复序列化产出的键序与内容一致。该确定性 SHALL 以显式声明的序列化库特性保证，不得依赖传递依赖的特性统一。

#### Scenario: Repeated serialization is byte-identical
- **WHEN** 同一模型请求对象序列化两次
- **THEN** 两次产出逐字节一致（键序稳定）

#### Scenario: Determinism survives feature unification changes
- **GIVEN** 仓库显式声明序列化确定性特性
- **WHEN** 依赖图中任一依赖增删其自身特性声明
- **THEN** 请求体键序仍稳定（显式声明不被传递特性覆盖）

### Requirement: Provider usage preserves reported zero and missing values
Provider 归一化 SHALL 保留厂商明确回报的零值与字段缺失之间的区别。缓存拆分字段缺失 SHALL 保持 unknown，不得转换成零或通过其他字段推测。

#### Scenario: Explicit zero cache read
- **WHEN** provider 响应包含数值为零的缓存读取字段
- **THEN** 共享 usage 保留为已知的零值

#### Scenario: Missing cache read
- **WHEN** provider 响应没有缓存读取字段
- **THEN** 共享 usage 将缓存读取保留为 unknown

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

### Requirement: Pricing metadata carries billing conditions
模型价格 metadata SHALL 以精确 provider/model 匹配，并记录价格来源、核验日期、币种及会改变价格的计费条件。价格规则 SHALL 区分输入、输出、缓存读取、缓存写入及厂商公布的其他计费项；条件缺失、条目过期或无精确匹配时 SHALL 返回未知，不得套用默认档位或其他模型价格。

#### Scenario: Exact model pricing entry
- **WHEN** 当前 provider/model 精确匹配一条有效的厂商价格 metadata
- **THEN** 查询返回该模型的币种、来源、核验日期、价格规则及其适用条件

#### Scenario: Pricing condition missing
- **WHEN** 价格规则声明某计费条件会改变价格，但请求未提供该条件的实际值
- **THEN** 该规则不可用于本请求，费用相关查询返回未知

#### Scenario: Pricing entry expired or unmatched
- **WHEN** 价格条目已超过核验有效期，或当前模型是 alias、custom endpoint、未登记条目
- **THEN** 价格 metadata 返回未知，不借用其他模型或其他档位的价格
