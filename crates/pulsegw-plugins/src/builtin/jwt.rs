use std::sync::Arc;

use async_trait::async_trait;
use http::{header, Request, StatusCode};
use jsonwebtoken::{decode, Algorithm, DecodingKey, Validation};
use serde::{Deserialize, Serialize};

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize)]
struct JwtConfig {
    secret: String,
    #[serde(default = "default_header")]
    header: String,
    #[serde(default = "default_prefix")]
    prefix: String,
}

fn default_header() -> String {
    "Authorization".into()
}

fn default_prefix() -> String {
    "Bearer ".into()
}

#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: Option<String>,
    exp: Option<usize>,
}

pub struct JwtAuthPlugin {
    secret: String,
    header: String,
    prefix: String,
}

#[async_trait]
impl Plugin for JwtAuthPlugin {
    fn name(&self) -> &str {
        "jwt-auth"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let raw = req
            .headers()
            .get(&self.header)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");

        let token = if raw.starts_with(&self.prefix) {
            &raw[self.prefix.len()..]
        } else {
            raw
        };

        if token.is_empty() {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::UNAUTHORIZED,
                r#"{"error":"missing jwt"}"#,
            )));
        }

        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_exp = true;

        match decode::<Claims>(
            token,
            &DecodingKey::from_secret(self.secret.as_bytes()),
            &validation,
        ) {
            Ok(data) => {
                if let Some(sub) = data.claims.sub {
                    ctx.set_ext("jwt.sub", sub);
                }
                // Strip hop auth header optionally — keep for upstream by default.
                let _ = header::AUTHORIZATION;
                Ok(PluginAction::Continue)
            }
            Err(e) => Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::UNAUTHORIZED,
                &format!(r#"{{"error":"invalid jwt","detail":"{e}"}}"#),
            ))),
        }
    }
}

pub struct JwtAuthFactory;

impl PluginFactory for JwtAuthFactory {
    fn name(&self) -> &'static str {
        "jwt-auth"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: JwtConfig = serde_json::from_value(config.clone()).map_err(|e| {
            PluginError::Config("jwt-auth".into(), e.to_string())
        })?;
        if cfg.secret.is_empty() {
            return Err(PluginError::Config(
                "jwt-auth".into(),
                "secret is required".into(),
            ));
        }
        Ok(Arc::new(JwtAuthPlugin {
            secret: cfg.secret,
            header: cfg.header,
            prefix: cfg.prefix,
        }))
    }
}
