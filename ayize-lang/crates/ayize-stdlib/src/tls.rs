//! Ponto ÚNICO de configuração do TLS (`rustls`), partilhado por `http`, `postgres` e `mysql`.
//!
//! O provider é o `ring` de propósito: não exige toolchain C/CMake extra (ao contrário do
//! `aws-lc-rs`), o que mantém o binário self-contained. O rustls ≥0.23.48 marca-o como
//! *deprecated* só por não ter troca de chaves pós-quântica; a excepção ao lint vive AQUI, e
//! mudar de provider é mudar esta função.

use rustls::crypto::CryptoProvider;
use rustls::{ClientConfig, ConfigBuilder, WantsVerifier};
use std::sync::Arc;

/// O provider de cripto da Ayize.
#[allow(deprecated)] // ver a nota do módulo: `ring` sem pós-quântico é uma escolha consciente.
pub(crate) fn provider() -> CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Builder de cliente com o provider da Ayize e as versões seguras por omissão (TLS 1.2/1.3).
pub(crate) fn client_builder() -> Result<ConfigBuilder<ClientConfig, WantsVerifier>, String> {
    ClientConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS setup failed: {e}"))
}
