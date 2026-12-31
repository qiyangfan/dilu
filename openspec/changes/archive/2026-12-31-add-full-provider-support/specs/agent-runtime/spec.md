# Spec Delta

## MODIFIED Requirements

### Requirement: The application selects a configured provider and model
The application SHALL select only the provider named by nonblank `vendor` and/or `protocol` in the JSON config, resolve it through a preset or explicit custom configuration and explicit/default protocol, use its configured model or default, read credentials only from its configured environment variable, and fail startup on missing or invalid settings, options, endpoints, protocols, or credentials.

#### Scenario: Start with the default Gemini configuration
- **GIVEN** the config file sets `"vendor": "gemini"` (or `"vendor": "google"`, or `"protocol": "gemini"`) and `GEMINI_API_KEY` is present
- **WHEN** `model` is unset
- **THEN** the application selects the Google Gemini preset, its verified official endpoint, and `gemini-3.5-flash-lite`

#### Scenario: Start with another supported provider
- **GIVEN** the config file supplies a supported provider's model and required credential environment variable
- **WHEN** `vendor` and/or `protocol` names that provider while credentials for other providers are available
- **THEN** the application uses only the selected provider, protocol, and model for the conversation

#### Scenario: Start with a custom vendor and explicit protocol
- **GIVEN** the config file sets an unknown vendor slug, a supported protocol, a valid explicit `base_url`, and a credential environment variable
- **WHEN** the credential environment variable is present
- **THEN** the application starts with the custom vendor using the selected protocol adapter and sends requests only to the configured endpoint

#### Scenario: Reject missing provider selection
- **GIVEN** credentials for one or more supported providers are available
- **WHEN** neither `vendor` nor `protocol` is set in the config file, even if `DILU_PROVIDER` is set in the environment
- **THEN** the application exits with an error naming provider vendor or protocol before starting the terminal interface or sending a model request

#### Scenario: Reject unknown vendor without protocol
- **GIVEN** the config file sets a vendor slug that has no built-in preset
- **WHEN** `protocol` is not set
- **THEN** the application exits with a configuration error naming the missing protocol before starting the terminal interface or sending a model request

#### Scenario: Reject missing cloud option or credential before startup
- **GIVEN** the config selects Azure OpenAI, Vertex AI, or AWS Bedrock
- **WHEN** a required option such as region, project, location, deployment, or API version is missing, or the required credential environment variable is unset or blank
- **THEN** the application exits before starting the terminal interface with an error naming the missing field or variable and without exposing any secret value

### Requirement: Runtime settings load from a JSON config file
The application SHALL load runtime settings from a platform JSON config file or `--config PATH` and fail startup on unknown fields. Environment variables SHALL supply credentials and allowlisted shell variables only; ordinary `DILU_*` variables SHALL NOT override file settings. Provider `auth`, `options`, `headers`, `credential_env`, and `base_url` SHALL be validated against the resolved preset and protocol before any request.

#### Scenario: Default config path is used when no path is given
- **WHEN** `--config` is not provided
- **THEN** the application reads `$XDG_CONFIG_HOME/dilu/config.json` (or `~/.config/dilu/config.json` on Linux), `~/Library/Application Support/dilu/config.json` on macOS, or `%APPDATA%\dilu\config.json` on Windows

#### Scenario: Unknown config field is rejected
- **WHEN** the config file contains an unknown top-level or section field, including an unknown provider option or authentication field
- **THEN** startup fails with a config file error naming the field

#### Scenario: Explicit config path overrides the default path
- **WHEN** the user starts dilu with `--config /path/to/config.json`
- **THEN** the application loads settings from that file instead of the platform default path

#### Scenario: Credentials come from the environment
- **WHEN** the config file selects a provider and names its credential environment variable
- **THEN** the provider credential is read from that environment variable while `DILU_PROVIDER`, `DILU_MODEL`, and other `DILU_*` variables are ignored

#### Scenario: Credential literal in config is rejected
- **WHEN** the config file attempts to place a credential value directly in `credential_env`, `auth`, `headers`, or a URL instead of naming an environment variable
- **THEN** startup fails with a configuration error without echoing the value

#### Scenario: Custom headers cannot override authentication
- **WHEN** `headers` contains an authentication header name or an invalid header name/value
- **THEN** startup fails with a configuration error naming `headers` and no request is sent

#### Scenario: Invalid option for resolved provider is rejected
- **WHEN** `options` contains a key not declared by the resolved preset/protocol or a value outside its allowed set
- **THEN** startup fails with a configuration error naming `options` and the invalid key before sending any request

#### Scenario: Review provider follows the same validation
- **WHEN** the config declares an independent `review` provider with a vendor, protocol, endpoint, options, or credential environment variable
- **THEN** startup validates the review provider using the same preset, protocol, endpoint, authentication, and option rules as the active provider

#### Scenario: Reject missing or invalid configuration
- **GIVEN** the user selected a provider
- **WHEN** it lacks its required credential, model, valid endpoint, or a valid protocol/preset combination
- **THEN** the application exits with a clear error without starting the terminal interface or exposing credential contents

## ADDED Requirements

### Requirement: Runtime provider errors distinguish configuration, capability, and transport failures
The application SHALL classify provider failures as configuration errors, unsupported protocol capabilities, missing credentials, or transport/HTTP errors. Configuration and credential errors SHALL fail before sending a request; capability errors SHALL fail before sending the affected request; transport and HTTP errors SHALL return the provider's typed error without automatic retry, endpoint fallback, or provider fallback.

#### Scenario: Unsupported capability is rejected before sending
- **WHEN** the selected protocol adapter cannot represent a requested capability such as an image attachment
- **THEN** the runtime returns an explicit unsupported-capability error before sending the request and does not silently drop the content

#### Scenario: Transport failure does not switch providers or endpoints
- **WHEN** a request to the configured endpoint fails with a network error, HTTP error, redirect, or oversized response
- **THEN** the runtime reports the typed provider error and does not retry against another endpoint, protocol, or vendor

#### Scenario: Provider identity in events and TUI
- **WHEN** the runtime records or displays provider identity
- **THEN** it uses the canonical vendor slug as the provider identity and, when present, the protocol separately, without relabeling a protocol as a vendor
