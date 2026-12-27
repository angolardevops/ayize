//! Transporte distribuído **real** (AEP-21) — operações colectivas sobre sockets TCP, SEM
//! dependências (só `std::net`). O `dist.rs` tem a MATEMÁTICA das colectivas (in-process, sobre
//! todos os *shards*); aqui cada **rank** é um processo/thread INDEPENDENTE que opera só sobre o
//! SEU buffer local e comunica com os outros pela rede. O resultado é **bit-idêntico** ao
//! `dist::all_reduce` ingénuo: o coordenador (rank 0) recolhe os buffers POR ORDEM DE RANK e reduz
//! com a MESMA função (`dist::all_reduce`), preservando a ordem de redução (determinismo, pilar da
//! Ayize). Implementados: topologia em ESTRELA (rank 0 = coordenador) E o ring *bandwidth-optimal*
//! (`connect_ring`/`all_reduce_ring`, testado em `ring_all_reduce_matches_in_process`); backend
//! **MPI** via FFI (`mpi_transport.rs`). Só o **NCCL** (multi-GPU) fica para fatia seguinte (o
//! `Transport` é o ponto de extensão).

use crate::codes::Code;
use crate::dist::{self, Op};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

fn e(msg: impl std::fmt::Display) -> String {
    format!("{}: {msg}", Code::E0537.as_str())
}

