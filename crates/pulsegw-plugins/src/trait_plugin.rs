use async_trait::async_trait;
use bytes::Bytes;
use http::{Request, Response};
use http_body_util::Full;

use crate::context::ProxyContext;
use crate::error::PluginResult;

pub type BoxBody = Full<Bytes>;

#[derive(Debug)]
pub enum PluginAction {
    Continue,
    ShortCircuit(Response<BoxBody>),
}

/// Trait implemented by all request/response plugins.
#[async_trait]
pub trait Plugin: Send + Sync {
    fn name(&self) -> &str;

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction>;

    async fn on_response(
        &self,
        _ctx: &mut ProxyContext,
        _res: &mut Response<BoxBody>,
    ) -> PluginResult<()> {
        Ok(())
    }
}

/// Factory that builds a plugin instance from JSON config.
pub trait PluginFactory: Send + Sync {
    fn name(&self) -> &'static str;
    fn create(&self, config: &serde_json::Value) -> PluginResult<std::sync::Arc<dyn Plugin>>;
}
