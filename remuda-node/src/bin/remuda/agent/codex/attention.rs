//! Reduce structured app-server frames from the launch's own TUI thread.
//! The experimental review shapes are checked by method and fields. Unknown
//! variants are ignored so they cannot change the session's waiting state.

use remuda_core::workspace::events::MAX_REVIEW_ID_BYTES;
use serde_json::Value;

const MAX_QUESTIONS: usize = 32;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Observation {
    Waiting {
        approval: Option<bool>,
        question: bool,
    },
    ReviewDenied(String),
}

#[derive(Default)]
pub(super) struct Attention {
    status_question: bool,
    question_requests: Vec<Value>,
}

impl Attention {
    pub(super) fn observe(&mut self, message: &Value, thread: &str) -> Option<Observation> {
        let params = message.get("params")?;
        if params.get("threadId")?.as_str()? != thread {
            return None;
        }
        let approval = match message.get("method")?.as_str()? {
            "thread/status/changed" => {
                let status = params.get("status")?;
                match status.get("type")?.as_str()? {
                    "idle" => {
                        self.status_question = false;
                        self.question_requests.clear();
                        Some(false)
                    }
                    "active" => {
                        let flags = status.get("activeFlags")?.as_array()?;
                        let has =
                            |expected| flags.iter().any(|flag| flag.as_str() == Some(expected));
                        self.status_question = has("waitingOnUserInput");
                        Some(has("waitingOnApproval"))
                    }
                    _ => return None,
                }
            }
            "item/tool/requestUserInput" => {
                let id = message.get("id").filter(|id| valid_request_id(id))?;
                if self.question_requests.len() < MAX_QUESTIONS
                    && !self.question_requests.contains(id)
                {
                    self.question_requests.push(id.clone());
                }
                None
            }
            "serverRequest/resolved" => {
                let id = params.get("requestId")?;
                let index = self
                    .question_requests
                    .iter()
                    .position(|request| request == id)?;
                self.question_requests.swap_remove(index);
                None
            }
            "item/autoApprovalReview/completed"
                if params.pointer("/review/status")?.as_str()? == "denied" =>
            {
                let id = params.get("reviewId")?.as_str()?;
                return (!id.is_empty() && id.len() <= MAX_REVIEW_ID_BYTES)
                    .then(|| Observation::ReviewDenied(id.to_owned()));
            }
            _ => return None,
        };
        Some(Observation::Waiting {
            approval,
            question: self.status_question || !self.question_requests.is_empty(),
        })
    }
}

fn valid_request_id(id: &Value) -> bool {
    id.is_i64()
        || id
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.len() <= MAX_REVIEW_ID_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn structured_questions_track_the_owned_thread_and_each_request() {
        let mut attention = Attention::default();
        let wait = |question| {
            Some(Observation::Waiting {
                approval: None,
                question,
            })
        };
        let request = |id: Value| {
            json!({
                "id": id, "method": "item/tool/requestUserInput",
                "params": {"threadId": "owned", "questions": [{"question": "private"}]}
            })
        };
        let resolved = |thread, id: Value| {
            json!({
                "method": "serverRequest/resolved", "params": {"threadId": thread, "requestId": id}
            })
        };
        assert_eq!(attention.observe(&request(json!(1)), "other"), None);
        assert_eq!(attention.observe(&request(json!(1)), "owned"), wait(true));
        assert_eq!(attention.observe(&request(json!("1")), "owned"), wait(true));
        assert_eq!(
            attention.observe(&resolved("other", json!(1)), "owned"),
            None
        );
        assert_eq!(
            attention.observe(&resolved("owned", json!(1)), "owned"),
            wait(true)
        );
        assert_eq!(
            attention.observe(&resolved("owned", json!("1")), "owned"),
            wait(false)
        );
        assert_eq!(
            attention.observe(&resolved("owned", json!("1")), "owned"),
            None
        );
    }

    #[test]
    fn only_a_completed_denial_emits_a_redacted_notice() {
        let mut attention = Attention::default();
        let frame = |method, status| {
            json!({
                "method": method, "params": {
                    "threadId": "owned", "turnId": "turn", "reviewId": "receipt",
                    "review": {"status": status, "rationale": "private"},
                    "action": {"command": "private"}
                }
            })
        };
        let complete = "item/autoApprovalReview/completed";
        for status in ["approved", "aborted", "timedOut", "unknown"] {
            assert_eq!(attention.observe(&frame(complete, status), "owned"), None);
        }
        let denial = frame(complete, "denied");
        assert_eq!(attention.observe(&denial, "other"), None);
        assert_eq!(
            attention.observe(&frame("item/autoApprovalReview/started", "denied"), "owned"),
            None
        );
        assert_eq!(
            attention.observe(&denial, "owned"),
            Some(Observation::ReviewDenied("receipt".into()))
        );
    }
}