/// O contrato de transporte de uma colectiva: cada rank opera sobre o SEU buffer e comunica com os
/// outros. Implementado pelo `TcpTransport` (sockets) e — trivialmente — pelo caminho in-process do
/// `dist.rs`. Os *backends* MPI/NCCL implementá-lo-ão sem mudar a matemática (fatias seguintes).
pub trait Transport {
    /// O índice deste rank (0..world_size).
    fn rank(&self) -> usize;
    /// O nº total de ranks.
    fn world_size(&self) -> usize;
    /// **all-reduce** in-place: reduz `buf` elemento-a-elemento entre TODOS os ranks (com `op`) e
    /// deixa o resultado em `buf` de cada rank. Todos os ranks têm de passar o MESMO comprimento.
    fn all_reduce(&mut self, buf: &mut [f64], op: Op) -> Result<(), String>;
    /// **all-gather**: devolve a concatenação dos `local` de todos os ranks, por ORDEM DE RANK.
    fn all_gather(&mut self, local: &[f64]) -> Result<Vec<f64>, String>;
    /// **all-gather de bytes**: como `all_gather`, mas sobre blobs opacos (ex.: um `Frame`
    /// serializado por rank). Devolve o blob de CADA rank, por ORDEM DE RANK — **não** concatenado,
    /// porque cada blob é uma mensagem auto-descritível desserializável de forma independente.
    /// Backends que não o suportem devolvem um erro EXPLÍCITO (E0537), nunca um resultado parcial
    /// silencioso (pilar). É o primitivo de `Frame::all_gather` (AEP-0023 f2).
    fn all_gather_bytes(&mut self, _local: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        Err(e("all_gather_bytes: not supported by this transport backend"))
    }
    /// **all-to-all de bytes**: envia `parts[j]` ao rank `j` e devolve o que cada rank enviou a este,
    /// por ORDEM DE RANK de origem. `parts` tem um blob por rank. É o primitivo de `Frame::shuffle`.
    ///
    /// Se falhar, a ligação fica a meio de uma mensagem: o transporte não volta a servir.
    fn all_to_all_bytes(&mut self, _parts: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>, String> {
        Err(e("all_to_all_bytes: not supported by this transport backend"))
    }
    /// **broadcast** in-place: o `buf` do `root` passa a ser o de todos os ranks.
    fn broadcast(&mut self, buf: &mut [f64], root: usize) -> Result<(), String>;
    /// **barrier**: bloqueia até TODOS os ranks chegarem.
    fn barrier(&mut self) -> Result<(), String>;
}

/// Transporte trivial de **um só rank** (não-distribuído): todas as colectivas são a identidade.
/// Permite correr código escrito contra `Transport` sem rede (`world = 1`) e simplifica testes.
pub struct SingleRank;

impl Transport for SingleRank {
    fn rank(&self) -> usize {
        0
    }
    fn world_size(&self) -> usize {
        1
    }
    fn all_reduce(&mut self, buf: &mut [f64], op: Op) -> Result<(), String> {
        // world=1: idêntico ao caminho `world == 1` do TcpTransport (Mean = ÷1 = idem).
        let out = dist::all_reduce(&[buf.to_vec()], op)?;
        buf.copy_from_slice(&out);
        Ok(())
    }
    fn all_gather(&mut self, local: &[f64]) -> Result<Vec<f64>, String> {
        Ok(local.to_vec())
    }
    fn all_gather_bytes(&mut self, local: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        Ok(vec![local.to_vec()])
    }
    fn all_to_all_bytes(&mut self, parts: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>, String> {
        check_parts(&parts, 1)?;
        Ok(parts)
    }
    fn broadcast(&mut self, _buf: &mut [f64], root: usize) -> Result<(), String> {
        if root != 0 {
            return Err(e(format!("broadcast root {root} out of range (world 1)")));
        }
        Ok(())
    }
    fn barrier(&mut self) -> Result<(), String> {
        Ok(())
    }
}

// ── Protocolo de fio: buffers de f64 com prefixo de comprimento ──────────────────────────────
// `[u64 LE n][n × f64 LE]`. Pequeno, sem ambiguidade, e o `f64` little-endian casa com o núcleo
// `f64` da Ayize sem perda. Erros de I/O / EOF prematuro → Err explícito (pilar nunca-falhar-silêncio).

fn write_buf(s: &mut TcpStream, buf: &[f64]) -> Result<(), String> {
    let n = buf.len() as u64;
    s.write_all(&n.to_le_bytes()).map_err(|x| e(format!("transport write len: {x}")))?;
    let mut bytes = Vec::with_capacity(buf.len() * 8);
    for v in buf {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    s.write_all(&bytes).map_err(|x| e(format!("transport write body: {x}")))?;
    s.flush().map_err(|x| e(format!("transport flush: {x}")))
}

fn read_exact(s: &mut TcpStream, n: usize) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; n];
    s.read_exact(&mut buf).map_err(|x| {
        if matches!(x.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) {
            return e(format!("transport: no data from a peer for {} s (a rank is slower than that, or gone)", IO_TIMEOUT.as_secs()));
        }
        e(format!("transport read ({n} bytes): {x}"))
    })?;
    Ok(buf)
}

fn read_buf(s: &mut TcpStream) -> Result<Vec<f64>, String> {
    let len_bytes = read_exact(s, 8)?;
    let n = u64::from_le_bytes(len_bytes[..8].try_into().expect("read_exact(8) yields 8 bytes")) as usize;
    // Teto anti-DoS: 256 Mi elementos (2 GiB) por mensagem.
    if n > 256 * 1024 * 1024 {
        return Err(e(format!("transport: message too large ({n} elements), or ranks called different operations")));
    }
    let body = read_exact(s, n * 8)?;
    let mut out = Vec::with_capacity(n);
    for chunk in body.chunks_exact(8) {
        out.push(f64::from_le_bytes(chunk.try_into().expect("chunks_exact(8) yields 8 bytes")));
    }
    Ok(out)
}

// ── Protocolo de fio para blobs opacos (Arrow/Frame serializado) ─────────────────────────────
// `write_bytes`: `[u64 LE n][n bytes]`. `write_blobs`: `[u64 LE count]` seguido de `count` blobs.
// Mesmo teto anti-DoS por mensagem que `read_buf`. Os 16 bits de cima de `n` e de `count` levam uma marca
// ([`tagged`]): sem ela, um rank num `all_reduce` lia as partes de um `shuffle` como números.
const MAX_MSG_BYTES: usize = 2 * 1024 * 1024 * 1024; // 2 GiB

const TAG_BYTES: u64 = 0xA71E;
const TAG_BLOBS: u64 = 0xA71F;

fn tagged(tag: u64, n: usize) -> [u8; 8] {
    (tag << 48 | n as u64).to_le_bytes()
}

fn read_tagged(s: &mut TcpStream, tag: u64) -> Result<usize, String> {
    let x = u64::from_le_bytes(read_exact(s, 8)?[..8].try_into().expect("read_exact(8)"));
    if x >> 48 != tag {
        return Err(e("transport: unexpected message (did ranks call different operations?)"));
    }
    Ok((x & ((1 << 48) - 1)) as usize)
}

fn write_bytes(s: &mut TcpStream, bytes: &[u8]) -> Result<(), String> {
    s.write_all(&tagged(TAG_BYTES, bytes.len())).map_err(|x| e(format!("transport write blob len: {x}")))?;
    s.write_all(bytes).map_err(|x| e(format!("transport write blob: {x}")))?;
    s.flush().map_err(|x| e(format!("transport flush: {x}")))
}

fn read_bytes(s: &mut TcpStream) -> Result<Vec<u8>, String> {
    let n = read_tagged(s, TAG_BYTES)?;
    if n > MAX_MSG_BYTES {
        return Err(e(format!("transport: blob too large ({n} bytes)")));
    }
    read_exact(s, n)
}

fn write_blobs(s: &mut TcpStream, blobs: &[Vec<u8>]) -> Result<(), String> {
    s.write_all(&tagged(TAG_BLOBS, blobs.len())).map_err(|x| e(format!("transport write blob count: {x}")))?;
    for b in blobs {
        s.write_all(&(b.len() as u64).to_le_bytes()).map_err(|x| e(format!("transport write blob len: {x}")))?;
        s.write_all(b).map_err(|x| e(format!("transport write blob: {x}")))?;
    }
    s.flush().map_err(|x| e(format!("transport flush: {x}")))
}

/// Lê `world` blobs. O número vem do outro lado: verifica-se antes de reservar memória para ele.
fn read_blobs(s: &mut TcpStream, world: usize) -> Result<Vec<Vec<u8>>, String> {
    let count = read_tagged(s, TAG_BLOBS)?;
    if count != world {
        return Err(e(format!("transport: expected {world} blobs, got {count}")));
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let n = u64::from_le_bytes(read_exact(s, 8)?[..8].try_into().expect("read_exact(8)")) as usize;
        if n > MAX_MSG_BYTES {
            return Err(e(format!("transport: blob too large ({n} bytes)")));
        }
        out.push(read_exact(s, n)?);
    }
    Ok(out)
}

/// O tecto de ranks de um `all_to_all_bytes` por TCP: em estrela, os dados de todos passam pela memória
/// do coordenador.
const MAX_ALL_TO_ALL_WORLD: usize = 64;

fn check_parts(parts: &[Vec<u8>], world: usize) -> Result<(), String> {
    if parts.len() != world {
        return Err(e(format!("all_to_all_bytes: expected one part per rank ({world}), got {}", parts.len())));
    }
    match parts.iter().position(|p| p.len() > MAX_MSG_BYTES) {
        Some(to) => Err(e(format!("all_to_all_bytes: the part for rank {to} is too large ({} bytes)", parts[to].len()))),
        None => Ok(()),
    }
}

// ── Estabelecimento de ligações: retry por RELÓGIO (não por contagem) ─────────────────────────
// Sob CPU saturada (a suite inteira em paralelo), o escalonador pode demorar a dar tempo ao thread
// do coordenador para escutar, ou a libertar uma porta acabada de fechar (EADDRINUSE transitório).
// Um orçamento por NÚMERO DE TENTATIVAS é frágil (o tempo de cada tentativa varia com a carga); um
// DEADLINE por relógio é determinista no que garante: "tenta até conseguir, ou falha claramente ao
// fim de N segundos" (pilar nunca-falhar-em-silêncio — nunca bloqueia para sempre).
const CONN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
// Timeout de I/O por operação numa ligação já estabelecida. Generoso (muito acima de qualquer
// colectiva legítima em loopback/LAN), mas FINITO: um peer mudo/morto faz a leitura/escrita
// falhar com erro claro em vez de pendurar o rank para sempre (pilar nunca-bloquear-em-silêncio).
const IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Aplica nodelay + timeouts de leitura/escrita a uma ligação já estabelecida. Centralizado para
/// que NENHUM socket fique sem deadline de I/O (senão um peer mudo pendura o rank indefinidamente).
fn arm_stream(s: &TcpStream) {
    s.set_nodelay(true).ok();
    s.set_read_timeout(Some(IO_TIMEOUT)).ok();
    s.set_write_timeout(Some(IO_TIMEOUT)).ok();
}

/// Liga a `addr`, repetindo até conseguir ou esgotar `CONN_TIMEOUT`. Backoff curto com `sleep`
/// (liberta o CPU ao listener). Erro claro ao fim do deadline (não fica preso). A ligação devolvida
/// já tem nodelay + timeouts de I/O armados.
fn connect_deadline(addr: &str) -> Result<TcpStream, String> {
    ayize_target::host_supports(ayize_target::Feature::Network)?;
    let deadline = std::time::Instant::now() + CONN_TIMEOUT;
    let mut backoff = 1u64;
    loop {
        match TcpStream::connect(addr) {
            Ok(s) => {
                arm_stream(&s);
                return Ok(s);
            }
            Err(x) => {
                if std::time::Instant::now() >= deadline {
                    return Err(e(format!(
                        "transport connect {addr}: {x} (gave up after {}s — is rank 0 listening on {addr}?)",
                        CONN_TIMEOUT.as_secs()
                    )));
                }
                std::thread::sleep(std::time::Duration::from_millis(backoff));
                backoff = (backoff * 2).min(50);
            }
        }
    }
}

/// Aceita UMA ligação com deadline (o listener é posto em não-bloqueante e sondado): se nenhum peer
/// se ligar em `CONN_TIMEOUT`, falha com erro claro em vez de bloquear o `accept()` para sempre. A
/// ligação aceite vem em modo BLOQUEANTE (em macOS/BSD herda o não-bloqueante do listener, ao
/// contrário do Linux — sem repor, a 1ª leitura falhava com EAGAIN), com nodelay + timeouts de
/// I/O armados; o listener é reposto em bloqueante.
fn accept_deadline(listener: &TcpListener) -> Result<TcpStream, String> {
    listener.set_nonblocking(true).map_err(|x| e(format!("transport accept: set non-blocking: {x}")))?;
    let deadline = std::time::Instant::now() + CONN_TIMEOUT;
    let mut backoff = 1u64;
    let res = loop {
        match listener.accept() {
            Ok((s, _)) => break Ok(s),
            Err(ref x) if x.kind() == std::io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    break Err(e(format!(
                        "transport accept: timed out after {}s (a peer never connected)",
                        CONN_TIMEOUT.as_secs()
                    )));
                }
                std::thread::sleep(std::time::Duration::from_millis(backoff));
                backoff = (backoff * 2).min(50);
            }
            Err(x) => break Err(e(format!("transport accept: {x}"))),
        }
    };
    listener.set_nonblocking(false).ok();
    let s = res?;
    s.set_nonblocking(false).map_err(|x| e(format!("transport accept: set blocking: {x}")))?;
    arm_stream(&s);
    Ok(s)
}

