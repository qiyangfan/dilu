//! 结构化用户提问（ask-user-question）：请求/答案校验、结算结果与交互网关缝。
//!
//! 本模块只负责数据契约与能力协议；动作审批、会话持久化和 TUI 交互均在各自
//! 既有层完成。问题回答是模型输入而非授权事实，因此这里不接触 ToolAuthorizer
//! 或审批缓存。

use std::collections::HashSet;

use serde_json::{Value, json};

pub const QUESTION_ERROR_INVALID_INPUT: &str = "invalid_input";
pub const QUESTION_ERROR_INTERACTION_BUSY: &str = "interaction_busy";
pub const QUESTION_ERROR_INTERACTIVE_INPUT_UNAVAILABLE: &str = "interactive_input_unavailable";

pub const CANCELLED_MESSAGE: &str =
    "Question cancelled without an answer. Continue with reasonable assumptions and state them.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserQuestionWaitMode {
    WaitForever,
    RecommendedAfterTimeout,
}

impl UserQuestionWaitMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WaitForever => "wait_forever",
            Self::RecommendedAfterTimeout => "recommended_after_timeout",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserQuestionPolicy {
    pub mode: UserQuestionWaitMode,
    pub timeout_secs: u64,
}

impl Default for UserQuestionPolicy {
    fn default() -> Self {
        Self {
            mode: UserQuestionWaitMode::WaitForever,
            timeout_secs: 300,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserQuestionError {
    pub code: &'static str,
    pub message: String,
}

impl UserQuestionError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: QUESTION_ERROR_INVALID_INPUT,
            message: message.into(),
        }
    }

    pub fn busy() -> Self {
        Self {
            code: QUESTION_ERROR_INTERACTION_BUSY,
            message: "Another interaction is already waiting for user input.".to_owned(),
        }
    }

