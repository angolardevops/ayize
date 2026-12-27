//! Fundação de segurança de rede (revisão Graydon/Pike) — defesas POR OMISSÃO que
//! o `net`/`http` herdam: limites de recurso, timeouts, e um guard **anti-SSRF**
//! que recusa alvos internos (loopback, redes privadas, link-local/metadata).
//!
//! Princípio: a rede é a maior superfície de ataque nova; seguro por omissão,
//! inseguro só por escolha explícita.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Limites de recurso por omissão — segurança e simplicidade juntas. Conservadores
/// para evitar exaustão de recursos com input não-confiável.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub connect_timeout_ms: u64,
    pub read_timeout_ms: u64,
    pub max_body_bytes: usize,
    /// Hosts que podem resolver para um endereço interno (a excepção EXPLÍCITA à guarda
    /// SSRF), validados por [`parse_allow_host`]. Vazio por omissão: nada interno passa.
    pub allow_hosts: Vec<AllowHost>,
    /// Contexto do pedido: o prazo limita a ligação e cada leitura, e um `cancel()` pára-o
    /// (ver `net::with_ctx`). `None` por omissão.
    pub ctx: Option<crate::context::Context>,
}

/// Uma entrada de `allow_hosts`: um host (nome ou IP literal, em minúsculas e sem
/// parênteses rectos) e, opcionalmente, a única porta permitida.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowHost {
    pub host: String,
    pub port: Option<u16>,
}

/// Lê uma entrada de `allow_hosts`: `"users.internal"`, `"users.internal:8080"`,
/// `"127.0.0.1"`, `"[::1]:8080"` ou `"::1"`. Recusa (com a causa) o que não é um host:
/// um URL (`http://…`), um caminho, um wildcard ou uma porta inválida — uma entrada mal
/// escrita nunca abre mais do que diz.
pub fn parse_allow_host(entry: &str) -> Result<AllowHost, String> {
    let e = entry.trim();
    let bad = |why: &str| Err(format!("invalid allow_hosts entry `{}`: {why}", entry.escape_debug()));
    if e.is_empty() {
        return bad("empty");
    }
    if e.contains("://") || e.contains('/') {
        return bad("give a host or host:port, not a URL");
    }
    if e.contains('*') {
        return bad("wildcards are not allowed; list each host");
    }
    if e.contains('@') || e.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return bad("not a host name");
    }
    let (host, port) = if let Some(rest) = e.strip_prefix('[') {
        let Some((h, after)) = rest.split_once(']') else { return bad("missing `]`") };
        match after {
            "" => (h, None),
            _ => match after.strip_prefix(':') {
                Some(p) => (h, Some(p)),
                None => return bad("expected `:port` after `]`"),
            },
        }
    } else {
        match e.matches(':').count() {
            0 => (e, None),
            1 => {
                let (h, p) = e.split_once(':').unwrap_or((e, ""));
                (h, Some(p))
            }
            _ => (e, None), // IPv6 sem parênteses rectos: sem porta
        }
    };
    if host.is_empty() {
        return bad("empty host");
    }
    let port = match port {
        None => None,
        Some(p) => match p.parse::<u16>() {
            Ok(n) if n > 0 => Some(n),
            _ => return bad("invalid port"),
        },
    };
    Ok(AllowHost { host: host.to_ascii_lowercase(), port })
}

impl Limits {
    /// `true` se `host:port` (tal como vem no URL) está em `allow_hosts`.
    pub fn allows(&self, host: &str, port: u16) -> bool {
        let h = host.trim().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        self.allow_hosts.iter().any(|a| a.host == h && a.port.is_none_or(|p| p == port))
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            connect_timeout_ms: 10_000, // 10 s
            read_timeout_ms: 30_000,    // 30 s
            max_body_bytes: 8 * 1024 * 1024, // 8 MiB
            allow_hosts: Vec::new(),
            ctx: None,
        }
    }
}