/// Escuta em `addr`, tolerando um `EADDRINUSE` transitório (porta de um teste anterior ainda a
/// fechar sob carga) até `CONN_TIMEOUT`. Erro claro ao fim do deadline.
fn bind_deadline(addr: &str) -> Result<TcpListener, String> {
    ayize_target::host_supports(ayize_target::Feature::Network)?;
    let deadline = std::time::Instant::now() + CONN_TIMEOUT;
    let mut backoff = 1u64;
    loop {
        match TcpListener::bind(addr) {
            Ok(l) => return Ok(l),
            Err(x) => {
                if std::time::Instant::now() >= deadline {
                    return Err(e(format!(
                        "transport bind {addr}: {x} (gave up after {}s — is the port already in use?)",
                        CONN_TIMEOUT.as_secs()
                    )));
                }
                std::thread::sleep(std::time::Duration::from_millis(backoff));
                backoff = (backoff * 2).min(50);
            }
        }
    }
}

// ── TcpTransport: topologia em estrela (rank 0 = coordenador) ────────────────────────────────

/// Um transporte por sockets TCP. O rank 0 escuta e aceita `world_size − 1` ligações (uma por
/// rank); os outros ranks ligam-se ao coordenador e anunciam o seu índice. As colectivas roteiam
/// pelo rank 0 (gather → reduz/concatena → scatter), reusando a matemática de `dist.rs` para um
/// resultado bit-idêntico ao in-process.
pub struct TcpTransport {
    rank: usize,
    world: usize,
    /// No rank 0: `conns[r]` é a ligação ao rank `r` (e `conns[0]` é `None` — é o próprio).
    /// Nos outros ranks: só `conns[0]` (a ligação ao coordenador) é `Some`.
    conns: Vec<Option<TcpStream>>,
    /// Links de ANEL (opcional, modo `connect_ring`): ligação ao sucessor `(rank+1)%N` e ao
    /// predecessor. Quando presente, o `all_reduce` usa o algoritmo ring (bandwidth-optimal) em vez
    /// do gather/scatter pelo coordenador. `None` no modo estrela (default).
    ring: Option<RingLinks>,
}

/// As duas ligações de anel de um rank: envia para o sucessor, recebe do predecessor.
struct RingLinks {
    succ: TcpStream,
    pred: TcpStream,
}

impl TcpTransport {
    /// Estabelece o transporte. O rank 0 ESCUTA em `coord_addr` e aceita as ligações dos restantes;
    /// os outros LIGAM-SE a `coord_addr` (com algumas tentativas, pois o coordenador pode ainda não
    /// estar a escutar) e anunciam o seu rank. Bloqueia até a malha estar completa.
    pub fn connect(rank: usize, world: usize, coord_addr: &str) -> Result<TcpTransport, String> {
        if world == 0 {
            return Err(e("transport: world_size must be >= 1"));
        }
        if rank >= world {
            return Err(e(format!("transport: rank {rank} out of range (world {world})")));
        }
        let mut conns: Vec<Option<TcpStream>> = (0..world).map(|_| None).collect();
        if world == 1 {
            return Ok(TcpTransport { rank, world, conns, ring: None });
        }
        if rank == 0 {
            let listener = bind_deadline(coord_addr)?;
            // Aceita exactamente world-1 ligações (com deadline — nenhum accept pendura para sempre);
            // cada uma anuncia o seu rank (u64 LE). `accept_deadline` já arma nodelay + timeouts.
            for _ in 1..world {
                let mut stream = accept_deadline(&listener)?;
                let id_bytes = read_exact(&mut stream, 8)?;
                let peer = u64::from_le_bytes(id_bytes[..8].try_into().expect("read_exact(8) yields 8 bytes")) as usize;
                if peer == 0 || peer >= world || conns[peer].is_some() {
                    return Err(e(format!("transport: invalid/duplicate peer rank {peer}")));
                }
                conns[peer] = Some(stream);
            }
        } else {
            // Liga ao coordenador (retries por deadline — o rank 0 pode ainda não estar a escutar).
            // `connect_deadline` já arma nodelay + timeouts de I/O.
            let mut stream = connect_deadline(coord_addr)?;
            stream
                .write_all(&(rank as u64).to_le_bytes())
                .map_err(|x| e(format!("transport announce rank: {x}")))?;
            stream.flush().ok();
            conns[0] = Some(stream);
        }
        Ok(TcpTransport { rank, world, conns, ring: None })
    }

