# Spec Delta

## ADDED Requirements

### Requirement: Model metadata SHALL declare image input capability
Model metadata SHALL explicitly declare whether a model accepts image input alongside its existing capabilities. Built-in catalog entries SHALL record image support from official provider documentation with a source and verification date. Custom endpoints SHALL be able to declare image input support or lack of support through user configuration. Models without a catalog entry or explicit declaration SHALL keep image input capability unknown rather than inferred from model name or provider.

#### Scenario: Built-in catalog declares image support
- **WHEN** a built-in model entry is loaded whose official documentation states it accepts images
- **THEN** its metadata declares image input support together with the existing catalog source and verification date

#### Scenario: Custom endpoint declares image capability
- **WHEN** a user explicitly configures a custom endpoint model as supporting or not supporting image input
- **THEN** that explicit declaration overrides the absent catalog entry for capability validation

#### Scenario: Unknown model capability stays unknown
- **WHEN** a model has no catalog entry and no explicit user declaration
- **THEN** its image input capability remains unknown and is not guessed from its name or provider

### Requirement: Provider adapters SHALL serialize image attachments natively
For a user message containing image attachments, each supported provider adapter SHALL emit protocol-native image content blocks carrying the declared media type and base64 data, ordered after any non-empty text block and preserving attachment order. Requests without image attachments SHALL remain unchanged. An adapter that cannot represent images SHALL fail before sending instead of dropping attachments.

#### Scenario: Anthropic Messages image request
- **GIVEN** a request for an image-capable Anthropic Messages model contains a user message with text and images
- **WHEN** the adapter serializes the request
- **THEN** the message content is a block array with the text block followed by image blocks using base64 sources with the declared media types

#### Scenario: OpenAI Chat Completions image request
- **GIVEN** a request for an image-capable OpenAI Chat Completions or compatible model contains a user message with text and images
- **WHEN** the adapter serializes the request
- **THEN** the message content is a block array with the text block followed by image URL blocks carrying base64 data URLs in attachment order

#### Scenario: OpenAI Responses image request
- **GIVEN** a request for an image-capable OpenAI Responses model contains a user message with text and images
- **WHEN** the adapter serializes the request
- **THEN** the input content is a block array with the input text block followed by input image blocks carrying base64 data URLs in attachment order

#### Scenario: Gemini image request
- **GIVEN** a request for an image-capable Gemini model contains a user message with text and images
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
