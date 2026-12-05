use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("route not found: {0}")]
    RouteNotFound(String),

    #[error("upstream not found: {0}")]
    UpstreamNotFound(String),

    #[error("no healthy upstream peers for '{0}'")]
    NoHealthyPeers(String),

    #[error("invalid route URI '{uri}': {source}")]
    InvalidRouteUri {
        uri: String,
        #[source]
        source: matchit::InsertError,
    },

    #[error("duplicate route id: {0}")]
    DuplicateRoute(String),

    #[error("duplicate upstream id: {0}")]
    DuplicateUpstream(String),

    #[error("route '{route}' references missing upstream '{upstream}'")]
    OrphanUpstream { route: String, upstream: String },

    #[error("upstream '{0}' has no nodes")]
    EmptyUpstream(String),

    #[error("validation error: {0}")]
    Validation(String),
}

pub type CoreResult<T> = Result<T, CoreError>;