    /// Como `connect`, mas estabelece TAMBÉM um ANEL (cada rank liga ao sucessor e aceita do
    /// predecessor) para um `all_reduce` **ring** bandwidth-optimal (sem o gargalo do coordenador).
    /// As portas de anel trocam-se pelo coordenador (reusa as ligações estrela). Mesmo-host
    /// (loopback) — para multi-host de produção usar o backend MPI. Os outros colectivos
    /// (broadcast/all_gather/barrier) continuam pelo coordenador.
    pub fn connect_ring(rank: usize, world: usize, coord_addr: &str) -> Result<TcpTransport, String> {
        let mut t = Self::connect(rank, world, coord_addr)?;
        if world < 2 {
            return Ok(t);
        }
        // 1) listener de anel numa porta efémera (loopback).
        let ring_listener = bind_deadline("127.0.0.1:0")?;
        let my_port = ring_listener.local_addr().map_err(|x| e(format!("ring addr: {x}")))?.port();
        // 2) troca de portas pelo coordenador (porta como f64 via write_buf/read_buf).
        let mut ports = vec![0u16; world];
        if rank == 0 {
            ports[0] = my_port;
            for (r, slot) in ports.iter_mut().enumerate().skip(1) {
                let s = t.conns[r].as_mut().unwrap();
                *slot = read_buf(s)?.first().copied().unwrap_or(0.0) as u16;
            }
            let table: Vec<f64> = ports.iter().map(|&p| f64::from(p)).collect();
            for r in 1..world {
                write_buf(t.conns[r].as_mut().unwrap(), &table)?;
            }
        } else {
            write_buf(t.conns[0].as_mut().unwrap(), &[f64::from(my_port)])?;
            let table = read_buf(t.conns[0].as_mut().unwrap())?;
            if table.len() != world {
                return Err(e("ring: bad port table from coordinator"));
            }
            for (i, p) in table.iter().enumerate() {
                ports[i] = *p as u16;
            }
        }
        // 3) liga ao sucessor + aceita do predecessor (em paralelo, p/ não bloquear).
        let succ_addr = format!("127.0.0.1:{}", ports[(rank + 1) % world]);
        let (pred_res, succ_res): (Result<TcpStream, String>, Result<TcpStream, String>) =
            std::thread::scope(|sc| {
                // accept + connect com deadline e I/O armado (nenhum dos dois pendura para sempre).
                let acc = sc.spawn(move || accept_deadline(&ring_listener));
                let succ_res = connect_deadline(&succ_addr);
                let pred_res = acc.join().unwrap_or_else(|_| Err(e("ring accept thread panicked")));
                (pred_res, succ_res)
            });
        t.ring = Some(RingLinks { succ: succ_res?, pred: pred_res? });
        Ok(t)
    }

    /// Troca de anel de um passo: envia `send` ao sucessor e recebe do predecessor, em simultâneo
    /// (escritor em thread separada) para não causar deadlock de TCP.
    fn ring_exchange(&mut self, send: &[f64]) -> Result<Vec<f64>, String> {
        let ring = self.ring.as_mut().ok_or_else(|| e("ring not set up"))?;
        let mut succ_w = ring.succ.try_clone().map_err(|x| e(format!("ring clone: {x}")))?;
        let send_owned = send.to_vec();
        let writer = std::thread::spawn(move || write_buf(&mut succ_w, &send_owned));
        let recv = read_buf(&mut ring.pred);
        writer.join().map_err(|_| e("ring writer panicked"))??;
        recv
    }

    /// All-reduce **ring** (Baidu/`bandwidth-optimal`): reduce-scatter (N−1 passos) + all-gather
    /// (N−1 passos). Cada rank troca só com os vizinhos → tráfego O(tamanho) por link (sem o gargalo
    /// O(N·tamanho) do coordenador). DETERMINISTA (agenda fixa), mas a ordem de redução difere do
    /// caminho estrela/ingénuo → resultado igual até à tolerância de vírgula-flutuante (não bit-a-bit).
    fn all_reduce_ring(&mut self, buf: &mut [f64], op: Op) -> Result<(), String> {
        let n = self.world;
        let rank = self.rank;
        let chunks = crate::zero::partition(buf.len(), n);
        let combine = |a: f64, b: f64| match op {
            Op::Sum | Op::Mean => a + b,
            Op::Max => a.max(b),
            Op::Min => a.min(b),
        };
        // reduce-scatter: após N−1 passos, o chunk (rank+1)%n fica totalmente reduzido neste rank.
        for i in 0..(n - 1) {
            let send_idx = (rank + n - i) % n;
            let recv_idx = (rank + n - i - 1) % n;
            let (ss, sl) = chunks[send_idx];
            let recv = self.ring_exchange(&buf[ss..ss + sl])?;
            let (rs, rl) = chunks[recv_idx];
            if recv.len() != rl {
                return Err(e("ring all_reduce: chunk length mismatch"));
            }
            for j in 0..rl {
                buf[rs + j] = combine(buf[rs + j], recv[j]);
            }
        }
        // all-gather: circula os chunks já reduzidos (overwrite) até todos terem tudo.
        for i in 0..(n - 1) {
            let send_idx = (rank + n - i + 1) % n;
            let recv_idx = (rank + n - i) % n;
            let (ss, sl) = chunks[send_idx];
            let recv = self.ring_exchange(&buf[ss..ss + sl])?;
            let (rs, rl) = chunks[recv_idx];
            if recv.len() != rl {
                return Err(e("ring all_gather: chunk length mismatch"));
            }
            buf[rs..rs + rl].copy_from_slice(&recv);
        }
        if op == Op::Mean {
            let k = n as f64;
            for v in buf.iter_mut() {
                *v /= k;
            }
        }
        Ok(())
    }
}

impl TcpTransport {
    /// Fecha as ligações da estrela.
    fn shutdown(&self) {
        for s in self.conns.iter().flatten() {
            s.shutdown(std::net::Shutdown::Both).ok();
        }
    }

    /// O lado do coordenador de `all_to_all_bytes`: recebe as partes de todos e reencaminha-as.
    ///
    /// Uma thread por ligação: em série, um rank ficava parado a escrever enquanto os dados dos
    /// anteriores chegavam, e com muitos dados passava o timeout de I/O.
    fn route_all_to_all(&mut self, own: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>, String> {
        let world = self.world;
        let mut conns = Vec::with_capacity(world - 1);
        for (r, c) in self.conns.iter_mut().enumerate().skip(1) {
            conns.push(c.as_mut().ok_or_else(|| e(format!("transport: missing conn to rank {r}")))?);
        }
        let join = |h: std::thread::ScopedJoinHandle<'_, Result<Vec<Vec<u8>>, String>>, r: usize| {
            h.join()
                .unwrap_or_else(|_| Err(e("transport thread panicked")))
                .map_err(|x| format!("{x} (all_to_all_bytes, rank {r})"))
        };
        // `sent[r][d]`: o que o rank `r` enviou ao rank `d`.
        let mut sent = vec![own];
        let received: Vec<_> = std::thread::scope(|sc| {
            let hs: Vec<_> = conns.iter_mut().map(|s| sc.spawn(move || read_blobs(s, world))).collect();
            hs.into_iter().enumerate().map(|(i, h)| join(h, i + 1)).collect()
        });
        for parts in received {
            sent.push(parts?);
        }
        let mut for_rank: Vec<Vec<Vec<u8>>> = (0..world).map(|_| Vec::with_capacity(world)).collect();
        for parts in sent {
            for (d, p) in parts.into_iter().enumerate() {
                for_rank[d].push(p);
            }
        }
        let mut for_rank = for_rank.into_iter();
        let own = for_rank.next().unwrap_or_default();
        std::thread::scope(|sc| {
            let hs: Vec<_> = conns
                .iter_mut()
                .zip(for_rank)
                .map(|(s, blobs)| sc.spawn(move || write_blobs(s, &blobs).map(|()| Vec::new())))
                .collect();
            let done: Vec<_> = hs.into_iter().enumerate().map(|(i, h)| join(h, i + 1)).collect();
            done.into_iter().try_for_each(|r| r.map(drop))
        })?;
        Ok(own)
    }
}