    pub fn unavailable() -> Self {
        Self {
            code: QUESTION_ERROR_INTERACTIVE_INPUT_UNAVAILABLE,
            message: "Interactive user input is unavailable in this session.".to_owned(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({"error": self.message, "code": self.code})
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserQuestionOption {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserQuestionPrompt {
    pub question: String,
    pub options: Vec<UserQuestionOption>,
    pub multi_select: bool,
    pub recommended: Option<Vec<String>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserQuestionRequest {
    pub questions: Vec<UserQuestionPrompt>,
}

fn reject_unknown_fields(
    object: &serde_json::Map<String, Value>,
    allowed: &[&str],
    layer: &str,
) -> Result<(), UserQuestionError> {
    if let Some(key) = object
        .keys()
        .find(|key| !allowed.iter().any(|allowed| allowed == key))
    {
        return Err(UserQuestionError::invalid(format!(
            "unknown field '{key}' in {layer}"
        )));
    }
    Ok(())
}

fn required_string<'a>(
    object: &'a serde_json::Map<String, Value>,
    key: &str,
    layer: &str,
) -> Result<&'a str, UserQuestionError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| UserQuestionError::invalid(format!("{layer}.{key} must be a string")))
}

fn required_array<'a>(
    object: &'a serde_json::Map<String, Value>,
    key: &str,
    layer: &str,
) -> Result<&'a Vec<Value>, UserQuestionError> {
    object
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| UserQuestionError::invalid(format!("{layer}.{key} must be an array")))
}

impl UserQuestionRequest {
    /// 展示前完整校验请求；任何结构、边界或推荐项问题都返回 `invalid_input`。
    pub fn parse(input: &Value, mode: UserQuestionWaitMode) -> Result<Self, UserQuestionError> {
        let root = input
            .as_object()
            .ok_or_else(|| UserQuestionError::invalid("request must be a JSON object"))?;
        reject_unknown_fields(root, &["questions"], "request")?;
        let raw_questions = required_array(root, "questions", "request")?;
        if !(1..=4).contains(&raw_questions.len()) {
            return Err(UserQuestionError::invalid(
                "questions must contain between 1 and 4 items",
            ));
        }
        let mut questions = Vec::with_capacity(raw_questions.len());
        for (question_index, raw_question) in raw_questions.iter().enumerate() {
            let layer = format!("questions[{question_index}]");
            let object = raw_question
                .as_object()
                .ok_or_else(|| UserQuestionError::invalid(format!("{layer} must be an object")))?;
            reject_unknown_fields(
                object,
                &["question", "options", "multi_select", "recommended"],
                &layer,
            )?;
            let question_text = required_string(object, "question", &layer)?;
            if question_text.trim().is_empty() {
                return Err(UserQuestionError::invalid(format!(
                    "{layer}.question must not be blank"
                )));
            }
            if question_text.chars().count() > 1000 {
                return Err(UserQuestionError::invalid(format!(
                    "{layer}.question exceeds 1000 Unicode scalars"
                )));
            }
            let multi_select = match object.get("multi_select") {
                None => false,
                Some(Value::Bool(value)) => *value,
                Some(_) => {
                    return Err(UserQuestionError::invalid(format!(
                        "{layer}.multi_select must be a boolean"
                    )));
                }
            };
            let raw_options = required_array(object, "options", &layer)?;
            if raw_options.len() > 8 {
                return Err(UserQuestionError::invalid(format!(
                    "{layer}.options must contain at most 8 items"
                )));
            }
            let mut options = Vec::with_capacity(raw_options.len());
            let mut option_ids = HashSet::new();
            for (option_index, raw_option) in raw_options.iter().enumerate() {
                let option_layer = format!("{layer}.options[{option_index}]");
                let option_object = raw_option.as_object().ok_or_else(|| {
                    UserQuestionError::invalid(format!("{option_layer} must be an object"))
                })?;
                reject_unknown_fields(option_object, &["id", "label"], &option_layer)?;
                let id = required_string(option_object, "id", &option_layer)?;
                let id_len = id.chars().count();
                if !(1..=64).contains(&id_len) {
                    return Err(UserQuestionError::invalid(format!(
                        "{option_layer}.id must contain 1 to 64 Unicode scalars"
                    )));
                }
                if id.trim().is_empty() || id.trim() != id {
                    return Err(UserQuestionError::invalid(format!(
                        "{option_layer}.id must be nonblank and have no leading or trailing whitespace"
                    )));
                }
                if id.to_lowercase() == "other" {
                    return Err(UserQuestionError::invalid(format!(
                        "{option_layer}.id uses reserved identifier 'Other'"
                    )));
                }
                if !option_ids.insert(id.to_owned()) {
                    return Err(UserQuestionError::invalid(format!(
                        "{option_layer}.id duplicates another option id"
                    )));
                }
                let label = required_string(option_object, "label", &option_layer)?;
                if label.trim().is_empty() {
                    return Err(UserQuestionError::invalid(format!(
                        "{option_layer}.label must not be blank"
                    )));
                }
                if label.chars().count() > 200 {
                    return Err(UserQuestionError::invalid(format!(
                        "{option_layer}.label exceeds 200 Unicode scalars"
                    )));
                }
                options.push(UserQuestionOption {
                    id: id.to_owned(),
                    label: label.to_owned(),
                });
            }
            let recommended = match object.get("recommended") {
                None => None,
                Some(Value::Array(values)) => {
                    let mut seen = HashSet::new();
                    let mut ids = Vec::with_capacity(values.len());
                    for value in values {
                        let id = value.as_str().ok_or_else(|| {
                            UserQuestionError::invalid(format!(
                                "{layer}.recommended must contain strings"
                            ))
                        })?;
                        if id.to_lowercase() == "other" {
                            return Err(UserQuestionError::invalid(format!(
                                "{layer}.recommended cannot reference reserved identifier 'Other'"
                            )));
                        }
                        if !option_ids.contains(id) {
                            return Err(UserQuestionError::invalid(format!(
                                "{layer}.recommended references unknown option id '{id}'"
                            )));
                        }
                        if !seen.insert(id) {
                            return Err(UserQuestionError::invalid(format!(
                                "{layer}.recommended contains duplicate option id '{id}'"
                            )));
                        }
                        ids.push(id.to_owned());
                    }
                    if !multi_select && ids.len() != 1 {
                        return Err(UserQuestionError::invalid(format!(
                            "{layer}.recommended must contain exactly one id for a single-select question"
                        )));
                    }
                    Some(ids)
                }
                Some(_) => {
                    return Err(UserQuestionError::invalid(format!(
                        "{layer}.recommended must be an array"
                    )));
                }
            };
            if mode == UserQuestionWaitMode::RecommendedAfterTimeout {
                if options.is_empty() {
                    return Err(UserQuestionError::invalid(format!(
                        "{layer} has no options; timed mode requires at least one option per question"
                    )));
                }
                if recommended.is_none() {
                    return Err(UserQuestionError::invalid(format!(
                        "{layer}.recommended is required in recommended_after_timeout mode"
                    )));
                }
            }
            questions.push(UserQuestionPrompt {
                question: question_text.to_owned(),
                options,
                multi_select,
                recommended,
            });
        }
        Ok(Self { questions })
    }

