//! Cliente mínimo de armazenamento de objectos compatível com S3 (AEP-0035 F4): `GET` com
//! `Range`, `HEAD`, `PUT` e listagem por prefixo, assinados com SigV4.
//!
//! PORQUÊ: um `scan_*` sobre `s3://` tem de ler só o que precisa (o *footer* e os row groups de um
//! Parquet, um pedaço de CSV de cada vez), por isso toda a leitura é por intervalos. O cliente usa o
//! do `http` (pool de ligações, TLS, tectos), sem crates novas.
//!
//! Escolhas:
//! - **Configuração só pelo ambiente**, como os clientes da AWS: `AWS_ACCESS_KEY_ID`,
//!   `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, `AWS_REGION` (ou `AWS_DEFAULT_REGION`) e
//!   `AWS_ENDPOINT_URL` (MinIO, R2, …). Sem IAM, STS nem o serviço de metadados da máquina.
//! - **Sem `AWS_ENDPOINT_URL`** o bucket vai no nome do host (`bucket.s3.região.amazonaws.com`);
//!   **com** ele, vai no caminho (`endpoint/bucket/chave`), que é o que os servidores compatíveis
//!   aceitam sem DNS próprio. O host do *endpoint* fica autorizado na guarda SSRF: foi quem corre o
//!   programa que o escolheu.
//! - **Sem multipart**: um `PUT` manda o objecto inteiro (até 5 GB), lido para memória.

use crate::codes::{err, Code};
use crate::hash::{hmac_sha256, sha256_hex};
use crate::netsec::{AllowHost, Limits};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

/// Bytes por pedido numa leitura sequencial.
pub const CHUNK: usize = 8 * 1024 * 1024;

/// `s3://bucket/chave`. Numa listagem, a chave é um prefixo (e pode ser vazia).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S3Url {
    pub bucket: String,
    pub key: String,
}

impl std::fmt::Display for S3Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "s3://{}/{}", self.bucket, self.key)
    }
}

pub fn is_s3(path: &str) -> bool {
    path.starts_with("s3://")
}

pub fn parse_url(url: &str) -> Result<S3Url, String> {
    let bad = |why: &str| err(Code::E0534, format!("invalid S3 URL `{url}`: {why} (expected s3://bucket/key)"));
    let rest = url.strip_prefix("s3://").ok_or_else(|| bad("missing s3://"))?;
    let (bucket, key) = rest.split_once('/').unwrap_or((rest, ""));
    // As regras dos nomes de bucket da AWS: sem isto, um bucket com `@` ou `/` mudava o host.
    let ok = (3..=63).contains(&bucket.len())
        && bucket.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && bucket.starts_with(|c: char| c.is_ascii_alphanumeric())
        && bucket.ends_with(|c: char| c.is_ascii_alphanumeric());
    if !ok {
        return Err(bad("the bucket name must be 3-63 lowercase letters, digits, `-` or `.`"));
    }
    Ok(S3Url { bucket: bucket.to_string(), key: key.to_string() })
}

// ── assinatura SigV4 ─────────────────────────────────────────────────────────

/// Codifica como a SigV4 pede: tudo menos `A-Za-z0-9-_.~` (e `/`, quando `keep_slash`).
fn uri_encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') || (b == b'/' && keep_slash) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn canonical_query(q: &[(String, String)]) -> String {
    let mut v: Vec<(String, String)> = q.iter().map(|(k, v)| (uri_encode(k, false), uri_encode(v, false))).collect();
    v.sort();
    v.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// As credenciais e a região com que se assina.
#[derive(Clone)]
pub struct Keys {
    pub access: String,
    pub secret: String,
    pub region: String,
}

/// O valor do cabeçalho `Authorization` (SigV4). `headers` são os que se assinam (nomes em
/// minúsculas), `amz_date` é `AAAAMMDDTHHMMSSZ`, `path` já vem codificado.
pub fn authorization(
    keys: &Keys,
    method: &str,
    path: &str,
    query: &str,
    headers: &[(String, String)],
    payload_hash: &str,
    amz_date: &str,
) -> String {
    let mut hs: Vec<(String, String)> =
        headers.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.split_whitespace().collect::<Vec<_>>().join(" "))).collect();
    hs.sort();
    let signed = hs.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
    let canon_h: String = hs.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let creq = format!("{method}\n{path}\n{query}\n{canon_h}\n{signed}\n{payload_hash}");
    let date = amz_date.get(..8).unwrap_or(amz_date);
    let scope = format!("{date}/{}/s3/aws4_request", keys.region);
    let sts = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}", sha256_hex(creq.as_bytes()));
    let mut k = hmac_sha256(format!("AWS4{}", keys.secret).as_bytes(), date.as_bytes());
    for part in [keys.region.as_str(), "s3", "aws4_request"] {
        k = hmac_sha256(&k, part.as_bytes());
    }
    let sig = hex(&hmac_sha256(&k, sts.as_bytes()));
    format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={sig}", keys.access)
}