impl Transport for TcpTransport {
    fn rank(&self) -> usize {
        self.rank
    }
    fn world_size(&self) -> usize {
        self.world
    }

    fn all_reduce(&mut self, buf: &mut [f64], op: Op) -> Result<(), String> {
        if self.world == 1 {
            // Um só rank: a redução de um shard é ele próprio, EXCETO Mean (÷1 = idem). Idêntico
            // a `dist::all_reduce(&[buf])`.
            let out = dist::all_reduce(&[buf.to_vec()], op)?;
            buf.copy_from_slice(&out);
            return Ok(());
        }
        // Modo ANEL (connect_ring): all-reduce bandwidth-optimal sem o gargalo do coordenador.
        if self.ring.is_some() {
            return self.all_reduce_ring(buf, op);
        }
        if self.rank == 0 {
            // Recolhe os buffers POR ORDEM DE RANK (o próprio no índice 0), reduz com a MESMA
            // função do in-process (bit-idêntico) e devolve a cada rank.
            let mut shards: Vec<Vec<f64>> = Vec::with_capacity(self.world);
            shards.push(buf.to_vec());
            for r in 1..self.world {
                let s = self.conns[r].as_mut().ok_or_else(|| e(format!("transport: missing conn to rank {r}")))?;
                shards.push(read_buf(s)?);
            }
            if shards.iter().any(|s| s.len() != buf.len()) {
                return Err(e("all_reduce: all ranks must pass the same length"));
            }
            let out = dist::all_reduce(&shards, op)?;
            for r in 1..self.world {
                let s = self.conns[r].as_mut().unwrap();
                write_buf(s, &out)?;
            }
            buf.copy_from_slice(&out);
        } else {
            let s = self.conns[0].as_mut().ok_or_else(|| e("transport: missing conn to coordinator"))?;
            write_buf(s, buf)?;
            let out = read_buf(s)?;
            if out.len() != buf.len() {
                return Err(e("all_reduce: coordinator returned a different length"));
            }
            buf.copy_from_slice(&out);
        }
        Ok(())
    }

    fn all_gather(&mut self, local: &[f64]) -> Result<Vec<f64>, String> {
        if self.world == 1 {
            return Ok(local.to_vec());
        }
        if self.rank == 0 {
            // Recolhe por ordem de rank, concatena (== `dist::all_gather`) e devolve a todos.
            let mut shards: Vec<Vec<f64>> = Vec::with_capacity(self.world);
            shards.push(local.to_vec());
            for r in 1..self.world {
                let s = self.conns[r].as_mut().ok_or_else(|| e(format!("transport: missing conn to rank {r}")))?;
                shards.push(read_buf(s)?);
            }
            let out = dist::all_gather(&shards);
            for r in 1..self.world {
                let s = self.conns[r].as_mut().unwrap();
                write_buf(s, &out)?;
            }
            Ok(out)
        } else {
            let s = self.conns[0].as_mut().ok_or_else(|| e("transport: missing conn to coordinator"))?;
            write_buf(s, local)?;
            read_buf(s)
        }
    }

    fn all_gather_bytes(&mut self, local: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        if self.world == 1 {
            return Ok(vec![local.to_vec()]);
        }
        // Estrela: rank 0 recolhe o blob de cada rank POR ORDEM DE RANK e devolve a coleção a todos.
        if self.rank == 0 {
            let mut blobs: Vec<Vec<u8>> = Vec::with_capacity(self.world);
            blobs.push(local.to_vec());
            for r in 1..self.world {
                let s = self.conns[r].as_mut().ok_or_else(|| e(format!("transport: missing conn to rank {r}")))?;
                blobs.push(read_bytes(s)?);
            }
            for r in 1..self.world {
                let s = self.conns[r].as_mut().unwrap();
                write_blobs(s, &blobs)?;
            }
            Ok(blobs)
        } else {
            let s = self.conns[0].as_mut().ok_or_else(|| e("transport: missing conn to coordinator"))?;
            write_bytes(s, local)?;
            read_blobs(s, self.world)
        }
    }

    fn all_to_all_bytes(&mut self, parts: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>, String> {
        if self.world > MAX_ALL_TO_ALL_WORLD {
            return Err(e(format!(
                "all_to_all_bytes: TCP supports up to {MAX_ALL_TO_ALL_WORLD} ranks, got {} (use MPI for more)",
                self.world
            )));
        }
        let checked = check_parts(&parts, self.world);
        if self.world == 1 {
            return checked.map(|()| parts);
        }
        let out = if checked.is_err() {
            checked.map(|()| Vec::new())
        } else if self.rank == 0 {
            self.route_all_to_all(parts)
        } else {
            let world = self.world;
            match self.conns[0].as_mut() {
                Some(s) => write_blobs(s, &parts).and_then(|()| read_blobs(s, world)),
                None => Err(e("transport: missing conn to coordinator")),
            }
        };
        if out.is_err() {
            // Os outros ranks ficavam à espera até ao timeout de I/O: com as ligações fechadas,
            // falham já. A mensagem ficou a meio, por isso não se perde nada que servisse.
            self.shutdown();
        }
        out
    }

    fn broadcast(&mut self, buf: &mut [f64], root: usize) -> Result<(), String> {
        if root >= self.world {
            return Err(e(format!("broadcast root {root} out of range (world {})", self.world)));
        }
        if self.world == 1 {
            return Ok(());
        }
        // Rotear pelo coordenador (estrela). Se root != 0, o root envia primeiro ao 0.
        if self.rank == 0 {
            let payload = if root == 0 {
                buf.to_vec()
            } else {
                let s = self.conns[root].as_mut().ok_or_else(|| e(format!("transport: missing conn to rank {root}")))?;
                read_buf(s)?
            };
            for r in 1..self.world {
                if r == root {
                    continue;
                }
                let s = self.conns[r].as_mut().unwrap();
                write_buf(s, &payload)?;
            }
            if root != 0 {
                // o coordenador também adopta o valor do root.
                if payload.len() != buf.len() {
                    return Err(e("broadcast: root sent a different length"));
                }
                buf.copy_from_slice(&payload);
            }
        } else if self.rank == root {
            let s = self.conns[0].as_mut().ok_or_else(|| e("transport: missing conn to coordinator"))?;
            write_buf(s, buf)?;
        } else {
            let s = self.conns[0].as_mut().ok_or_else(|| e("transport: missing conn to coordinator"))?;
            let payload = read_buf(s)?;
            if payload.len() != buf.len() {
                return Err(e("broadcast: received a different length"));
            }
            buf.copy_from_slice(&payload);
        }
        Ok(())
    }

    fn barrier(&mut self) -> Result<(), String> {
        // Implementado como um all-reduce de um sentinela de 1 elemento (sum) — bloqueia até todos
        // chegarem, sem efeito observável no estado do utilizador.
        let mut sentinel = [0.0f64];
        self.all_reduce(&mut sentinel, Op::Sum)
    }
}

/// Serializa os testes de REDE (transport + zero distribuído). Cada um liga/escuta em sockets
/// TCP de loopback com vários threads-rank; corridos em paralelo com a suite inteira (centenas de
/// testes a saturar a CPU), as ligações contendem e ficam *flaky*. Tomar este lock garante que só
/// um teste de rede corre de cada vez — determinista. (Mesmo padrão do `LEAK_LOCK`.)
/// Contagem de elementos para uma chamada MPI (`c_int`, 32 bits com sinal). Um buffer com mais de
/// `i32::MAX` elementos é um ERRO explícito — antes, `len as c_int` truncava em silêncio e o MPI
/// recebia um tamanho errado (dados cortados ou leitura fora do buffer). Auditoria 2026-12.
pub fn mpi_count(n: usize, what: &str) -> Result<i32, String> {
    i32::try_from(n).map_err(|_| {
        format!("E0534: {what}: {n} elements exceed the MPI limit of {} per call", i32::MAX)
    })
}

/// Deslocamentos (soma de prefixos) e total de um `Allgatherv` a partir dos comprimentos de cada
/// rank. Verificado: um comprimento negativo (rank remoto corrompido) ou um total acima de
/// `i32::MAX` é erro, em vez de dar a volta em `i32` (auditoria 2026-12).
pub fn gather_displacements(counts: &[i32]) -> Result<(Vec<i32>, usize), String> {
    let mut displs = Vec::with_capacity(counts.len());
    let mut acc: i32 = 0;
    for (rank, &c) in counts.iter().enumerate() {
        if c < 0 {
            return Err(format!("E0534: all_gather: rank {rank} reported a negative length ({c})"));
        }
        displs.push(acc);
        acc = acc.checked_add(c).ok_or_else(|| {
            format!("E0534: all_gather: the gathered total exceeds the MPI limit of {} elements", i32::MAX)
        })?;
    }
    Ok((displs, acc as usize))
}

#[cfg(test)]
mod mpi_count_tests {
    use super::*;

