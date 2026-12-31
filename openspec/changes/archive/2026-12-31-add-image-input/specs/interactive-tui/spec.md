# Spec Delta

## ADDED Requirements

### Requirement: TUI SHALL attach clipboard images on paste shortcut
While the main composer is editable, the TUI SHALL read an image from the system clipboard when the user presses `Ctrl+V` (and `Alt+V` on Windows/WSL). The read SHALL run without blocking the interface, SHALL NOT send a message, and SHALL show a localized status while reading and a localized error when the clipboard has no supported image or cannot be read. The shortcut SHALL be ignored while an approval is pending, the usage panel is open, or the question panel is not focused on `Other`.

#### Scenario: Paste a clipboard image into the composer
- **GIVEN** the TUI is idle with the main composer focused and the system clipboard contains a supported image
- **WHEN** the user presses `Ctrl+V`
- **THEN** the image is added to the pending attachments in order, the composer text is unchanged, and no message is sent

#### Scenario: Clipboard contains no image
- **GIVEN** the main composer is editable and the system clipboard contains only text or no image data
- **WHEN** the user presses `Ctrl+V`
- **THEN** the TUI shows a localized error suggesting an image file path, and the composer text and existing attachments remain unchanged

#### Scenario: Clipboard paste is ignored while a modal surface is active
- **GIVEN** an approval is pending, the usage panel is open, or the question panel is not focused on `Other`
- **WHEN** the user presses `Ctrl+V`
- **THEN** the clipboard is not read and the composer remains unchanged

#### Scenario: Late clipboard result is discarded when the composer is unavailable
- **GIVEN** a clipboard read is in progress and an approval or usage panel becomes active before it finishes
- **WHEN** the read result arrives
- **THEN** the result is discarded without changing the composer and a localized notice is shown

### Requirement: TUI SHALL display and remove pending image attachments
The composer SHALL show pending image attachments above the input as numbered entries with media type and size, without exposing base64 data. Pressing `Backspace` in an empty composer SHALL remove the last pending attachment. Submitted or queued messages SHALL clear pending attachments, and the transcript SHALL render each user message's attachment count and summary.

#### Scenario: Render pending attachments above the composer
- **GIVEN** the composer has two pending images
- **WHEN** the TUI renders
- **THEN** both images appear as numbered entries with media type and size, and no base64 text is rendered

#### Scenario: Remove the last pending attachment with Backspace
- **GIVEN** the composer text is empty and at least one image is pending
- **WHEN** the user presses `Backspace`
- **THEN** the last pending attachment is removed and earlier attachments and transcript are unchanged

#### Scenario: Clear pending attachments after submission
- **GIVEN** the composer contains text and pending images
- **WHEN** the user submits the message
- **THEN** the message is sent or queued with all pending images and the composer's pending attachments are cleared

### Requirement: TUI SHALL show localized image input messages
All image input status and error messages in the TUI SHALL be available in both Chinese and English and follow the active interface language, including clipboard failures, limit violations, unsupported model capability, and pending attachment summaries.

#### Scenario: Image error messages follow the active language
- **GIVEN** the interface language is Chinese or English
- **WHEN** an image paste, limit check, or capability check fails
- **THEN** the displayed message is non-empty in the active language and does not contain raw base64 or clipboard command output

## MODIFIED Requirements

### Requirement: TUI SHALL support bracketed paste

The TUI SHALL enable bracketed paste and restore it on exit. Pasted text SHALL normalize line endings to `\n`, strip terminal control characters, and insert into the focused input without sending or executing slash commands. If the whole paste is one or more existing supported image paths, it SHALL attach those images instead. Paste SHALL be ignored while an approval is pending, the usage panel is open, or the question panel is not focused on `Other`.

#### Scenario: Paste multiline text into the composer
- **GIVEN** the TUI is idle with no modal panel open and the composer contains a draft
- **WHEN** the terminal delivers a bracketed paste containing `\r\n` line endings
- **THEN** the normalized text is appended to the composer, line endings become `\n`, no message is sent, and slash commands inside the pasted text are not executed

#### Scenario: Ignore paste while a modal surface is active
- **GIVEN** an approval is pending or the usage panel is open
- **WHEN** the terminal delivers a paste event
- **THEN** the composer remains unchanged

#### Scenario: Paste into the question Other field
- **GIVEN** the question panel is visible and focus is on the `Other` field
- **WHEN** the user pastes text longer than the remaining 4000-character allowance
- **THEN** only the characters within the limit are inserted and single-select options are cleared

#### Scenario: Paste existing image file paths as attachments
- **GIVEN** the main composer is editable and the whole pasted text is one or more existing supported image file paths
- **WHEN** the terminal delivers a bracketed paste containing those paths
- **THEN** the images are added as pending attachments in order, no path text is inserted into the composer, and no message is sent