fn amz_now() -> String {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (y, mo, d, h, mi, s, _) = crate::time::civil(unix);
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z")
}

// ── cliente ──────────────────────────────────────────────────────────────────

/// Um objecto de uma listagem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub key: String,
    pub size: u64,
}

/// Uma resposta HTTP.
struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
    }
}

pub struct Client {
    keys: Keys,
    token: Option<String>,
    /// `(tls, host, porta, caminho base)` do `AWS_ENDPOINT_URL`.
    endpoint: Option<(bool, String, u16, String)>,
    limits: Limits,
}

impl std::fmt::Debug for Client {
    /// Sem os segredos: um `{:?}` num log nunca os mostra.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "s3::Client(region: {}, endpoint: {:?})", self.keys.region, self.endpoint)
    }
}

impl Client {
    /// O cliente que o ambiente descreve. Falta de credenciais é um erro que diz que variáveis pôr.
    pub fn from_env() -> Result<Client, String> {
        Client::from_vars(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
    }

    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Client, String> {
        let need = |k: &str| {
            var(k).ok_or_else(|| {
                err(Code::E0536, format!("s3: {k} is not set (s3:// needs AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY in the environment)"))
            })
        };
        let keys = Keys {
            access: need("AWS_ACCESS_KEY_ID")?,
            secret: need("AWS_SECRET_ACCESS_KEY")?,
            region: var("AWS_REGION").or_else(|| var("AWS_DEFAULT_REGION")).unwrap_or_else(|| "us-east-1".into()),
        };
        // Um pedido traz no máximo um pedaço, mais os cabeçalhos.
        let mut limits = Limits { max_body_bytes: CHUNK + 64 * 1024, ..Limits::default() };
        let endpoint = match var("AWS_ENDPOINT_URL") {
            None => None,
            Some(u) => {
                let (tls, host, port, path) = crate::http::parse_url(&u)
                    .map_err(|e| err(Code::E0534, format!("s3: invalid AWS_ENDPOINT_URL `{u}`: {e}")))?;
                limits.allow_hosts.push(AllowHost { host: host.to_ascii_lowercase(), port: Some(port) });
                Some((tls, host, port, path.trim_end_matches('/').to_string()))
            }
        };
        Ok(Client { keys, token: var("AWS_SESSION_TOKEN"), endpoint, limits })
    }

    /// `(url, valor do Host, caminho codificado)`.
    fn target(&self, bucket: &str, key: &str, query: &str) -> (String, String, String) {
        let q = if query.is_empty() { String::new() } else { format!("?{query}") };
        match &self.endpoint {
            Some((tls, host, port, base)) => {
                let path = format!("{base}/{bucket}/{}", uri_encode(key, true));
                let default = if *tls { 443 } else { 80 };
                let name = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.clone() };
                let h = if *port == default { name } else { format!("{name}:{port}") };
                let scheme = if *tls { "https" } else { "http" };
                (format!("{scheme}://{h}{path}{q}"), h, path)
            }
            None => {
                let h = format!("{bucket}.s3.{}.amazonaws.com", self.keys.region);
                let path = format!("/{}", uri_encode(key, true));
                (format!("https://{h}{path}{q}"), h, path)
            }
        }
    }

    fn send(
        &self,
        method: &str,
        bucket: &str,
        key: &str,
        query: &[(String, String)],
        extra: &[(&str, String)],
        body: Option<&[u8]>,
    ) -> Result<Resp, String> {
        let q = canonical_query(query);
        let (url, host, path) = self.target(bucket, key, &q);
        let hash = sha256_hex(body.unwrap_or(b""));
        let date = amz_now();
        let mut hs: Vec<(String, String)> = vec![
            ("host".into(), host),
            ("x-amz-content-sha256".into(), hash.clone()),
            ("x-amz-date".into(), date.clone()),
        ];
        if let Some(t) = &self.token {
            hs.push(("x-amz-security-token".into(), t.clone()));
        }
        hs.extend(extra.iter().map(|(k, v)| (k.to_string(), v.clone())));
        let auth = authorization(&self.keys, method, &path, &q, &hs, &hash, &date);
        hs.push(("authorization".into(), auth));
        crate::http::request_full(method, &url, &hs, body, &self.limits)
            .map(|(status, headers, body)| Resp { status, headers, body })
            .map_err(|e| err(Code::E0536, format!("s3: {method} s3://{bucket}/{key}: {e}")))
    }

