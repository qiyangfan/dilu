//! `ask_user_question` 工具：只做交互信息采集，不创建动作审批或授权缓存。

use serde_json::{Value, json};

use crate::ToolDefinition;
use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::tools::{Tool, ToolContext, ToolError, ToolErrorKind};
use crate::user_question::{
    QUESTION_ERROR_INTERACTION_BUSY, QUESTION_ERROR_INTERACTIVE_INPUT_UNAVAILABLE,
    QUESTION_ERROR_INVALID_INPUT, UserQuestionOutcome, UserQuestionRequest, UserQuestionResult,
};

pub struct AskUserQuestionTool;

impl NativePlugin for AskUserQuestionTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "ask_user_question",
            permissions: &[PluginPermission::UserInteraction],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for AskUserQuestionTool {
    fn name(&self) -> &'static str {
        "ask_user_question"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "Ask the user 1 to 4 structured questions when a preference or missing \
                information blocks progress. Bounds: 1-4 questions, up to 8 options per question, \
                question text up to 1000 Unicode scalars, option label up to 200, option id up to \
                64, and free-text Other up to 4000; unknown fields are rejected and option ids \
                must be non-empty, have no leading or trailing whitespace, be unique \
                case-sensitively, and must not be the reserved word Other (case-insensitive). Never \
                request passwords, API keys, tokens, or other credentials; the interface always \
                allows a free-text Other answer and is not a secure input field. Questions and \
                answers are written to the local session log and sent to the current model. \
                Results are JSON with status answered, recommended_timeout, or cancelled; \
                cancelled is not an answer or an authorization decision. Errors return JSON with \
                an English message and a stable code: invalid_input, interaction_busy, or \
                interactive_input_unavailable."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "questions": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 4,
                        "items": {
                            "type": "object",
                            "properties": {
                                "question": {"type": "string"},
                                "options": {
                                    "type": "array",
                                    "maxItems": 8,
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "id": {"type": "string"},
                                            "label": {"type": "string"}
                                        },
                                        "required": ["id", "label"],
                                        "additionalProperties": false
                                    }
                                },
                                "multi_select": {"type": "boolean"},
                                "recommended": {
                                    "type": "array",
                                    "items": {"type": "string"}
                                }
                            },
                            "required": ["question", "options"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["questions"],
                "additionalProperties": false
            }),
        }
    }

    fn requires_interaction(&self) -> bool {
        true
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        let Some(gateway) = context.question_gateway() else {
            return Err(ToolError::new(ToolErrorKind::InteractiveInputUnavailable)
                .with_message("Interactive user input is unavailable in this session.".to_owned())
                .with_code(QUESTION_ERROR_INTERACTIVE_INPUT_UNAVAILABLE));
        };
        let policy = gateway.policy();
        let request = UserQuestionRequest::parse(input, policy.mode).map_err(|error| {
            ToolError::new(ToolErrorKind::InvalidInput)
                .with_message(error.message)
                .with_code(QUESTION_ERROR_INVALID_INPUT)
        })?;
        let call_id = context.call_id().unwrap_or("ask_user_question").to_owned();
        let result = match gateway.ask(&call_id, request.clone()) {
            UserQuestionOutcome::Answered { answers } => {
                let answers = request.validate_answer(answers).map_err(|error| {
                    ToolError::new(ToolErrorKind::InvalidInput)
                        .with_message(error.message)
                        .with_code(QUESTION_ERROR_INVALID_INPUT)
                })?;
                UserQuestionResult::Answered(answers)
            }
            UserQuestionOutcome::RecommendedTimeout => {
                let answers = request.recommended_answers().map_err(|error| {
                    ToolError::new(ToolErrorKind::InvalidInput)
                        .with_message(error.message)
                        .with_code(QUESTION_ERROR_INVALID_INPUT)
                })?;
                UserQuestionResult::RecommendedTimeout(answers)
            }
            UserQuestionOutcome::Cancelled => UserQuestionResult::Cancelled,
            UserQuestionOutcome::Busy => {
                return Err(ToolError::new(ToolErrorKind::InteractionBusy)
                    .with_message(
                        "Another interaction is already waiting for user input.".to_owned(),
                    )
                    .with_code(QUESTION_ERROR_INTERACTION_BUSY));
            }
        };
        Ok(result.to_json())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Arc;

    use serde_json::json;

    use super::AskUserQuestionTool;
    use crate::tools::{
        AuthorizationDecision, Tool, ToolAction, ToolAuthorizer, ToolContext, ToolErrorKind,
    };
    use crate::user_question::{
        QUESTION_ERROR_INTERACTION_BUSY, QUESTION_ERROR_INTERACTIVE_INPUT_UNAVAILABLE,
        QUESTION_ERROR_INVALID_INPUT, UserQuestionGateway, UserQuestionOutcome, UserQuestionPolicy,
        UserQuestionRequest, UserQuestionWaitMode,
    };

    struct AllowAll;
    impl ToolAuthorizer for AllowAll {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            AuthorizationDecision::Allowed
        }
    }

    struct StubGateway {
        policy: UserQuestionPolicy,
        outcome: UserQuestionOutcome,
    }
    impl UserQuestionGateway for StubGateway {
        fn policy(&self) -> UserQuestionPolicy {
            self.policy
        }
        fn ask(&self, _: &str, _: UserQuestionRequest) -> UserQuestionOutcome {
            self.outcome.clone()
        }
    }

    fn context_with(gateway: Option<Arc<dyn UserQuestionGateway>>) -> ToolContext {
        ToolContext::build(std::env::temp_dir(), Arc::new(AllowAll))
            .with_question_gateway_opt(gateway)
            .finish()
            .expect("tool context")
    }

    fn valid_input() -> serde_json::Value {
        json!({
            "questions": [{
                "question": "Pick one",
                "options": [
                    {"id": "a", "label": "Alpha"},
                    {"id": "b", "label": "Beta"}
                ],
                "recommended": ["a"]
            }]
        })
    }

    #[test]
    fn missing_gateway_returns_interactive_input_unavailable() {
        let error = AskUserQuestionTool
            .execute(&valid_input(), &context_with(None))
            .expect_err("headless context has no gateway");
        assert_eq!(error.kind, ToolErrorKind::InteractiveInputUnavailable);
        assert_eq!(
            error.code(),
            Some(QUESTION_ERROR_INTERACTIVE_INPUT_UNAVAILABLE)
        );
    }

    #[test]
    fn invalid_request_is_rejected_before_asking_gateway() {
        let gateway = Arc::new(StubGateway {
            policy: UserQuestionPolicy::default(),
            outcome: UserQuestionOutcome::Cancelled,
        });
        let error = AskUserQuestionTool
            .execute(&json!({"questions": []}), &context_with(Some(gateway)))
            .expect_err("empty questions rejected");
        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        assert_eq!(error.code(), Some(QUESTION_ERROR_INVALID_INPUT));

        let gateway = Arc::new(StubGateway {
            policy: UserQuestionPolicy::default(),
            outcome: UserQuestionOutcome::Cancelled,
        });
        let unknown = json!({
            "questions": [{"question": "Q", "options": [], "extra": true}]
        });
        let error = AskUserQuestionTool
            .execute(&unknown, &context_with(Some(gateway)))
            .expect_err("unknown field rejected");
        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        assert_eq!(error.code(), Some(QUESTION_ERROR_INVALID_INPUT));
    }

    #[test]
    fn answered_timeout_cancelled_and_busy_map_to_explicit_results() {
        let answered = Arc::new(StubGateway {
            policy: UserQuestionPolicy::default(),
            outcome: UserQuestionOutcome::Answered {
                answers: vec![crate::user_question::UserQuestionAnswer {
                    selected: vec!["b".to_string()],
                    other: None,
                }],
            },
        });
        let result = AskUserQuestionTool
            .execute(&valid_input(), &context_with(Some(answered)))
            .expect("answered");
        assert_eq!(result["status"], "answered");
        assert_eq!(result["answers"][0]["selected"], json!(["b"]));

        let timeout_policy = UserQuestionPolicy {
            mode: UserQuestionWaitMode::RecommendedAfterTimeout,
            timeout_secs: 5,
        };
        let timed_out = Arc::new(StubGateway {
            policy: timeout_policy,
            outcome: UserQuestionOutcome::RecommendedTimeout,
        });
        let result = AskUserQuestionTool
            .execute(&valid_input(), &context_with(Some(timed_out)))
            .expect("recommended timeout");
        assert_eq!(result["status"], "recommended_timeout");
        assert_eq!(result["answers"][0]["selected"], json!(["a"]));

        let cancelled = Arc::new(StubGateway {
            policy: UserQuestionPolicy::default(),
            outcome: UserQuestionOutcome::Cancelled,
        });
        let result = AskUserQuestionTool
            .execute(&valid_input(), &context_with(Some(cancelled)))
            .expect("cancelled");
        assert_eq!(result["status"], "cancelled");
        assert!(result.get("answers").is_none());

        let busy = Arc::new(StubGateway {
            policy: UserQuestionPolicy::default(),
            outcome: UserQuestionOutcome::Busy,
        });
        let error = AskUserQuestionTool
            .execute(&valid_input(), &context_with(Some(busy)))
            .expect_err("busy");
        assert_eq!(error.kind, ToolErrorKind::InteractionBusy);
        assert_eq!(error.code(), Some(QUESTION_ERROR_INTERACTION_BUSY));
    }

    #[test]
    fn invalid_gateway_answer_and_timeout_without_recommendations_fail_closed() {
        let invalid_answer = Arc::new(StubGateway {
            policy: UserQuestionPolicy::default(),
            outcome: UserQuestionOutcome::Answered {
                answers: vec![crate::user_question::UserQuestionAnswer {
                    selected: vec!["missing".to_string()],
                    other: None,
                }],
            },
        });
        let error = AskUserQuestionTool
            .execute(&valid_input(), &context_with(Some(invalid_answer)))
            .expect_err("unknown option id");
        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        assert_eq!(error.code(), Some(QUESTION_ERROR_INVALID_INPUT));

        let no_recommendations = json!({
            "questions": [{
                "question": "Pick one",
                "options": [{"id": "a", "label": "Alpha"}]
            }]
        });
        let timed_out = Arc::new(StubGateway {
            policy: UserQuestionPolicy {
                mode: UserQuestionWaitMode::RecommendedAfterTimeout,
                timeout_secs: 5,
            },
            outcome: UserQuestionOutcome::RecommendedTimeout,
        });
        let error = AskUserQuestionTool
            .execute(&no_recommendations, &context_with(Some(timed_out)))
            .expect_err("missing recommendations");
        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        assert_eq!(error.code(), Some(QUESTION_ERROR_INVALID_INPUT));
    }
}
