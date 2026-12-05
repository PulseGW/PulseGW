//! TLS helpers for listener termination (rustls).

use std::fs::File;
use std::io::BufReader;
use std::sync::Arc;

use anyhow::{anyhow, Context};
use pulsegw_core::TlsConfig;
use rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;

/// Load a rustls [`TlsAcceptor`] from PEM cert/key paths.
pub fn load_tls_acceptor(tls: &TlsConfig) -> anyhow::Result<TlsAcceptor> {
    crate::forward::ensure_crypto_provider();
    let cert_file = File::open(&tls.cert_file)
        .with_context(|| format!("opening TLS cert {}", tls.cert_file))?;
    let key_file =
        File::open(&tls.key_file).with_context(|| format!("opening TLS key {}", tls.key_file))?;

    let mut cert_reader = BufReader::new(cert_file);
    let mut key_reader = BufReader::new(key_file);

    let certs: Vec<_> = rustls_pemfile::certs(&mut cert_reader)
        .collect::<Result<Vec<_>, _>>()
        .context("parsing TLS certificate PEM")?;
    if certs.is_empty() {
        return Err(anyhow!("no certificates found in {}", tls.cert_file));
    }

    let key = rustls_pemfile::private_key(&mut key_reader)
        .context("parsing TLS private key PEM")?
        .ok_or_else(|| anyhow!("no private key found in {}", tls.key_file))?;

    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("building rustls ServerConfig")?;
    // Prefer HTTP/2 (gRPC) then fall back to HTTP/1.1.
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    Ok(TlsAcceptor::from(Arc::new(config)))
}
