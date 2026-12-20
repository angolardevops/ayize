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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub connect_timeout_ms: u64,
    pub read_timeout_ms: u64,
    pub max_body_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            connect_timeout_ms: 10_000, // 10 s
            read_timeout_ms: 30_000,    // 30 s
            max_body_bytes: 8 * 1024 * 1024, // 8 MiB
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
/// omissão. Resolve o nome e recusa se o destino for interno (`E: blocked host`).
pub fn dial_guarded(addr: &str, limits: &Limits) -> std::io::Result<TcpStream> {
    let mut last_err = std::io::Error::other("no address resolved");
    for sa in addr.to_socket_addrs()? {
        if is_blocked_ip(sa.ip()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("blocked host (SSRF guard): {} resolves to internal address {}", addr, sa.ip()),
            ));
        }
        match TcpStream::connect_timeout(&sa, Duration::from_millis(limits.connect_timeout_ms)) {
            Ok(s) => {
                s.set_read_timeout(Some(Duration::from_millis(limits.read_timeout_ms)))?;
                s.set_write_timeout(Some(Duration::from_millis(limits.read_timeout_ms)))?;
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
}