/// `true` se este IP é um alvo interno/perigoso para um pedido saído de input não
/// confiável (defesa SSRF): loopback, redes privadas, link-local (inclui o IP de
/// metadata da cloud, 169.254.169.254), não-especificado, broadcast.
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => is_blocked_v4(a),
        IpAddr::V6(a) => {
            // Endereços IPv6 que EMBUTEM um IPv4 chegam a esse IPv4 (dual-stack/NAT64/6to4):
            // `[::ffff:127.0.0.1]` contornava a guarda (auditoria 2026-12). Verifica o IPv4.
            if let Some(v4) = embedded_v4(a) {
                return is_blocked_v4(v4);
            }
            let s0 = a.segments()[0];
            a.is_loopback()
                || a.is_unspecified()
                || is_v6_unique_local(a)
                || is_v6_link_local(a)
                || (s0 & 0xffc0) == 0xfec0 // site-local (deprecado), ainda roteável em redes internas
                || (s0 & 0xff00) == 0xff00 // multicast
                || (s0 == 0x2001 && a.segments()[1] == 0) // Teredo: o destino real é opaco
        }
    }
}

fn is_blocked_v4(a: Ipv4Addr) -> bool {
    let o = a.octets();
    a.is_loopback()
        || a.is_private()
        || a.is_link_local()
        || a.is_unspecified()
        || a.is_broadcast()
        || a.is_multicast()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64.0.0/10 CGNAT (incl. metadata 100.100.100.200)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 (IETF, inclui DS-Lite)
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18.0.0/15 (benchmark, usado internamente)
        || o[0] >= 240 // 240.0.0.0/4 reservado
}

/// O IPv4 que um IPv6 representa ou encaminha: mapeado `::ffff:a.b.c.d`, compatível
/// `::a.b.c.d` (deprecado), NAT64 `64:ff9b::/96` e 6to4 `2002:aabb:ccdd::/48`.
fn embedded_v4(a: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = a.segments();
    let tail = Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
    if let Some(v4) = a.to_ipv4_mapped() {
        return Some(v4);
    }
    if s[..6] == [0, 0, 0, 0, 0, 0] && !a.is_loopback() && !a.is_unspecified() {
        return Some(tail); // IPv4-compatível
    }
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return Some(tail); // NAT64 well-known prefix
    }
    if s[0] == 0x2002 {
        return Some(Ipv4Addr::new((s[1] >> 8) as u8, s[1] as u8, (s[2] >> 8) as u8, s[2] as u8));
    }
    None
}

/// `fc00::/7` (ULA, o equivalente IPv6 das redes privadas).
fn is_v6_unique_local(a: Ipv6Addr) -> bool {
    (a.segments()[0] & 0xfe00) == 0xfc00
}
/// `fe80::/10` (link-local IPv6).
fn is_v6_link_local(a: Ipv6Addr) -> bool {
    (a.segments()[0] & 0xffc0) == 0xfe80
}

/// `true` se o host literal é claramente interno. Para nomes (DNS), a verificação
/// real acontece em `dial_guarded`, depois de resolver (defesa contra rebinding).
pub fn is_blocked_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    if h.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match h.parse::<IpAddr>() {
        Ok(ip) => is_blocked_ip(ip),
        Err(_) => false, // é um nome → resolvido e verificado no dial
    }
}