    #[test]
    fn contagens_mpi_nao_truncam() {
        assert_eq!(mpi_count(5, "x"), Ok(5));
        assert!(mpi_count(i32::MAX as usize + 1, "x").is_err());
        assert_eq!(gather_displacements(&[2, 3, 0, 4]), Ok((vec![0, 2, 5, 5], 9)));
        assert!(gather_displacements(&[i32::MAX, 1]).is_err(), "soma dava a volta");
        assert!(gather_displacements(&[3, -1]).is_err());
    }
}

#[cfg(test)]
pub(crate) static NET_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// Lança `world` ranks em THREADS independentes, cada um com o SEU `TcpTransport`, comunicando
    /// SÓ por sockets de loopback. Cada rank corre `body(rank, &mut transport)` e devolve o seu
    /// resultado. Prova o transporte de fio (serialização + send/recv reais), não a memória
    /// partilhada — os dados só atravessam por TCP.
    fn run_ranks<T, F>(world: usize, port: u16, body: F) -> Vec<T>
    where
        T: Send + 'static,
        F: Fn(usize, &mut TcpTransport) -> T + Send + Sync + 'static,
    {
        let _net = NET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let addr = format!("127.0.0.1:{port}");
        let body = std::sync::Arc::new(body);
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..world)
                .map(|rank| {
                    let addr = addr.clone();
                    let body = body.clone();
                    s.spawn(move || {
                        let mut t = TcpTransport::connect(rank, world, &addr)
                            .expect("transport connect");
                        body(rank, &mut t)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().expect("rank panicked")).collect()
        })
    }

    #[test]
    fn tcp_all_reduce_bit_identical_to_in_process() {
        // 3 ranks, buffers distintos; o all-reduce TCP == `dist::all_reduce` (bit-idêntico).
        let shards = [vec![1.0, 2.0, 3.0], vec![3.0, 2.0, 1.0], vec![10.0, 20.0, 30.0]];
        for op in [Op::Sum, Op::Mean, Op::Max, Op::Min] {
            let expected = dist::all_reduce(&shards, op).unwrap();
            let shards2 = shards.clone();
            let results = run_ranks(3, 17801, move |rank, t| {
                let mut buf = shards2[rank].clone();
                t.all_reduce(&mut buf, op).unwrap();
                buf
            });
            for (r, got) in results.iter().enumerate() {
                assert_eq!(*got, expected, "rank {r} all_reduce({op:?}) diverged");
            }
        }
    }

    #[test]
    fn tcp_all_gather_bytes_por_ordem_de_rank() {
        // Cada rank envia um blob distinto; todos recebem os 3 blobs POR ORDEM DE RANK (não
        // concatenados — cada um continua a ser uma mensagem independente).
        let results = run_ranks(3, 17811, move |rank, t| {
            let local = format!("rank-{rank}-payload").into_bytes();
            t.all_gather_bytes(&local).unwrap()
        });
        let expected: Vec<Vec<u8>> = (0..3).map(|r| format!("rank-{r}-payload").into_bytes()).collect();
        for (r, got) in results.iter().enumerate() {
            assert_eq!(*got, expected, "rank {r} all_gather_bytes diverged");
        }
    }

    #[test]
    fn tcp_frame_all_gather_reconstroi_o_dataset() {
        // AEP-0023 f2 end-to-end: cada rank fica com o SEU shard (df.shard) e faz all_gather pela
        // REDE → reconstrói o dataset COMPLETO, idêntico em todos os ranks (inverso de shard).
        use crate::frame::{Cell, Frame};
        let full = Frame::from_cols(vec![
            ("a".into(), (0..10).map(Cell::Int).collect()),
            ("lbl".into(), (0..10).map(|i| Cell::Str(format!("r{i}"))).collect()),
        ])
        .unwrap();
        let results = run_ranks(3, 17821, move |rank, t| {
            let shard = full.shard(rank, 3).unwrap();
            shard.all_gather(t).unwrap()
        });
        for (r, got) in results.iter().enumerate() {
            assert_eq!(got.names, ["a", "lbl"], "rank {r} esquema");
            assert_eq!(got.nrows(), 10, "rank {r} reconstrói 10 linhas");
            let a: Vec<i64> = got.cols[0].iter().map(|c| if let Cell::Int(n) = c { *n } else { -1 }).collect();
            assert_eq!(a, (0..10).collect::<Vec<_>>(), "rank {r}: coluna 'a' == 0..10 por ordem de rank");
        }
    }

