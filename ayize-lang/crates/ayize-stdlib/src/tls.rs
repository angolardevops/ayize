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

/// As raízes do trust store do sistema. Em WASI não há nenhum, nem rede onde as usar.
pub(crate) fn system_roots() -> rustls::RootCertStore {
    #[cfg_attr(target_family = "wasm", allow(unused_mut))]
    let mut roots = rustls::RootCertStore::empty();
    #[cfg(not(target_family = "wasm"))]
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    roots
}

// ── servidor ───────────────────────────────────────────────────────────────────

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// Configuração TLS de um servidor: a cadeia de certificados e a chave privada, já validadas.
/// Barata de clonar (um `Arc`): cada ligação cria a sua `ServerConnection` a partir dela.
#[derive(Clone)]
pub struct TlsServer(Arc<ServerConfig>);

impl std::fmt::Debug for TlsServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TlsServer")
    }
}

impl TlsServer {
    /// Carrega a cadeia (`cert`: um ou mais `BEGIN CERTIFICATE`, o do servidor primeiro) e a
    /// chave (`key`: PKCS#8, PKCS#1/RSA ou SEC1/EC) de ficheiros PEM. Recusa com a causa: um
    /// ficheiro em falta, um PEM sem certificados ou sem chave, e uma chave que não corresponde
    /// ao certificado — antes de abrir o servidor, nunca a meio de um handshake.
    pub fn from_pem_files(cert: &str, key: &str) -> Result<TlsServer, String> {
        let cert_pem = std::fs::read(cert).map_err(|e| format!("cannot read TLS certificate `{cert}`: {e}"))?;
        let key_pem = std::fs::read(key).map_err(|e| format!("cannot read TLS key `{key}`: {e}"))?;
        Self::from_pem(&cert_pem, &key_pem).map_err(|e| format!("{e} (cert `{cert}`, key `{key}`)"))
    }

    /// Como [`from_pem_files`](Self::from_pem_files), a partir dos bytes PEM.
    pub fn from_pem(cert_pem: &[u8], key_pem: &[u8]) -> Result<TlsServer, String> {
        let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem)
            .collect::<Result<_, _>>()
            .map_err(|e| format!("invalid PEM in the TLS certificate file: {e}"))?;
        if chain.is_empty() {
            return Err("the TLS certificate file has no `BEGIN CERTIFICATE` block".to_string());
        }
        let key = PrivateKeyDer::from_pem_slice(key_pem)
            .map_err(|e| format!("no usable private key in the TLS key file (PKCS#8, PKCS#1 or SEC1 PEM): {e}"))?;
        let mut config = ServerConfig::builder_with_provider(Arc::new(provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS setup failed: {e}"))?
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .map_err(|e| match e {
                rustls::Error::InconsistentKeys(_) => {
                    "the TLS private key does not match the certificate (is the cert file's FIRST certificate the server's?)"
                        .to_string()
                }
                other => format!("invalid TLS certificate or key: {other}"),
            })?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(TlsServer(Arc::new(config)))
    }

    /// Faz o handshake numa ligação TCP já aceite. O socket deve ter um read timeout (cada
    /// leitura parada mais do que isso falha); `deadline` limita o handshake INTEIRO — um
    /// cliente que mande um byte de cada vez não segura a tarefa (anti slow-loris).
    pub fn accept(&self, mut tcp: TcpStream, deadline: Duration) -> Result<TlsStream, (TcpStream, String)> {
        let mut conn = match ServerConnection::new(self.0.clone()) {
            Ok(c) => c,
            Err(e) => return Err((tcp, format!("TLS setup failed: {e}"))),
        };
        let t0 = Instant::now();
        while conn.is_handshaking() {
            if t0.elapsed() > deadline {
                return Err((tcp, "TLS handshake timeout".to_string()));
            }
            if let Err(e) = conn.complete_io(&mut tcp) {
                return Err((tcp, format!("TLS handshake failed: {e}")));
            }
        }
        Ok(TlsStream(StreamOwned::new(conn, tcp)))
    }
}

/// Uma ligação TLS do lado servidor, depois do handshake: `Read`/`Write` em claro.
pub struct TlsStream(StreamOwned<ServerConnection, TcpStream>);

impl TlsStream {
    /// O socket por baixo (para timeouts).
    pub fn tcp(&self) -> &TcpStream {
        &self.0.sock
    }