    /// 校验并规范化用户提交的答卷：按题目顺序、按请求选项顺序重排 `selected`，
    /// 自定义文本只把空白视为空，非空白原文保留。
    pub fn validate_answer(
        &self,
        answers: Vec<UserQuestionAnswer>,
    ) -> Result<Vec<UserQuestionAnswer>, UserQuestionError> {
        if answers.len() != self.questions.len() {
            return Err(UserQuestionError::invalid(format!(
                "expected {} answers, received {}",
                self.questions.len(),
                answers.len()
            )));
        }
        let mut validated = Vec::with_capacity(answers.len());
        for (question, answer) in self.questions.iter().zip(answers) {
            let mut selected_ids = HashSet::new();
            for id in &answer.selected {
                if !question.options.iter().any(|option| &option.id == id) {
                    return Err(UserQuestionError::invalid(format!(
                        "answer references unknown option id '{id}'"
                    )));
                }
                if !selected_ids.insert(id.as_str()) {
                    return Err(UserQuestionError::invalid(format!(
                        "answer contains duplicate option id '{id}'"
                    )));
                }
            }
            let selected: Vec<String> = question
                .options
                .iter()
                .filter(|option| selected_ids.contains(option.id.as_str()))
                .map(|option| option.id.clone())
                .collect();
            let other = match answer.other {
                Some(text) if text.trim().is_empty() => None,
                Some(text) => {
                    if text.chars().count() > 4000 {
                        return Err(UserQuestionError::invalid(
                            "other text exceeds 4000 Unicode scalars",
                        ));
                    }
                    Some(text)
                }
                None => None,
            };
            if question.multi_select {
                if selected.is_empty() && other.is_none() && question.options.is_empty() {
                    return Err(UserQuestionError::invalid(
                        "a free-text-only question requires nonblank other text",
                    ));
                }
            } else {
                if selected.len() > 1 {
                    return Err(UserQuestionError::invalid(
                        "single-select answer cannot contain multiple options",
                    ));
                }
                if !selected.is_empty() && other.is_some() {
                    return Err(UserQuestionError::invalid(
                        "single-select answer cannot combine an option with other text",
                    ));
                }
                if selected.is_empty() && other.is_none() {
                    return Err(UserQuestionError::invalid(
                        "single-select answer requires an option or nonblank other text",
                    ));
                }
            }
            validated.push(UserQuestionAnswer { selected, other });
        }
        Ok(validated)
    }

