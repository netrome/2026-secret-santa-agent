//! Minimal OpenAI-compatible chat-completions client (NEAR AI).

use std::time::Duration;

use serde_json::{Value, json};

pub struct Llm {
    http: reqwest::Client,
    url: String,
    api_key: String,
    model: String,
}

impl Llm {
    pub fn new(base_url: &str, api_key: String, model: String) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(90))
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        Ok(Self {
            http,
            url: format!("{}/chat/completions", base_url.trim_end_matches('/')),
            api_key,
            model,
        })
    }

    /// One completion. Returns the assistant message object (`content`,
    /// maybe `tool_calls`).
    pub async fn chat(&self, messages: &[Value], tools: Option<&Value>) -> Result<Value, String> {
        let mut body = json!({
            "model": self.model,
            "messages": messages,
        });
        if let Some(tools) = tools {
            body["tools"] = tools.clone();
        }
        let response = self
            .http
            .post(&self.url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("llm request: {e}"))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| format!("llm response: {e}"))?;
        if !status.is_success() {
            let snippet: String = text.chars().take(500).collect();
            return Err(format!("llm {status}: {snippet}"));
        }
        let mut parsed: Value =
            serde_json::from_str(&text).map_err(|e| format!("llm response json: {e}"))?;
        match parsed.pointer_mut("/choices/0/message") {
            Some(message) if message.is_object() => Ok(message.take()),
            _ => Err("llm response has no choices[0].message".to_string()),
        }
    }
}

/// The visible text of an assistant message: reasoning models served over
/// OpenAI-compatible endpoints often leave `<think>…</think>` in `content`.
pub fn visible_text(message: &Value) -> String {
    let mut text = message["content"].as_str().unwrap_or_default().to_string();
    while let Some(start) = text.find("<think>") {
        match text[start..].find("</think>") {
            Some(end) => text.replace_range(start..start + end + "</think>".len(), ""),
            None => text.truncate(start),
        }
    }
    text.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_text_drops_reasoning() {
        let message = json!({"content": "<think>hmm\nok</think>\n\nHej agent. <think>cut"});
        assert_eq!(visible_text(&message), "Hej agent.");
        assert_eq!(visible_text(&json!({"content": null})), "");
    }
}