    /// O erro de uma resposta que não é 2xx, com o código e a mensagem do servidor.
    fn fail(&self, what: &str, u: &str, status: u16, body: &[u8]) -> String {
        let xml = String::from_utf8_lossy(body);
        let detail = match (tag(&xml, "Code"), tag(&xml, "Message")) {
            (Some(c), Some(m)) => format!("{c}: {m}"),
            (Some(c), None) => c,
            _ => match status {
                404 => "no such object or bucket".into(),
                403 => "access denied (check AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY and AWS_REGION)".into(),
                301 | 307 => "the bucket is in another region (set AWS_REGION)".into(),
                _ => "unexpected response".into(),
            },
        };
        err(Code::E0536, format!("s3: could not {what} '{u}': {detail} (HTTP {status})"))
    }

    /// O tamanho do objecto e a sua `ETag` (a versão que se vai ler).
    pub fn stat(&self, u: &S3Url) -> Result<(u64, Option<String>), String> {
        need_key(u)?;
        let r = self.send("HEAD", &u.bucket, &u.key, &[], &[], None)?;
        if r.status != 200 {
            return Err(self.fail("open", &u.to_string(), r.status, &r.body));
        }
        let len = r
            .header("content-length")
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| err(Code::E0536, format!("s3: '{u}': the server did not send Content-Length")))?;
        Ok((len, r.header("etag").map(str::to_string)))
    }

    /// `len` bytes a partir de `start` (um pedido por cada [`CHUNK`]). Com `etag`, um objecto que
    /// mudou desde que se abriu é um erro: juntar pedaços de duas versões dava dados corrompidos.
    pub fn get_range(&self, u: &S3Url, etag: Option<&str>, start: u64, len: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let a = start + out.len() as u64;
            let n = (len - out.len()).min(CHUNK);
            let mut extra = vec![("range", format!("bytes={a}-{}", a + n as u64 - 1))];
            if let Some(t) = etag {
                extra.push(("if-match", t.to_string()));
            }
            let r = self.send("GET", &u.bucket, &u.key, &[], &extra, None)?;
            if r.status == 412 {
                return Err(err(Code::E0536, format!("s3: '{u}' changed while it was being read")));
            }
            // 200 num pedido com Range: o servidor ignorou-o e mandou o objecto desde o início.
            // Usá-lo dava bytes errados em silêncio.
            if r.status != 206 {
                return Err(if r.status == 200 {
                    err(Code::E0536, format!("s3: '{u}': the server ignored the Range header (HTTP 200)"))
                } else {
                    self.fail("read", &u.to_string(), r.status, &r.body)
                });
            }
            if r.body.len() != n {
                return Err(err(
                    Code::E0536,
                    format!("s3: '{u}': asked for {n} bytes at {a}, got {}", r.body.len()),
                ));
            }
            out.extend_from_slice(&r.body);
        }
        Ok(out)
    }

    /// O objecto inteiro, aos pedaços e sempre da mesma versão.
    pub fn get(&self, u: &S3Url) -> Result<Vec<u8>, String> {
        let (size, etag) = self.stat(u)?;
        let len = usize::try_from(size).map_err(|_| err(Code::E0536, format!("s3: '{u}' does not fit in memory")))?;
        self.get_range(u, etag.as_deref(), 0, len)
    }

    /// Escreve o objecto inteiro.
    pub fn put(&self, u: &S3Url, body: &[u8]) -> Result<(), String> {
        need_key(u)?;
        let r = self.send("PUT", &u.bucket, &u.key, &[], &[], Some(body))?;
        if !(200..300).contains(&r.status) {
            return Err(self.fail("write", &u.to_string(), r.status, &r.body));
        }
        Ok(())
    }

    /// Os objectos cuja chave começa pelo prefixo de `u`, por ordem de chave (todas as páginas).
    pub fn list(&self, u: &S3Url) -> Result<Vec<Object>, String> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut q = vec![("list-type".to_string(), "2".to_string()), ("prefix".to_string(), u.key.clone())];
            if let Some(t) = &token {
                q.push(("continuation-token".into(), t.clone()));
            }
            let r = self.send("GET", &u.bucket, "", &q, &[], None)?;
            if r.status != 200 {
                return Err(self.fail("list", &u.to_string(), r.status, &r.body));
            }
            let xml = String::from_utf8(r.body)
                .map_err(|_| err(Code::E0536, format!("s3: '{u}': the listing is not UTF-8")))?;
            let mut rest = xml.as_str();
            while let Some(i) = rest.find("<Contents>") {
                let block = &rest[i..];
                let end = block
                    .find("</Contents>")
                    .ok_or_else(|| err(Code::E0536, format!("s3: '{u}': the listing is cut short")))?;
                let c = &block[..end];
                let (Some(key), Some(size)) = (tag(c, "Key"), tag(c, "Size").and_then(|s| s.trim().parse().ok())) else {
                    return Err(err(Code::E0536, format!("s3: '{u}': the listing has an entry without Key or Size")));
                };
                out.push(Object { key, size });
                rest = &block[end..];
            }
            if tag(&xml, "IsTruncated").as_deref() != Some("true") {
                break;
            }
            let next = tag(&xml, "NextContinuationToken")
                .ok_or_else(|| err(Code::E0536, format!("s3: '{u}': a truncated listing without a continuation token")))?;
            if token.as_deref() == Some(next.as_str()) {
                return Err(err(Code::E0536, format!("s3: '{u}': the listing repeats the same page")));
            }
            token = Some(next);
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(out)
    }

    /// Descarrega para um ficheiro local, aos pedaços. Devolve os bytes escritos.
    pub fn download(&self, u: &S3Url, dest: &str) -> Result<u64, String> {
        if is_s3(dest) {
            return Err(err(Code::E0534, format!("s3: the download target must be a local path, got '{dest}'")));
        }
        let (size, etag) = self.stat(u)?;
        let (tmp, mut f) = crate::scan::TempTarget::create(dest)?;
        let io = |e: std::io::Error| err(Code::E0536, format!("could not write '{dest}': {e}"));
        let mut at = 0u64;
        while at < size {
            let n = (size - at).min(CHUNK as u64) as usize;
            f.write_all(&self.get_range(u, etag.as_deref(), at, n)?).map_err(io)?;
            at += n as u64;
        }
        f.flush().map_err(io)?;
        drop(f);
        tmp.commit()?;
        Ok(size)
    }

    /// Envia um ficheiro local. Devolve os bytes enviados.
    pub fn upload(&self, path: &Path, u: &S3Url) -> Result<u64, String> {
        const MAX: u64 = 5 * 1024 * 1024 * 1024;
        let open = |e: std::io::Error| err(Code::E0536, format!("could not read '{}': {e}", path.display()));
        let len = std::fs::metadata(path).map_err(open)?.len();
        if len > MAX {
            return Err(err(
                Code::E0536,
                format!("s3: '{}' has {len} bytes; one object is limited to 5 GB (multipart uploads are not supported)", path.display()),
            ));
        }
        let body = std::fs::read(path).map_err(open)?;
        self.put(u, &body)?;
        Ok(body.len() as u64)
    }
}