    /// 定时到期结算用：只采用每题显式推荐子集，绝不生成自由文本答案。
    pub fn recommended_answers(&self) -> Result<Vec<UserQuestionAnswer>, UserQuestionError> {
        let mut answers = Vec::with_capacity(self.questions.len());
        for (index, question) in self.questions.iter().enumerate() {
            if question.options.is_empty() {
                return Err(UserQuestionError::invalid(format!(
                    "question {index} has no options to recommend"
                )));
            }
            let recommended = question.recommended.as_ref().ok_or_else(|| {
                UserQuestionError::invalid(format!("question {index} has no recommended ids"))
            })?;
            if !question.multi_select && recommended.len() != 1 {
                return Err(UserQuestionError::invalid(format!(
                    "single-select question {index} must recommend exactly one option"
                )));
            }
            let selected: Vec<String> = question
                .options
                .iter()
                .filter(|option| recommended.iter().any(|id| id == &option.id))
                .map(|option| option.id.clone())
                .collect();
            if selected.len() != recommended.len() {
                return Err(UserQuestionError::invalid(format!(
                    "question {index} recommendation references unknown option ids"
                )));
            }
            answers.push(UserQuestionAnswer {
                selected,
                other: None,
            });
        }
        Ok(answers)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserQuestionAnswer {
    pub selected: Vec<String>,
    pub other: Option<String>,
}

impl UserQuestionAnswer {
    pub fn to_json(&self) -> Value {
        json!({
            "selected": self.selected,
            "other": self.other,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UserQuestionResult {
    Answered(Vec<UserQuestionAnswer>),
    RecommendedTimeout(Vec<UserQuestionAnswer>),
    Cancelled,
}

impl UserQuestionResult {
    pub fn status(&self) -> &'static str {
        match self {
            Self::Answered(_) => "answered",
            Self::RecommendedTimeout(_) => "recommended_timeout",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            Self::Answered(answers) | Self::RecommendedTimeout(answers) => json!({
                "status": self.status(),
                "answers": answers.iter().map(UserQuestionAnswer::to_json).collect::<Vec<_>>(),
            }),
            Self::Cancelled => json!({
                "status": "cancelled",
                "message": CANCELLED_MESSAGE,
            }),
        }
    }
}

/// UI 交给网关的结算事件；`Busy` 由 TUI 对后到请求立即返回。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UserQuestionOutcome {
    Answered { answers: Vec<UserQuestionAnswer> },
    RecommendedTimeout,
    Cancelled,
    Busy,
}

/// 交互式问题网关（只有根交互 Agent 注入；headless/子代理/btw 缺失）。
pub trait UserQuestionGateway: Send + Sync {
    fn policy(&self) -> UserQuestionPolicy;

    /// 阻塞等待一次性应答端；无自身超时，计时与审批冻结由 TUI 负责。
    fn ask(&self, call_id: &str, request: UserQuestionRequest) -> UserQuestionOutcome;
}

impl<T: UserQuestionGateway + ?Sized> UserQuestionGateway for std::sync::Arc<T> {
    fn policy(&self) -> UserQuestionPolicy {
        (**self).policy()
    }

    fn ask(&self, call_id: &str, request: UserQuestionRequest) -> UserQuestionOutcome {
        (**self).ask(call_id, request)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use serde_json::json;

    use super::*;

    fn valid_request() -> Value {
        json!({
            "questions": [
                {
                    "question": "Pick a color",
                    "options": [
                        {"id": "red", "label": "Red"},
                        {"id": "blue", "label": "Blue"}
                    ],
                    "recommended": ["blue"]
                }
            ]
        })
    }

    #[test]
    fn parses_valid_request_and_preserves_display_text() {
        let request =
            UserQuestionRequest::parse(&valid_request(), UserQuestionWaitMode::WaitForever)
                .unwrap();
        assert_eq!(request.questions.len(), 1);
        assert!(!request.questions[0].multi_select);
        assert_eq!(request.questions[0].question, "Pick a color");
        assert_eq!(request.questions[0].options[0].label, "Red");
    }

    #[test]
    fn rejects_unknown_fields_and_bad_boundaries() {
        let mut with_extra = valid_request();
        with_extra["questions"][0]["extra"] = json!(true);
        assert_eq!(
            UserQuestionRequest::parse(&with_extra, UserQuestionWaitMode::WaitForever)
                .unwrap_err()
                .code,
            QUESTION_ERROR_INVALID_INPUT
        );

        let empty_questions = json!({"questions": []});
        assert!(
            UserQuestionRequest::parse(&empty_questions, UserQuestionWaitMode::WaitForever)
                .is_err()
        );

        let too_long_question = json!({
            "questions": [{
                "question": "x".repeat(1001),
                "options": []
            }]
        });
        assert!(
            UserQuestionRequest::parse(&too_long_question, UserQuestionWaitMode::WaitForever)
                .is_err()
        );
    }

    #[test]
    fn rejects_duplicate_and_reserved_option_ids() {
        let duplicate = json!({
            "questions": [{
                "question": "Q",
                "options": [{"id": "a", "label": "A"}, {"id": "a", "label": "B"}]
            }]
        });
        assert!(UserQuestionRequest::parse(&duplicate, UserQuestionWaitMode::WaitForever).is_err());
        for reserved in ["Other", "other", "OTHER"] {
            let value = json!({
                "questions": [{
                    "question": "Q",
                    "options": [{"id": reserved, "label": "X"}]
                }]
            });
            assert!(UserQuestionRequest::parse(&value, UserQuestionWaitMode::WaitForever).is_err());
        }
        let padded = json!({
            "questions": [{
                "question": "Q",
                "options": [{"id": " a", "label": "A"}]
            }]
        });
        assert!(UserQuestionRequest::parse(&padded, UserQuestionWaitMode::WaitForever).is_err());
    }

    #[test]
    fn validates_recommendations_by_mode_and_cardinality() {
        let single_two = json!({
            "questions": [{
                "question": "Q",
                "options": [{"id": "a", "label": "A"}, {"id": "b", "label": "B"}],
                "recommended": ["a", "b"]
            }]
        });
        assert!(
            UserQuestionRequest::parse(&single_two, UserQuestionWaitMode::WaitForever).is_err()
        );

        let missing_recommended = json!({
            "questions": [{
                "question": "Q",
                "options": [{"id": "a", "label": "A"}]
            }]
        });
        assert!(
            UserQuestionRequest::parse(&missing_recommended, UserQuestionWaitMode::WaitForever)
                .is_ok()
        );
        assert!(
            UserQuestionRequest::parse(
                &missing_recommended,
                UserQuestionWaitMode::RecommendedAfterTimeout
            )
            .is_err()
        );

        let multi_empty = json!({
            "questions": [{
                "question": "Q",
                "options": [{"id": "a", "label": "A"}],
                "multi_select": true,
                "recommended": []
            }]
        });
        assert!(
            UserQuestionRequest::parse(&multi_empty, UserQuestionWaitMode::RecommendedAfterTimeout)
                .is_ok()
        );

        let zero_option_timed = json!({
            "questions": [{
                "question": "Q",
                "options": [],
                "recommended": []
            }]
        });
        assert!(
            UserQuestionRequest::parse(
                &zero_option_timed,
                UserQuestionWaitMode::RecommendedAfterTimeout
            )
            .is_err()
        );
    }

    #[test]
    fn validates_answers_and_orders_selected_by_request_order() {
        let value = json!({
            "questions": [
                {
                    "question": "Pick",
                    "options": [
                        {"id": "a", "label": "A"},
                        {"id": "b", "label": "B"},
                        {"id": "c", "label": "C"}
                    ],
                    "multi_select": true
                },
                {
                    "question": "Single",
                    "options": [{"id": "x", "label": "X"}]
                }
            ]
        });
        let request =
            UserQuestionRequest::parse(&value, UserQuestionWaitMode::WaitForever).unwrap();
        let answers = request
            .validate_answer(vec![
                UserQuestionAnswer {
                    selected: vec!["c".into(), "a".into()],
                    other: Some("  custom  ".into()),
                },
                UserQuestionAnswer {
                    selected: vec!["x".into()],
                    other: None,
                },
            ])
            .unwrap();
        assert_eq!(answers[0].selected, vec!["a", "c"]);
        assert_eq!(answers[0].other.as_deref(), Some("  custom  "));

        let blank_single = request.validate_answer(vec![
            UserQuestionAnswer {
                selected: vec![],
                other: None,
            },
            UserQuestionAnswer {
                selected: vec![],
                other: Some("   ".into()),
            },
        ]);
        assert!(blank_single.is_err());
        let empty_multi = request
            .validate_answer(vec![
                UserQuestionAnswer {
                    selected: vec![],
                    other: None,
                },
                UserQuestionAnswer {
                    selected: vec!["x".into()],
                    other: None,
                },
            ])
            .unwrap();
        assert!(empty_multi[0].selected.is_empty());
    }

    #[test]
    fn settles_results_with_explicit_sources() {
        let answered = UserQuestionResult::Answered(vec![UserQuestionAnswer {
            selected: vec!["a".into()],
            other: None,
        }])
        .to_json();
        assert_eq!(answered["status"], "answered");
        assert_eq!(answered["answers"][0]["selected"], json!(["a"]));
        assert!(answered["answers"][0]["other"].is_null());

        let timeout = UserQuestionResult::RecommendedTimeout(vec![UserQuestionAnswer {
            selected: vec![],
            other: None,
        }])
        .to_json();
        assert_eq!(timeout["status"], "recommended_timeout");

        let cancelled = UserQuestionResult::Cancelled.to_json();
        assert_eq!(cancelled["status"], "cancelled");
        assert!(cancelled.get("answers").is_none());
        assert_eq!(cancelled["message"], CANCELLED_MESSAGE);
    }

    #[test]
    fn builds_recommended_answers_in_request_option_order() {
        let value = json!({
            "questions": [
                {
                    "question": "Multi",
                    "options": [
                        {"id": "a", "label": "A"},
                        {"id": "b", "label": "B"}
                    ],
                    "multi_select": true,
                    "recommended": ["b", "a"]
                },
                {
                    "question": "Single",
                    "options": [{"id": "x", "label": "X"}],
                    "recommended": ["x"]
                }
            ]
        });
        let request =
            UserQuestionRequest::parse(&value, UserQuestionWaitMode::RecommendedAfterTimeout)
                .unwrap();
        let answers = request.recommended_answers().unwrap();
        assert_eq!(answers[0].selected, vec!["a", "b"]);
        assert_eq!(answers[0].other, None);
        assert_eq!(answers[1].selected, vec!["x"]);
    }
}