    #[test]
    fn all_to_all_entrega_cada_parte_ao_seu_rank() {
        // Partes grandes (mais do que os buffers dos sockets) e vazias.
        let part = |from: usize, to: usize| vec![(from * 10 + to) as u8; if to == 1 { 0 } else { 3_000_000 + from }];
        let results = run_ranks(4, 17831, move |rank, t| {
            t.all_to_all_bytes((0..4).map(|to| part(rank, to)).collect()).unwrap()
        });
        for (to, got) in results.iter().enumerate() {
            let want: Vec<_> = (0..4).map(|from| part(from, to)).collect();
            assert!(*got == want, "rank {to}");
        }
    }

    #[test]
    fn all_to_all_com_um_rank_perdido_e_erro_em_todos_sem_esperar() {
        let start = std::time::Instant::now();
        let results = run_ranks(3, 17832, |rank, t| {
            if rank == 2 {
                return Ok(vec![]); // sai: a ligação fecha-se
            }
            t.all_to_all_bytes(vec![vec![1]; 3])
        });
        for r in &results[..2] {
            assert!(r.as_ref().unwrap_err().starts_with("E0537"), "{r:?}");
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(20), "esperou pelo timeout");
    }

    /// Um frame com chaves repetidas, nulas e com `1`/`1.0`, e valores cuja soma depende da ordem.
    fn vendas(n: i64) -> crate::frame::Frame {
        use crate::frame::{Cell, Frame};
        let key = |i: i64| match i % 7 {
            0 => Cell::Null,
            1 => Cell::Int(1),
            2 => Cell::Float(1.0),
            k => Cell::Str(format!("u{}", k * (i % 11))),
        };
        Frame::from_cols(vec![
            ("k".into(), (0..n).map(key).collect()),
            ("v".into(), (0..n).map(|i| Cell::Float(0.1 * i as f64)).collect()),
        ])
        .unwrap()
    }

    /// As linhas de vários frames, sem ordem.
    fn rows(frames: &[crate::frame::Frame]) -> Vec<String> {
        let all = crate::frame::Frame::concat(&frames.iter().collect::<Vec<_>>()).unwrap();
        let mut rows: Vec<String> =
            (0..all.nrows()).map(|r| all.cols.iter().map(|c| c[r].key() + "|").collect()).collect();
        rows.sort();
        rows
    }

    #[test]
    fn group_by_distribuido_e_bit_igual_ao_local() {
        let full = vendas(500);
        let keys = ["k".to_string()];
        let aggs = [("v".to_string(), "sum".to_string()), ("v".to_string(), "std".to_string())];
        let want = rows(&[full.group_by(&keys, &aggs).unwrap()]);
        for world in [1usize, 2, 4] {
            let (full, keys, aggs) = (full.clone(), keys.clone(), aggs.clone());
            let got = run_ranks(world, 17833, move |rank, t| {
                full.shard(rank, world).unwrap().group_by_dist(&keys, &aggs, t).unwrap()
            });
            assert_eq!(rows(&got), want, "world {world}");
        }
    }

    #[test]
    fn join_distribuido_tem_as_linhas_do_local() {
        use crate::frame::{Cell, Frame};
        let left = vendas(120);
        let right = Frame::from_cols(vec![
            ("k".into(), ["u3", "u6", "u6", "nada"].iter().map(|s| Cell::Str(s.to_string())).chain([Cell::Int(1), Cell::Null]).collect()),
            ("w".into(), (0..6).map(Cell::Int).collect()),
        ])
        .unwrap();
        for how in ["inner", "left", "right", "outer"] {
            let want = rows(&[left.join(&right, "k", how).unwrap()]);
            let (l, r) = (left.clone(), right.clone());
            let got = run_ranks(3, 17834, move |rank, t| {
                l.shard(rank, 3).unwrap().join_dist(&r.shard(rank, 3).unwrap(), "k", how, t).unwrap()
            });
            assert_eq!(rows(&got), want, "{how}");
        }
    }

    #[test]
    fn gather_junta_por_ordem_so_no_root() {
        let full = vendas(20);
        let f = full.clone();
        let got = run_ranks(3, 17835, move |rank, t| f.shard(rank, 3).unwrap().gather(1, t).unwrap());
        assert!(got[0].is_none() && got[2].is_none());
        assert_eq!(got[1].as_ref().unwrap().to_bytes(), full.to_bytes());
    }

    #[test]
    fn um_erro_num_rank_e_erro_em_todos_e_o_transporte_continua_a_servir() {
        let got = run_ranks(3, 17836, |rank, t| {
            let f = vendas(9);
            let by = |k: &str| [k.to_string()];
            // Só o rank 1 pede uma coluna que não existe; depois, só o rank 2 pede outra chave.
            let a = f.shuffle(&by(if rank == 1 { "zz" } else { "k" }), t).unwrap_err();
            let b = f.shuffle(&by(if rank == 2 { "v" } else { "k" }), t).unwrap_err();
            let other = f.rename("v", "x").unwrap();
            let c = if rank == 0 { &other } else { &f }.shuffle(&by("k"), t).unwrap_err();
            (a, b, c, f.shuffle(&by("k"), t).is_ok())
        });
        for (rank, (a, b, c, ok)) in got.iter().enumerate() {
            assert!(a.contains(if rank == 1 { "zz" } else { "rank 1 failed" }), "{a}");
            assert!(b.contains("same operation"), "{b}");
            assert!(c.contains("different schemas"), "{c}");
            assert!(ok);
        }
    }

    /// Os argumentos também têm de ser iguais, e um inválido num só rank é erro em todos.
    #[test]
    fn argumentos_diferentes_entre_ranks_sao_erro_em_todos() {
        let got = run_ranks(2, 17838, |rank, t| {
            let f = vendas(9);
            let k = ["k".to_string()];
            let agg = |op: &str| [("v".to_string(), op.to_string())];
            [
                f.join_dist(&f, "k", ["inner", "outer"][rank], t),
                f.group_by_dist(&k, &agg(["sum", "mean"][rank]), t),
                f.group_by_dist(&k, &agg(["sum", "nada"][rank]), t),
                f.join_dist(&f, "k", ["inner", "nada"][rank], t),
            ]
            .map(|r| r.map(|f| f.nrows()))
        });
        for (rank, errs) in got.iter().enumerate() {
            for (i, e) in errs.iter().enumerate() {
                assert!(e.is_err(), "rank {rank}, caso {i}: {e:?}");
            }
        }
    }

    /// Um rank num `all_reduce` e outro num `shuffle`: erro nos dois, e não números sem sentido.
    #[test]
    fn um_shuffle_nao_se_le_como_um_all_reduce() {
        for reducer in [0usize, 1] {
            let got = run_ranks(2, 17839, move |rank, t| {
                if rank == reducer {
                    let r = t.all_reduce(&mut [1.0, 2.0], Op::Sum);
                    t.shutdown();
                    r
                } else {
                    vendas(9).shuffle(&["k".to_string()], t).map(drop)
                }
            });
            assert!(got.iter().all(|r| r.is_err()), "{reducer}: {got:?}");
        }
    }

