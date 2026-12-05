/// Which Admin HTTP surface to expose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AdminSurface {
    /// Full control plane (CRUD + reload).
    #[default]
    Full,
    /// Data-plane sidecar: health + metrics (+ optional read-only lists).
    Observability,
}
