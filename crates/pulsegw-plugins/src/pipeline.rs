use std::sync::Arc;

use http::{Request, Response};

use crate::context::ProxyContext;
use crate::error::PluginResult;
use crate::trait_plugin::{BoxBody, Plugin, PluginAction};

/// Run request-phase plugins in order; stop on ShortCircuit.
pub async fn run_request_plugins(
    plugins: &[Arc<dyn Plugin>],
    ctx: &mut ProxyContext,
    req: &mut Request<BoxBody>,
) -> PluginResult<Option<Response<BoxBody>>> {
    for plugin in plugins {
        match plugin.on_request(ctx, req).await? {
            PluginAction::Continue => {}
            PluginAction::ShortCircuit(resp) => return Ok(Some(resp)),
        }
    }
    Ok(None)
}

/// Run response-phase plugins in reverse order (onion model).
pub async fn run_response_plugins(
    plugins: &[Arc<dyn Plugin>],
    ctx: &mut ProxyContext,
    res: &mut Response<BoxBody>,
) -> PluginResult<()> {
    for plugin in plugins.iter().rev() {
        plugin.on_response(ctx, res).await?;
    }
    Ok(())
}