    #[test]
    fn uma_contagem_forjada_nao_reserva_memoria() {
        let got = run_ranks(2, 17840, |rank, t| {
            if rank == 0 {
                return t.all_to_all_bytes(vec![vec![]; 2]).map(drop);
            }
            let s = t.conns[0].as_mut().unwrap();
            s.write_all(&tagged(TAG_BLOBS, 1 << 42)).map_err(|x| x.to_string())
        });
        assert!(got[0].as_ref().unwrap_err().contains("expected 2 blobs"), "{got:?}");
    }

    #[test]
    fn all_gather_junta_os_tipos_e_recusa_os_que_nao_batem() {
        use crate::frame::{Cell, Frame};
        let one = |v: Cell| Frame::from_cols(vec![("v".into(), vec![v])]).unwrap();
        let got = run_ranks(2, 17841, move |rank, t| {
            let a = one([Cell::Null, Cell::Int(7)][rank].clone()).all_gather(t).unwrap();
            let b = one([Cell::Int(1), Cell::Float(7.5)][rank].clone()).all_gather(t);
            (a.schema()[0].1.clone(), b.is_err())
        });
        assert_eq!(got, vec![("int".to_string(), true); 2]);
    }

    #[test]
    fn um_shard_so_com_nulos_nao_diverge_no_esquema() {
        use crate::frame::{Cell, Frame};
        let got = run_ranks(2, 17837, |rank, t| {
            let v = if rank == 0 { Cell::Null } else { Cell::Int(7) };
            let f = Frame::from_cols(vec![("k".into(), vec![Cell::Int(1)]), ("v".into(), vec![v])]).unwrap();
            f.shuffle(&["k".to_string()], t).unwrap()
        });
        assert_eq!(got.iter().map(|f| f.nrows()).sum::<usize>(), 2);
        for f in &got {
            assert_eq!(f.schema()[1].1, "int");
        }
    }

    #[test]
    fn ring_all_reduce_matches_in_process() {
        let _net = NET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 3 ranks, buffer de 7 elementos (chunks 3/2/2 — exercita o reduce-scatter/all-gather).
        let shards = [
            vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0],
            vec![7.0, 6.0, 5.0, 4.0, 3.0, 2.0, 1.0],
            vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0],
        ];
        for (oi, op) in [Op::Sum, Op::Mean, Op::Max, Op::Min].into_iter().enumerate() {
            let expected = dist::all_reduce(&shards, op).unwrap();
            let addr = format!("127.0.0.1:{}", 17880 + oi as u16);
            let shards2 = shards.clone();
            let results: Vec<Vec<f64>> = std::thread::scope(|s| {
                let handles: Vec<_> = (0..3usize)
                    .map(|rank| {
                        let addr = addr.clone();
                        let shards2 = shards2.clone();
                        s.spawn(move || {
                            let mut t = TcpTransport::connect_ring(rank, 3, &addr).unwrap();
                            let mut buf = shards2[rank].clone();
                            t.all_reduce(&mut buf, op).unwrap();
                            buf
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            for (r, got) in results.iter().enumerate() {
                assert_eq!(got.len(), expected.len());
                for (j, (&g, &x)) in got.iter().zip(&expected).enumerate() {
                    assert!(
                        (g - x).abs() < 1e-9,
                        "ring all_reduce({op:?}) rank {r}[{j}]: {g} vs {x}"
                    );
                }
            }
        }
    }

    #[test]
    fn tcp_all_gather_matches_in_process() {
        let shards = [vec![1.0, 2.0], vec![3.0], vec![4.0, 5.0, 6.0]];
        let expected = dist::all_gather(&shards);
        let shards2 = shards.clone();
        let results = run_ranks(3, 17802, move |rank, t| {
            t.all_gather(&shards2[rank]).unwrap()
        });
        for got in &results {
            assert_eq!(*got, expected);
        }
    }

    #[test]
    fn tcp_broadcast_from_each_root() {
        for root in 0..3usize {
            let results = run_ranks(3, 17803 + root as u16, move |rank, t| {
                let mut buf = if rank == root { vec![7.0, 8.0, 9.0] } else { vec![0.0, 0.0, 0.0] };
                t.broadcast(&mut buf, root).unwrap();
                buf
            });
            for (r, got) in results.iter().enumerate() {
                assert_eq!(*got, vec![7.0, 8.0, 9.0], "rank {r} broadcast(root={root}) diverged");
            }
        }
    }

    #[test]
    fn tcp_barrier_completes() {
        // todos passam a barreira sem deadlock.
        let results = run_ranks(4, 17810, |_rank, t| {
            t.barrier().unwrap();
            1u8
        });
        assert_eq!(results.iter().map(|&x| x as u32).sum::<u32>(), 4);
    }

    #[test]
    fn tcp_world_one_is_identity() {
        let results = run_ranks(1, 17811, |_rank, t| {
            let mut buf = vec![1.0, 2.0, 3.0];
            t.all_reduce(&mut buf, Op::Sum).unwrap();
            buf
        });
        assert_eq!(results[0], vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn tcp_data_parallel_equals_full_batch() {
        // Treino data-parallel REAL sobre TCP: cada rank tem 1/3 dos dados, all-reduce do gradiente
        // por passo, e o w final == full-batch (a propriedade load-bearing, agora sobre a rede).
        let xs: Vec<f64> = (0..12).map(|i| i as f64 * 0.1).collect();
        let ys: Vec<f64> = xs.iter().map(|&x| 3.0 * x + 0.5).collect();
        let lr = 0.05;

        let mut w_full = 0.0f64;
        for _ in 0..200 {
            let g: f64 = xs.iter().zip(&ys).map(|(&x, &y)| 2.0 * x * (w_full * x - y)).sum();
            w_full -= lr * (g / xs.len() as f64);
        }

        let xs2 = xs.clone();
        let ys2 = ys.clone();
        let results = run_ranks(3, 17812, move |rank, t| {
            let (a, b) = (rank * 4, rank * 4 + 4);
            let (sx, sy) = (&xs2[a..b], &ys2[a..b]);
            let mut w = 0.0f64;
            for _ in 0..200 {
                let g: f64 = sx.iter().zip(sy).map(|(&x, &y)| 2.0 * x * (w * x - y)).sum();
                let mut buf = [g, sx.len() as f64];
                t.all_reduce(&mut buf, Op::Sum).unwrap();
                w -= lr * (buf[0] / buf[1]);
            }
            w
        });
        for (r, &w) in results.iter().enumerate() {
            assert!((w - w_full).abs() < 1e-9, "rank {r}: dp {w} vs full {w_full}");
        }
    }
}