pub(crate) fn need_key(u: &S3Url) -> Result<(), String> {
    if u.key.is_empty() || u.key.ends_with('/') {
        return Err(err(Code::E0534, format!("s3: '{u}' names a bucket or a prefix, not an object")));
    }
    Ok(())
}

/// O texto do primeiro `<name>…</name>`, com as entidades XML resolvidas.
fn tag(xml: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let a = xml.find(&open)? + open.len();
    let b = a + xml[a..].find(&format!("</{name}>"))?;
    Some(unescape(&xml[a..b]))
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';') else { break };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => out.push(c),
            None => out.push_str(&rest[..=end]),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

// ── leitura ──────────────────────────────────────────────────────────────────

/// Um objecto aberto para leitura: o cliente, o URL e o tamanho.
#[derive(Clone, Debug)]
pub struct S3Object {
    pub client: Arc<Client>,
    pub url: S3Url,
    pub len: u64,
    etag: Option<String>,
}

impl S3Object {
    pub fn open(client: Arc<Client>, url: S3Url) -> Result<S3Object, String> {
        let (len, etag) = client.stat(&url)?;
        Ok(S3Object { client, url, len, etag })
    }

    pub fn get_range(&self, start: u64, len: usize) -> Result<Vec<u8>, String> {
        self.client.get_range(&self.url, self.etag.as_deref(), start, len)
    }