/// Liga a `addr` (`host:port`) com defesa SSRF **e** timeout — o caminho seguro por
/// omissão. Resolve o nome e recusa se o destino for interno (`E: blocked host`), salvo
/// se o host (o do URL, não o IP resolvido) estiver em `limits.allow_hosts`.
pub fn dial_guarded(addr: &str, limits: &Limits) -> std::io::Result<TcpStream> {
    ayize_target::need(ayize_target::Feature::Network)?;
    let allowed = match addr.rsplit_once(':') {
        Some((h, p)) => p.parse::<u16>().is_ok_and(|p| limits.allows(h, p)),
        None => false,
    };
    let ctx = limits.ctx.as_ref();
    if let Some(c) = ctx.filter(|c| c.is_done()) {
        return Err(crate::net::ctx_error(c));
    }
    // O prazo do contexto encurta os timeouts (nunca os alonga).
    let left = ctx.and_then(|c| c.deadline()).map(|d| d.saturating_duration_since(std::time::Instant::now()).max(Duration::from_millis(1)));
    let cap = |ms: u64| left.map_or(Duration::from_millis(ms), |l| l.min(Duration::from_millis(ms)));
    let mut last_err = std::io::Error::other("no address resolved");
    for sa in addr.to_socket_addrs()? {
        if !allowed && is_blocked_ip(sa.ip()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "blocked host (SSRF guard): {} resolves to internal address {} (to call an internal service on purpose, list its host in opts.allow_hosts)",
                    addr,
                    sa.ip()
                ),
            ));
        }
        if let Some(c) = ctx.filter(|c| c.is_done()) {
            return Err(crate::net::ctx_error(c));
        }
        match TcpStream::connect_timeout(&sa, cap(limits.connect_timeout_ms)) {
            Ok(s) => {
                s.set_read_timeout(Some(Duration::from_millis(limits.read_timeout_ms)))?;
                s.set_write_timeout(Some(cap(limits.read_timeout_ms)))?;
                return Ok(s);
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn bloqueia_internos() {
        assert!(is_blocked_ip(ip("127.0.0.1"))); // loopback
        assert!(is_blocked_ip(ip("10.0.0.5"))); // privado
        assert!(is_blocked_ip(ip("172.16.3.4"))); // privado
        assert!(is_blocked_ip(ip("192.168.1.1"))); // privado
        assert!(is_blocked_ip(ip("169.254.169.254"))); // metadata da cloud (link-local)
        assert!(is_blocked_ip(ip("0.0.0.0"))); // não-especificado
        assert!(is_blocked_ip(ip("::1"))); // loopback v6
        assert!(is_blocked_ip(ip("fd00::1"))); // ULA v6
        assert!(is_blocked_ip(ip("fe80::1"))); // link-local v6
    }

    #[test]
    fn bloqueia_ipv4_embutido_em_ipv6() {
        // regressão (auditoria 2026-12): `http://[::ffff:127.0.0.1]:port/` chegava ao loopback.
        assert!(is_blocked_ip(ip("::ffff:127.0.0.1")));
        assert!(is_blocked_ip(ip("::ffff:7f00:1")));
        assert!(is_blocked_ip(ip("::ffff:169.254.169.254")));
        assert!(is_blocked_ip(ip("::ffff:10.0.0.1")));
        assert!(is_blocked_ip(ip("::127.0.0.1"))); // IPv4-compatível
        assert!(is_blocked_ip(ip("64:ff9b::127.0.0.1"))); // NAT64
        assert!(is_blocked_ip(ip("2002:7f00:1::"))); // 6to4 → 127.0.0.1
        assert!(is_blocked_ip(ip("2002:a9fe:a9fe::1"))); // 6to4 → 169.254.169.254
        assert!(is_blocked_host("[::ffff:127.0.0.1]"));
        assert!(!is_blocked_ip(ip("::ffff:8.8.8.8")));
        assert!(!is_blocked_ip(ip("2002:0808:0808::1")));
    }

    #[test]
    fn bloqueia_cgnat_reservados_multicast() {
        assert!(is_blocked_ip(ip("100.100.100.200"))); // metadata (Alibaba) em CGNAT
        assert!(is_blocked_ip(ip("100.64.0.1")));
        assert!(!is_blocked_ip(ip("100.128.0.1"))); // fora de /10
        assert!(is_blocked_ip(ip("224.0.0.1")));
        assert!(is_blocked_ip(ip("240.0.0.1")));
        assert!(is_blocked_ip(ip("198.18.0.1")));
        assert!(is_blocked_ip(ip("ff02::1")));
        assert!(is_blocked_ip(ip("fec0::1")));
    }

    #[test]
    fn dial_recusa_loopback_mapeado() {
        let err = dial_guarded("[::ffff:127.0.0.1]:9", &Limits::default()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn permite_externos() {
        assert!(!is_blocked_ip(ip("8.8.8.8"))); // DNS público
        assert!(!is_blocked_ip(ip("1.1.1.1")));
        assert!(!is_blocked_ip(ip("2606:4700:4700::1111"))); // Cloudflare v6
    }

    #[test]
    fn host_literal_e_localhost() {
        assert!(is_blocked_host("localhost"));
        assert!(is_blocked_host("127.0.0.1"));
        assert!(is_blocked_host("169.254.169.254"));
        assert!(!is_blocked_host("example.com")); // nome → verificado no dial
        assert!(!is_blocked_host("8.8.8.8"));
    }

    #[test]
    fn dial_recusa_loopback_antes_de_ligar() {
        // Não precisa de rede: o guard recusa o destino interno antes de conectar.
        let err = dial_guarded("127.0.0.1:9", &Limits::default()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn limites_por_omissao_sao_conservadores() {
        let l = Limits::default();
        assert_eq!(l.connect_timeout_ms, 10_000);
        assert_eq!(l.max_body_bytes, 8 * 1024 * 1024);
    }

    fn allow(entries: &[&str]) -> Limits {
        Limits { allow_hosts: entries.iter().map(|e| parse_allow_host(e).unwrap()).collect(), ..Limits::default() }
    }

    #[test]
    fn allow_hosts_parse() {
        let a = |e: &str| parse_allow_host(e).map(|h| (h.host, h.port));
        assert_eq!(a("Users.Internal"), Ok(("users.internal".into(), None)));
        assert_eq!(a("users.internal:8080"), Ok(("users.internal".into(), Some(8080))));
        assert_eq!(a("127.0.0.1"), Ok(("127.0.0.1".into(), None)));
        assert_eq!(a("[::1]:8080"), Ok(("::1".into(), Some(8080))));
        assert_eq!(a("[::1]"), Ok(("::1".into(), None)));
        assert_eq!(a("fd00::5"), Ok(("fd00::5".into(), None)));
        for (bad, why) in [
            ("", "empty"),
            ("http://users.internal", "not a URL"),
            ("users.internal/admin", "not a URL"),
            ("*.internal", "wildcards"),
            ("users.internal:0", "invalid port"),
            ("users.internal:http", "invalid port"),
            ("users.internal:99999", "invalid port"),
            ("user@host", "not a host"),
            ("[::1", "missing `]`"),
            (":8080", "empty host"),
        ] {
            let e = parse_allow_host(bad).unwrap_err();
            assert!(e.contains(why), "`{bad}`: {e}");
        }
    }

    #[test]
    fn allows_compara_host_e_porta() {
        let l = allow(&["svc.internal:8080", "127.0.0.1", "[::1]:9000"]);
        assert!(l.allows("svc.internal", 8080));
        assert!(l.allows("SVC.internal", 8080));
        assert!(!l.allows("svc.internal", 8081), "a porta listada é a única permitida");
        assert!(l.allows("127.0.0.1", 1), "sem porta: qualquer porta");
        assert!(l.allows("[::1]", 9000));
        assert!(!l.allows("::1", 9001));
        assert!(!l.allows("10.0.0.1", 80));
        assert!(!Limits::default().allows("127.0.0.1", 80));
    }

    #[test]
    fn dial_guarded_so_deixa_passar_o_host_listado() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let addr = format!("127.0.0.1:{port}");
        let e = dial_guarded(&addr, &Limits::default()).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(e.to_string().contains("opts.allow_hosts"), "{e}");
        assert!(dial_guarded(&addr, &allow(&["127.0.0.1"])).is_ok());
        assert!(dial_guarded(&addr, &allow(&[&format!("127.0.0.1:{port}")])).is_ok());
        let outra = if port == 65535 { 1 } else { port + 1 };
        let e = dial_guarded(&addr, &allow(&[&format!("127.0.0.1:{outra}")])).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "porta errada continua bloqueada");
        // Um host listado não abre os outros: `localhost` não é `127.0.0.1`.
        let e = dial_guarded(&format!("localhost:{port}"), &allow(&["127.0.0.1"])).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
    }
}