    /// Fecha o TLS como deve ser (`close_notify`, para o cliente distinguir um fim legítimo de
    /// um corte) e devolve o socket para o fecho TCP.
    pub fn close(mut self) -> TcpStream {
        self.0.conn.send_close_notify();
        let _ = self.0.flush();
        self.0.sock
    }
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf) {
            // Um cliente que fecha o TCP sem `close_notify` (muitos fazem-no entre pedidos
            // keep-alive) é um fim de ligação, não um erro a tratar como dados truncados: o
            // `ConnReader` decide pelo que já tinha lido.
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
            r => r,
        }
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod server_tests {
    use super::*;
    use std::net::TcpListener;

    fn fixture(name: &str) -> Vec<u8> {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/tls").join(name);
        std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    /// Cliente rustls que só confia na CA de teste.
    fn client(addr: std::net::SocketAddr, host: &str) -> io::Result<StreamOwned<rustls::ClientConnection, TcpStream>> {
        let mut roots = rustls::RootCertStore::empty();
        for c in CertificateDer::pem_slice_iter(&fixture("ca.pem")) {
            roots.add(c.unwrap()).unwrap();
        }
        let cfg = client_builder().unwrap().with_root_certificates(roots).with_no_client_auth();
        let name = rustls::pki_types::ServerName::try_from(host.to_string()).unwrap();
        let conn = rustls::ClientConnection::new(Arc::new(cfg), name).map_err(io::Error::other)?;
        let tcp = TcpStream::connect(addr)?;
        tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
        Ok(StreamOwned::new(conn, tcp))
    }

    /// Servidor de eco de UMA mensagem sobre TLS, numa thread.
    fn eco(srv: TlsServer) -> std::net::SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            let (tcp, _) = l.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let Ok(mut s) = srv.accept(tcp, Duration::from_secs(5)) else { return };
            let mut buf = [0u8; 64];
            let n = s.read(&mut buf).unwrap();
            s.write_all(&buf[..n]).unwrap();
            let _ = s.close();
        });
        addr
    }

    #[test]
    fn handshake_e_eco_com_a_ca_de_teste() {
        // PKCS#8 + um só certificado; SEC1 + cadeia de dois; o SAN de nome e o de IP.
        for (cert, key, host) in [
            ("server.pem", "server.key", "localhost"),
            ("server-chain.pem", "server-sec1.key", "127.0.0.1"),
        ] {
            let srv = TlsServer::from_pem(&fixture(cert), &fixture(key)).unwrap();
            let addr = eco(srv);
            let mut c = client(addr, host).unwrap();
            c.write_all(b"ola tls").unwrap();
            let mut out = Vec::new();
            c.read_to_end(&mut out).unwrap(); // acaba com o close_notify do servidor
            assert_eq!(out, b"ola tls", "{cert} + {key} @ {host}");
        }
    }

    #[test]
    fn certificado_para_outro_nome_e_recusado_pelo_cliente() {
        let srv = TlsServer::from_pem(&fixture("server.pem"), &fixture("server.key")).unwrap();
        let addr = eco(srv);
        let mut c = client(addr, "exemplo.invalid").unwrap();
        let err = c.write_all(b"x").and_then(|_| c.flush()).and_then(|_| {
            let mut b = [0u8; 1];
            c.read(&mut b).map(|_| ())
        });
        assert!(err.is_err(), "o cliente devia recusar um certificado para outro nome");
    }

    #[test]
    fn erros_de_configuracao_com_causa() {
        let e = TlsServer::from_pem(&fixture("server.pem"), &fixture("other.key")).unwrap_err();
        assert!(e.contains("does not match"), "{e}");
        let e = TlsServer::from_pem(b"nada aqui", &fixture("server.key")).unwrap_err();
        assert!(e.contains("no `BEGIN CERTIFICATE`"), "{e}");
        let e = TlsServer::from_pem(&fixture("server.pem"), &fixture("server.pem")).unwrap_err();
        assert!(e.contains("no usable private key"), "{e}");
        let e = TlsServer::from_pem_files("/nao/existe.pem", "/nao/existe.key").unwrap_err();
        assert!(e.contains("cannot read TLS certificate `/nao/existe.pem`"), "{e}");
    }

    #[test]
    fn handshake_lento_expira() {
        let srv = TlsServer::from_pem(&fixture("server.pem"), &fixture("server.key")).unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let _cliente_mudo = TcpStream::connect(addr).unwrap(); // liga e não diz nada
        let (tcp, _) = l.accept().unwrap();
        tcp.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let t0 = Instant::now();
        let Err((_, e)) = srv.accept(tcp, Duration::from_millis(300)) else { panic!("devia falhar") };
        assert!(e.contains("TLS handshake"), "{e}");
        assert!(t0.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn http_em_claro_numa_porta_tls_falha_o_handshake() {
        let srv = TlsServer::from_pem(&fixture("server.pem"), &fixture("server.key")).unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let mut plain = TcpStream::connect(addr).unwrap();
        plain.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let (tcp, _) = l.accept().unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let Err((_, e)) = srv.accept(tcp, Duration::from_secs(2)) else { panic!("devia falhar") };
        assert!(e.contains("TLS handshake failed"), "{e}");
    }
}