    /// Um leitor a partir de `start`, que pede um [`CHUNK`] de cada vez.
    pub fn reader(&self, start: u64) -> S3Reader {
        S3Reader { obj: self.clone(), pos: start, buf: Vec::new(), at: 0 }
    }
}

/// Leitura sequencial (com `seek`) de um objecto. A memória é a de um pedaço.
pub struct S3Reader {
    obj: S3Object,
    /// Posição no objecto do próximo byte a entregar.
    pos: u64,
    buf: Vec<u8>,
    /// Quanto de `buf` já se entregou.
    at: usize,
}

impl Read for S3Reader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() || self.pos >= self.obj.len {
            return Ok(0);
        }
        if self.at >= self.buf.len() {
            let n = (self.obj.len - self.pos).min(CHUNK as u64) as usize;
            self.buf = self.obj.get_range(self.pos, n).map_err(std::io::Error::other)?;
            self.at = 0;
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for S3Reader {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let target = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.obj.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        }
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before the start"))?;
        // Dentro do pedaço que já temos, não se volta a pedir.
        let start = self.pos - self.at as u64;
        if target >= start && target <= start + self.buf.len() as u64 {
            self.at = (target - start) as usize;
        } else {
            self.buf.clear();
            self.at = 0;
        }
        self.pos = target;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sigv4_do_exemplo_da_documentacao_da_aws() {
        // "Authenticating Requests: Using the Authorization Header", exemplo GET Object.
        let keys = Keys {
            access: "AKIAIOSFODNN7EXAMPLE".into(),
            secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            region: "us-east-1".into(),
        };
        let empty = sha256_hex(b"");
        let hs = [
            ("host", "examplebucket.s3.amazonaws.com"),
            ("range", "bytes=0-9"),
            ("x-amz-content-sha256", empty.as_str()),
            ("x-amz-date", "20130524T000000Z"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let a = authorization(&keys, "GET", "/test.txt", "", &hs, &empty, "20130524T000000Z");
        assert!(a.ends_with("Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"), "{a}");
        assert!(a.contains("SignedHeaders=host;range;x-amz-content-sha256;x-amz-date"), "{a}");
    }

    #[test]
    fn urls_e_enderecos() {
        assert_eq!(parse_url("s3://meu-balde/a/b c.csv").unwrap().key, "a/b c.csv");
        assert_eq!(parse_url("s3://balde").unwrap().key, "");
        for u in ["s3://", "s3:///x", "s3://AB/x", "s3://a@evil.com/x", "http://x/y"] {
            assert!(parse_url(u).unwrap_err().contains("E0534"), "{u}");
        }
        let vars = |ep: Option<&'static str>| {
            move |k: &str| match k {
                "AWS_ACCESS_KEY_ID" | "AWS_SECRET_ACCESS_KEY" => Some("k".to_string()),
                "AWS_REGION" => Some("eu-west-1".into()),
                "AWS_ENDPOINT_URL" => ep.map(str::to_string),
                _ => None,
            }
        };
        let aws = Client::from_vars(vars(None)).unwrap();
        assert_eq!(aws.target("balde", "a/b c+é", "").0, "https://balde.s3.eu-west-1.amazonaws.com/a/b%20c%2B%C3%A9");
        assert!(aws.limits.allow_hosts.is_empty());
        let local = Client::from_vars(vars(Some("http://127.0.0.1:9000/"))).unwrap();
        let (url, host, _) = local.target("balde", "x", "prefix=a");
        assert_eq!((url.as_str(), host.as_str()), ("http://127.0.0.1:9000/balde/x?prefix=a", "127.0.0.1:9000"));
        assert!(local.limits.allows("127.0.0.1", 9000) && !local.limits.allows("127.0.0.1", 9001));
        let e = Client::from_vars(|_| None).unwrap_err();
        assert!(e.contains("AWS_ACCESS_KEY_ID is not set"), "{e}");
        assert!(!format!("{local:?}").contains("Secret"));
    }

    #[test]
    fn xml_e_entidades() {
        assert_eq!(tag("<a><Key>x&amp;y &#233;&#x41;&zz;</Key></a>", "Key").unwrap(), "x&y éA&zz;");
        assert_eq!(tag("<Key>x", "Key"), None);
        assert_eq!(canonical_query(&[("prefix".into(), "a/b".into()), ("list-type".into(), "2".into())]), "list-type=2&prefix=a%2Fb");
    }
}
