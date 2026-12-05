//! Redact PII patterns from request JSON bodies before upstream.

use std::sync::Arc;

use async_trait::async_trait;
use http::Request;
use http_body_util::BodyExt;
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{full_body, BoxBody, Plugin, PluginAction, PluginFactory};

#[derive(Clone, Debug, Deserialize)]
struct PromptRedactionConfig {
    /// Built-in pattern names: `email`, `iban`, `phone`, `ssn`, plus literal substrings.
    #[serde(default)]
    patterns: Vec<String>,
    #[serde(default = "default_replacement")]
    replacement: String,
}

fn default_replacement() -> String {
    "[REDACTED]".into()
}

fn redact_email(s: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            // walk left for local, right for domain
            let mut start = i;
            while start > 0
                && (bytes[start - 1].is_ascii_alphanumeric()
                    || matches!(bytes[start - 1], b'.' | b'_' | b'%' | b'+' | b'-'))
            {
                start -= 1;
            }
            let mut end = i + 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'.' | b'-'))
            {
                end += 1;
            }
            if start < i && end > i + 1 && end - start > 3 {
                out.push_str(replacement);
                i = end;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn redact_iban(s: &str, replacement: &str) -> String {
    // Rough IBAN: 2 letters + 2 digits + 11..30 alnum
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if i + 15 <= chars.len()
            && chars[i].is_ascii_alphabetic()
            && chars[i + 1].is_ascii_alphabetic()
            && chars[i + 2].is_ascii_digit()
            && chars[i + 3].is_ascii_digit()
        {
            let mut j = i + 4;
            while j < chars.len() && chars[j].is_ascii_alphanumeric() && j - i < 34 {
                j += 1;
            }
            if j - i >= 15 {
                out.push_str(replacement);
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn redact_phone(s: &str, replacement: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() || chars[i] == '+' {
            let mut j = i;
            let mut digits = 0;
            while j < chars.len()
                && (chars[j].is_ascii_digit()
                    || matches!(chars[j], '+' | '-' | ' ' | '(' | ')'))
            {
                if chars[j].is_ascii_digit() {
                    digits += 1;
                }
                j += 1;
            }
            if digits >= 10 {
                out.push_str(replacement);
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn redact_ssn(s: &str, replacement: &str) -> String {
    // ###-##-####
    let mut out = String::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i + 11 <= chars.len() {
        if chars[i].is_ascii_digit()
            && chars[i + 1].is_ascii_digit()
            && chars[i + 2].is_ascii_digit()
            && chars[i + 3] == '-'
            && chars[i + 4].is_ascii_digit()
            && chars[i + 5].is_ascii_digit()
            && chars[i + 6] == '-'
            && chars[i + 7].is_ascii_digit()
            && chars[i + 8].is_ascii_digit()
            && chars[i + 9].is_ascii_digit()
            && chars[i + 10].is_ascii_digit()
        {
            out.push_str(replacement);
            i += 11;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    while i < chars.len() {
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn apply_patterns(mut text: String, patterns: &[String], replacement: &str) -> String {
    for p in patterns {
        match p.to_ascii_lowercase().as_str() {
            "email" => text = redact_email(&text, replacement),
            "iban" => text = redact_iban(&text, replacement),
            "phone" => text = redact_phone(&text, replacement),
            "ssn" => text = redact_ssn(&text, replacement),
            other if !other.is_empty() => {
                text = text.replace(other, replacement);
            }
            _ => {}
        }
    }
    text
}

pub struct PromptRedactionPlugin {
    patterns: Vec<String>,
    replacement: String,
}

#[async_trait]
impl Plugin for PromptRedactionPlugin {
    fn name(&self) -> &str {
        "prompt-redaction"
    }

    async fn on_request(
        &self,
        _ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        if self.patterns.is_empty() {
            return Ok(PluginAction::Continue);
        }
        let body = std::mem::replace(req.body_mut(), full_body(""));
        let collected = body
            .collect()
            .await
            .map_err(|e| PluginError::Runtime("prompt-redaction".into(), e.to_string()))?;
        let bytes = collected.to_bytes();
        let text = String::from_utf8_lossy(&bytes);
        let redacted = apply_patterns(text.into_owned(), &self.patterns, &self.replacement);
        *req.body_mut() = full_body(redacted);
        Ok(PluginAction::Continue)
    }
}

pub struct PromptRedactionFactory;

impl PluginFactory for PromptRedactionFactory {
    fn name(&self) -> &'static str {
        "prompt-redaction"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: PromptRedactionConfig = if config.is_null() {
            PromptRedactionConfig {
                patterns: vec!["email".into(), "iban".into()],
                replacement: default_replacement(),
            }
        } else {
            serde_json::from_value(config.clone()).map_err(|e| {
                PluginError::Config("prompt-redaction".into(), e.to_string())
            })?
        };
        Ok(Arc::new(PromptRedactionPlugin {
            patterns: cfg.patterns,
            replacement: cfg.replacement,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_email_and_iban() {
        let s = apply_patterns(
            "mail me at a@b.co and IBAN DE89370400440532013000 thanks".into(),
            &["email".into(), "iban".into()],
            "[X]",
        );
        assert!(!s.contains("a@b.co"));
        assert!(!s.contains("DE89370400440532013000"));
        assert!(s.contains("[X]"));
    }
}
