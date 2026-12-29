# Spec Delta

## MODIFIED Requirements

### Requirement: The application selects a configured provider and model
The application SHALL use only the supported provider named by a nonblank `DILU_PROVIDER` and SHALL NOT infer a provider from available credentials. It SHALL resolve a valid model from user configuration or that provider's built-in default, pass credentials only to that provider, and refuse to start when required settings or credentials are missing or invalid.

#### Scenario: Start with the default Gemini configuration
- **GIVEN** `DILU_PROVIDER=gemini` and `GEMINI_API_KEY` is present
- **WHEN** `DILU_MODEL` is unset
- **THEN** the application selects Gemini and `gemini-3.5-flash-lite`

#### Scenario: Start with another supported provider
- **GIVEN** the user supplies a supported provider's model and required credential
- **WHEN** `DILU_PROVIDER` names that provider while credentials for other providers are available
- **THEN** the application uses only the selected provider and model for the conversation
#### Scenario: Reject missing provider selection
- **GIVEN** credentials for one or more supported providers are available
- **WHEN** `DILU_PROVIDER` is absent or blank
- **THEN** the application exits with an error naming `DILU_PROVIDER` before starting the terminal interface or sending a model request

#### Scenario: Reject missing or invalid configuration
- **GIVEN** the user selected a provider
- **WHEN** it lacks its required credential, model, or valid endpoint
- **THEN** the application exits with a clear error without starting the terminal interface or exposing credential contents
