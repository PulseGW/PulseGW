//! TLS helpers for listener termination (rustls), including optional mTLS.

use std::fs::File;
use std::io::BufReader;
use std::sync::Arc;

use anyhow::{anyhow, Context};
use pulsegw_core::TlsConfig;
use rustls::pki_types::CertificateDer;
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig};
use tokio_rustls::TlsAcceptor;

fn load_certs(path: &str) -> anyhow::Result<Vec<CertificateDer<'static>>> {
    let file = File::open(path).with_context(|| format!("opening TLS cert {path}"))?;
    let mut reader = BufReader::new(file);
    let certs: Vec<_> = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("parsing TLS certificate PEM {path}"))?;
    if certs.is_empty() {
        return Err(anyhow!("no certificates found in {path}"));
    }
    Ok(certs)
}

/// Load a rustls [`TlsAcceptor`] from PEM cert/key paths.
///
/// When `client_ca_file` is set, clients must present a certificate signed by that CA.
pub fn load_tls_acceptor(tls: &TlsConfig) -> anyhow::Result<TlsAcceptor> {
    crate::forward::ensure_crypto_provider();
    let certs = load_certs(&tls.cert_file)?;
    let key_file =
        File::open(&tls.key_file).with_context(|| format!("opening TLS key {}", tls.key_file))?;
    let mut key_reader = BufReader::new(key_file);
    let key = rustls_pemfile::private_key(&mut key_reader)
        .context("parsing TLS private key PEM")?
        .ok_or_else(|| anyhow!("no private key found in {}", tls.key_file))?;

    let builder = ServerConfig::builder();
    let mut config = if let Some(ca_path) = tls.client_ca_file.as_deref().filter(|s| !s.is_empty()) {
        let ca_certs = load_certs(ca_path)?;
        let mut roots = RootCertStore::empty();
        for cert in ca_certs {
            roots
                .add(cert)
                .map_err(|e| anyhow!("invalid client CA cert in {ca_path}: {e}"))?;
        }
        let verifier = WebPkiClientVerifier::builder(Arc::new(roots))
            .build()
            .map_err(|e| anyhow!("building client cert verifier: {e}"))?;
        builder
            .with_client_cert_verifier(verifier)
            .with_single_cert(certs, key)
            .context("building rustls ServerConfig (mTLS)")?
    } else {
        builder
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .context("building rustls ServerConfig")?
    };

    // Prefer HTTP/2 (gRPC) then fall back to HTTP/1.1.
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    Ok(TlsAcceptor::from(Arc::new(config)))
}
