use thiserror::Error;

#[derive(Debug, Error)]
pub enum PluginError {
    #[error("plugin '{0}' configuration error: {1}")]
    Config(String, String),

    #[error("plugin '{0}' runtime error: {1}")]
    Runtime(String, String),

    #[error("unknown plugin: {0}")]
    Unknown(String),
}

pub type PluginResult<T> = Result<T, PluginError>;
