//! Medição de **energia** (ADR-0010): quantos joules gastou o hardware durante um troço de
//! código. Existe para que a Ayize só afirme eficiência energética com números medidos — uma
//! estimativa (TDP × tempo) nunca entra aqui, e um sensor ausente é um **erro com a causa**, não
//! um zero.
//!
//! Fontes, carregadas em runtime e sem dependências:
//! - **IOReport** (macOS, Apple Silicon): o grupo "Energy Model" do `libIOReport.dylib`, o mesmo
//!   que alimenta o `powermetrics`, mas sem `sudo`. Domínios: CPU, GPU, ANE, DRAM.
//! - **RAPL** (Linux, Intel/AMD): contadores `energy_uj` em `/sys/class/powercap`. Muitas
//!   distribuições só os deixam ler a root; nesse caso o erro diz isso mesmo.
//! - **NVML** (NVIDIA) fica para a fatia seguinte; até lá a energia da GPU NVIDIA não é medida.
//!
//! Âmbito honesto: os contadores são do **pacote/SoC inteiro**, não do processo — incluem o que
//! mais estiver a correr na máquina. Quem reporta deve dizê-lo (ver [`Meter::scope`]).

use std::path::{Path, PathBuf};

/// Energia consumida por um domínio (CPU, GPU, DRAM, …) entre duas amostras.
#[derive(Debug, Clone, PartialEq)]
pub struct Domain {
    pub name: String,
    pub joules: f64,
}

/// Soma dos joules de todos os domínios.
pub fn total_joules(domains: &[Domain]) -> f64 {
    domains.iter().map(|d| d.joules).sum()
}

/// Um medidor de energia aberto sobre a melhor fonte disponível.
pub struct Meter {
    inner: Inner,
}

/// Uma amostra opaca dos contadores; só serve para [`Meter::delta`].
pub struct Sample {
    inner: SampleInner,
}

enum Inner {
    Rapl(Rapl),
    #[cfg(target_os = "macos")]
    IoReport(ioreport::IoReport),
}

enum SampleInner {
    Rapl(Vec<u64>),
    #[cfg(target_os = "macos")]
    IoReport(ioreport::RawSample),
}

impl Meter {
    /// Abre a primeira fonte disponível nesta máquina. `Err` explica porque não há medição
    /// (plataforma sem fonte, permissões, contador ausente) — nunca devolve um medidor falso.
    pub fn open() -> Result<Meter, String> {
        let mut razoes = Vec::new();
        #[cfg(target_os = "macos")]
        match ioreport::IoReport::open() {
            Ok(m) => {
                return Ok(Meter {
                    inner: Inner::IoReport(m),
                })
            }
            Err(e) => razoes.push(format!("IOReport: {e}")),
        }
        match Rapl::open_at(Path::new(RAPL_ROOT)) {
            Ok(r) => {
                return Ok(Meter {
                    inner: Inner::Rapl(r),
                })
            }
            Err(e) => razoes.push(format!("RAPL: {e}")),
        }
        razoes.push("NVML: ainda não implementado (ADR-0010, fatia seguinte)".into());
        Err(format!(
            "no energy sensor available — {}",
            razoes.join("; ")
        ))
    }

    /// Nome da fonte (`"ioreport"`, `"rapl"`).
    pub fn source(&self) -> &'static str {
        match &self.inner {
            Inner::Rapl(_) => "rapl",
            #[cfg(target_os = "macos")]
            Inner::IoReport(_) => "ioreport",
        }
    }

    /// O que os contadores cobrem — para quem publica o número saber o que está a afirmar.
    pub fn scope(&self) -> &'static str {
        match &self.inner {
            Inner::Rapl(_) => "package (RAPL): whole CPU package(s) and DRAM where exposed; includes other processes",
            #[cfg(target_os = "macos")]
            Inner::IoReport(_) => "SoC (IOReport Energy Model): CPU+GPU+ANE+DRAM; includes other processes",
        }
    }

    /// Lê os contadores agora.
    pub fn sample(&self) -> Result<Sample, String> {
        let inner = match &self.inner {
            Inner::Rapl(r) => SampleInner::Rapl(r.read()?),
            #[cfg(target_os = "macos")]
            Inner::IoReport(m) => SampleInner::IoReport(m.sample()?),
        };
        Ok(Sample { inner })
    }

    /// Energia por domínio entre `a` (antes) e `b` (depois).
    pub fn delta(&self, a: &Sample, b: &Sample) -> Result<Vec<Domain>, String> {
        match (&self.inner, &a.inner, &b.inner) {
            (Inner::Rapl(r), SampleInner::Rapl(x), SampleInner::Rapl(y)) => Ok(r.delta(x, y)),
            #[cfg(target_os = "macos")]
            (Inner::IoReport(m), SampleInner::IoReport(x), SampleInner::IoReport(y)) => {
                m.delta(x, y)
            }
            #[allow(unreachable_patterns)]
            _ => Err("energy samples come from a different meter".into()),
        }
    }
}

// ─── RAPL (Linux powercap) ───────────────────────────────────────────────────

const RAPL_ROOT: &str = "/sys/class/powercap";

/// Uma zona RAPL: um pacote (`intel-rapl:N`) ou a sua sub-zona `dram`. As outras sub-zonas
/// (`core`, `uncore`) já estão contidas no pacote — somá-las contaria a energia duas vezes.
#[derive(Debug)]
struct Zone {
    name: String,
    energy: PathBuf,
    /// O contador dá a volta a este valor (µJ).
    max_range_uj: u64,
}

#[derive(Debug)]
struct Rapl {
    zones: Vec<Zone>,
}

impl Rapl {
    fn open_at(root: &Path) -> Result<Rapl, String> {
        let entries = std::fs::read_dir(root)
            .map_err(|e| format!("{} not available ({e})", root.display()))?;
        let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        dirs.sort();
        let mut zones = Vec::new();
        for dir in &dirs {
            let Some(base) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // Só pacotes de topo (`intel-rapl:N`), não `intel-rapl:N:M` nem `intel-rapl-mmio`.
            let Some(idx) = base.strip_prefix("intel-rapl:") else {
                continue;
            };
            if idx.contains(':') {
                continue;
            }
            let name = read_trim(&dir.join("name")).unwrap_or_else(|| base.to_string());
            if name == "psys" {
                continue; // plataforma inteira: sobrepõe-se aos pacotes
            }
            zones.push(zone(dir, name)?);
            // sub-zona dram: fora do pacote, soma-se à parte.
            let mut subs: Vec<PathBuf> = std::fs::read_dir(dir)
                .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
                .unwrap_or_default();
            subs.sort();
            for sub in subs {
                let is_sub = sub
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&format!("{base}:")));
                if is_sub && read_trim(&sub.join("name")).as_deref() == Some("dram") {
                    zones.push(zone(
                        &sub,
                        format!("{}-dram", zones.last().map_or("pkg", |z| z.name.as_str())),
                    )?);
                }
            }
        }
        if zones.is_empty() {
            return Err(format!("no RAPL zones under {}", root.display()));
        }
        let r = Rapl { zones };
        r.read()?; // falha já (permissões) em vez de na primeira amostra
        Ok(r)
    }

    fn read(&self) -> Result<Vec<u64>, String> {
        self.zones
            .iter()
            .map(|z| {
                let s = std::fs::read_to_string(&z.energy).map_err(|e| {
                    format!(
                        "cannot read {} ({e}) — RAPL counters are often root-only",
                        z.energy.display()
                    )
                })?;
                s.trim()
                    .parse::<u64>()
                    .map_err(|e| format!("bad value in {}: {e}", z.energy.display()))
            })
            .collect()
    }

    fn delta(&self, a: &[u64], b: &[u64]) -> Vec<Domain> {
        self.zones
            .iter()
            .zip(a.iter().zip(b))
            .map(|(z, (&x, &y))| {
                // O contador dá a volta em `max_energy_range_uj`: y < x ⇒ houve uma volta.
                let uj = if y >= x {
                    y - x
                } else {
                    z.max_range_uj.saturating_sub(x) + y
                };
                Domain {
                    name: z.name.clone(),
                    joules: uj as f64 / 1e6,
                }
            })
            .collect()
    }
}

fn zone(dir: &Path, name: String) -> Result<Zone, String> {
    let max = read_trim(&dir.join("max_energy_range_uj"))
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| format!("{}: missing max_energy_range_uj", dir.display()))?;
    Ok(Zone {
        name,
        energy: dir.join("energy_uj"),
        max_range_uj: max,
    })
}

fn read_trim(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
}

/// Converte um valor de energia na unidade de um canal IOReport para joules.
/// `None` para unidades desconhecidas — esse canal é ignorado em vez de adivinhado.
pub fn to_joules(value: i64, unit: &str) -> Option<f64> {
    let scale = match unit.trim() {
        "J" => 1.0,
        "mJ" => 1e-3,
        "uJ" | "µJ" => 1e-6,
        "nJ" => 1e-9,
        _ => return None,
    };
    Some(value as f64 * scale)
}

// ─── IOReport (macOS) ────────────────────────────────────────────────────────

#[cfg(target_os = "macos")]
mod ioreport {
    //! Ponte mínima ao `libIOReport.dylib` (API privada mas estável, usada pelo
    //! `powermetrics`) por `dlopen`, e ao CoreFoundation (sempre presente em macOS).

    use super::{to_joules, Domain};
    use std::ffi::{c_char, c_void, CStr, CString};

    type CFRef = *const c_void;
    const UTF8: u32 = 0x0800_0100;
    const RTLD_LAZY: i32 = 1;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(alloc: CFRef, s: *const c_char, enc: u32) -> CFRef;
        fn CFDictionaryGetValue(d: CFRef, k: CFRef) -> CFRef;
        fn CFArrayGetCount(a: CFRef) -> isize;
        fn CFArrayGetValueAtIndex(a: CFRef, i: isize) -> CFRef;
        fn CFStringGetCString(s: CFRef, buf: *mut c_char, n: isize, enc: u32) -> u8;
        fn CFRelease(r: CFRef);
    }
    extern "C" {
        fn dlopen(path: *const c_char, flags: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, sym: *const c_char) -> *mut c_void;
    }

    type CopyChannels = unsafe extern "C" fn(CFRef, CFRef, u64, u64, u64) -> CFRef;
    type CreateSub = unsafe extern "C" fn(CFRef, CFRef, *mut CFRef, u64, CFRef) -> CFRef;
    type CreateSamples = unsafe extern "C" fn(CFRef, CFRef, CFRef) -> CFRef;
    type SamplesDelta = unsafe extern "C" fn(CFRef, CFRef, CFRef) -> CFRef;
    type ChannelStr = unsafe extern "C" fn(CFRef) -> CFRef;
    type IntValue = unsafe extern "C" fn(CFRef, i32) -> i64;

    /// Um objecto CoreFoundation com dono: liberta-se no `Drop`.
    pub struct Owned(CFRef);
    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` veio de uma função Create/Copy do CF/IOReport (regra do
                // "Create rule": somos donos de uma referência) e é libertado uma só vez.
                unsafe { CFRelease(self.0) }
            }
        }
    }

    pub type RawSample = Owned;

    fn cfstr(s: &str) -> Result<Owned, String> {
        let c = CString::new(s).map_err(|e| e.to_string())?;
        // SAFETY: `c` é uma string C válida e terminada em NUL durante a chamada.
        let r = unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) };
        if r.is_null() {
            return Err(format!("CFStringCreateWithCString({s}) failed"));
        }
        Ok(Owned(r))
    }

    fn rust_string(s: CFRef) -> Option<String> {
        if s.is_null() {
            return None;
        }
        let mut buf = [0 as c_char; 256];
        // SAFETY: `s` é um CFString (devolvido pelo IOReport, sem transferência de posse) e
        // `buf` tem o tamanho declarado; o CF escreve no máximo `len` bytes incluindo o NUL.
        let ok = unsafe { CFStringGetCString(s, buf.as_mut_ptr(), buf.len() as isize, UTF8) };
        if ok == 0 {
            return None;
        }
        // SAFETY: em sucesso o CF garante uma string terminada em NUL dentro de `buf`.
        Some(
            unsafe { CStr::from_ptr(buf.as_ptr()) }
                .to_string_lossy()
                .into_owned(),
        )
    }

    pub struct IoReport {
        _channels: Owned,
        sub: Owned,
        subbed: Owned,
        create_samples: CreateSamples,
        samples_delta: SamplesDelta,
        channel_name: ChannelStr,
        unit_label: ChannelStr,
        int_value: IntValue,
        key_channels: Owned,
    }

    impl IoReport {
        pub fn open() -> Result<IoReport, String> {
            // SAFETY: caminho C estático; `dlopen` devolve NULL em falha (verificado).
            let h = unsafe { dlopen(c"/usr/lib/libIOReport.dylib".as_ptr(), RTLD_LAZY) };
            if h.is_null() {
                return Err("libIOReport.dylib not found".into());
            }
            let sym = |name: &CStr| -> Result<*mut c_void, String> {
                // SAFETY: `h` é um handle válido de `dlopen`; `name` termina em NUL.
                let p = unsafe { dlsym(h, name.as_ptr()) };
                if p.is_null() {
                    Err(format!("symbol {} missing", name.to_string_lossy()))
                } else {
                    Ok(p)
                }
            };
            // SAFETY (todos os transmute abaixo): cada símbolo é uma função C do IOReport com
            // exactamente esta assinatura (a mesma usada pelo powermetrics/macmon); o ponteiro
            // foi verificado não-nulo.
            let copy: CopyChannels = unsafe {
                std::mem::transmute::<*mut c_void, CopyChannels>(sym(
                    c"IOReportCopyChannelsInGroup",
                )?)
            };
            let create_sub: CreateSub = unsafe {
                std::mem::transmute::<*mut c_void, CreateSub>(sym(c"IOReportCreateSubscription")?)
            };
            let create_samples: CreateSamples = unsafe {
                std::mem::transmute::<*mut c_void, CreateSamples>(sym(c"IOReportCreateSamples")?)
            };
            let samples_delta: SamplesDelta = unsafe {
                std::mem::transmute::<*mut c_void, SamplesDelta>(sym(
                    c"IOReportCreateSamplesDelta",
                )?)
            };
            let channel_name: ChannelStr = unsafe {
                std::mem::transmute::<*mut c_void, ChannelStr>(sym(
                    c"IOReportChannelGetChannelName",
                )?)
            };
            let unit_label: ChannelStr = unsafe {
                std::mem::transmute::<*mut c_void, ChannelStr>(sym(c"IOReportChannelGetUnitLabel")?)
            };
            let int_value: IntValue = unsafe {
                std::mem::transmute::<*mut c_void, IntValue>(sym(c"IOReportSimpleGetIntegerValue")?)
            };

            let group = cfstr("Energy Model")?;
            // SAFETY: `group` é um CFString válido; os restantes argumentos são os nulos/zeros
            // documentados (todos os subgrupos). Devolve um dicionário com dono (Copy rule).
            let channels = Owned(unsafe { copy(group.0, std::ptr::null(), 0, 0, 0) });
            if channels.0.is_null() {
                return Err("no \"Energy Model\" channels (not Apple Silicon, or a VM)".into());
            }
            let mut subbed: CFRef = std::ptr::null();
            // SAFETY: `channels` é o dicionário acima; `subbed` recebe um objecto com dono.
            let sub = Owned(unsafe {
                create_sub(
                    std::ptr::null(),
                    channels.0,
                    &mut subbed,
                    0,
                    std::ptr::null(),
                )
            });
            if sub.0.is_null() || subbed.is_null() {
                return Err("IOReportCreateSubscription failed".into());
            }
            let m = IoReport {
                _channels: channels,
                sub,
                subbed: Owned(subbed),
                create_samples,
                samples_delta,
                channel_name,
                unit_label,
                int_value,
                key_channels: cfstr("IOReportChannels")?,
            };
            // Uma subscrição sem nenhum canal de energia conhecido não é um medidor.
            let a = m.sample()?;
            let b = m.sample()?;
            if m.raw_delta(&a, &b)?.0 == 0 {
                return Err("Energy Model has no CPU/GPU/ANE/DRAM channels".into());
            }
            Ok(m)
        }

        pub fn sample(&self) -> Result<Owned, String> {
            // SAFETY: `sub`/`subbed` são a subscrição viva deste medidor.
            let s = unsafe { (self.create_samples)(self.sub.0, self.subbed.0, std::ptr::null()) };
            if s.is_null() {
                return Err("IOReportCreateSamples failed".into());
            }
            Ok(Owned(s))
        }

        /// Soma por domínio. Devolve também quantos canais conhecidos foram vistos.
        fn raw_delta(&self, a: &Owned, b: &Owned) -> Result<(usize, Vec<Domain>), String> {
            // SAFETY: `a` e `b` são amostras vivas desta subscrição.
            let d = Owned(unsafe { (self.samples_delta)(a.0, b.0, std::ptr::null()) });
            if d.0.is_null() {
                return Err("IOReportCreateSamplesDelta failed".into());
            }
            // SAFETY: `d.0` é um CFDictionary válido; `key_channels` é um CFString nosso. O
            // valor devolvido não transfere posse (Get rule) e vive enquanto `d` viver.
            let arr = unsafe { CFDictionaryGetValue(d.0, self.key_channels.0) };
            if arr.is_null() {
                return Err("IOReport delta has no IOReportChannels".into());
            }
            let mut sums = [("cpu", 0.0f64), ("gpu", 0.0), ("ane", 0.0), ("dram", 0.0)];
            let mut seen = 0usize;
            // SAFETY: `arr` é o CFArray do dicionário acima.
            let n = unsafe { CFArrayGetCount(arr) };
            for i in 0..n {
                // SAFETY: `0 <= i < n`; o item não transfere posse.
                let item = unsafe { CFArrayGetValueAtIndex(arr, i) };
                // SAFETY (estas três chamadas): `item` é um canal do array; as funções só o lêem e
                // as strings devolvidas não transferem posse.
                let Some(name) = rust_string(unsafe { (self.channel_name)(item) }) else {
                    continue;
                };
                let Some(slot) = domain_of(&name) else {
                    continue;
                };
                let unit = rust_string(unsafe { (self.unit_label)(item) }).unwrap_or_default();
                let Some(j) = to_joules(unsafe { (self.int_value)(item, 0) }, &unit) else {
                    continue;
                };
                seen += 1;
                if let Some(s) = sums.iter_mut().find(|(k, _)| *k == slot) {
                    s.1 += j;
                }
            }
            let domains = sums
                .iter()
                .map(|(k, j)| Domain {
                    name: (*k).to_string(),
                    joules: *j,
                })
                .collect();
            Ok((seen, domains))
        }

        pub fn delta(&self, a: &Owned, b: &Owned) -> Result<Vec<Domain>, String> {
            Ok(self.raw_delta(a, b)?.1)
        }
    }

    /// Mapeia um canal do "Energy Model" para o seu domínio, SEM contar duas vezes: os
    /// canais por cluster/núcleo (`PCPU0`, `MCPU1_0`, …) já estão dentro de "CPU Energy".
    pub(super) fn domain_of(name: &str) -> Option<&'static str> {
        match name {
            "CPU Energy" => Some("cpu"),
            "GPU Energy" => Some("gpu"),
            "DRAM" => Some("dram"),
            n if n.starts_with("ANE") => Some("ane"),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_zone(root: &Path, dir: &str, name: &str, uj: u64, max: u64) {
        let d = root.join(dir);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("name"), format!("{name}\n")).unwrap();
        std::fs::write(d.join("energy_uj"), format!("{uj}\n")).unwrap();
        std::fs::write(d.join("max_energy_range_uj"), format!("{max}\n")).unwrap();
    }

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("ayize-energy-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn rapl_conta_pacotes_e_dram_sem_duplicar_subzonas() {
        let root = tmp("zones");
        fake_zone(&root, "intel-rapl:0", "package-0", 1_000_000, 10_000_000);
        fake_zone(
            &root,
            "intel-rapl:0/intel-rapl:0:0",
            "core",
            500,
            10_000_000,
        ); // dentro do pacote
        fake_zone(
            &root,
            "intel-rapl:0/intel-rapl:0:1",
            "dram",
            2_000,
            10_000_000,
        );
        fake_zone(&root, "intel-rapl:1", "psys", 9, 10_000_000); // ignorado
        let r = Rapl::open_at(&root).unwrap();
        let names: Vec<&str> = r.zones.iter().map(|z| z.name.as_str()).collect();
        assert_eq!(names, ["package-0", "package-0-dram"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rapl_delta_trata_a_volta_do_contador() {
        let root = tmp("wrap");
        fake_zone(&root, "intel-rapl:0", "package-0", 0, 1_000_000);
        let r = Rapl::open_at(&root).unwrap();
        // 900_000 → 100_000 com volta em 1_000_000: 200_000 µJ = 0.2 J
        let d = r.delta(&[900_000], &[100_000]);
        assert_eq!(
            d,
            vec![Domain {
                name: "package-0".into(),
                joules: 0.2
            }]
        );
        // sem volta
        assert_eq!(r.delta(&[100], &[1_100])[0].joules, 0.001);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rapl_sem_zonas_ou_sem_raiz_e_erro_com_causa() {
        let root = tmp("empty");
        assert!(Rapl::open_at(&root).unwrap_err().contains("no RAPL zones"));
        assert!(Rapl::open_at(&root.join("nao-existe"))
            .unwrap_err()
            .contains("not available"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unidades_de_energia() {
        assert_eq!(to_joules(1500, "mJ"), Some(1.5));
        assert_eq!(to_joules(2_000_000, "uJ"), Some(2.0));
        assert_eq!(to_joules(3_000_000_000, "nJ"), Some(3.0));
        assert_eq!(to_joules(1, "W"), None); // potência não é energia: ignorado, não adivinhado
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ioreport_nao_conta_canais_por_nucleo() {
        use super::ioreport::domain_of;
        assert_eq!(domain_of("CPU Energy"), Some("cpu"));
        assert_eq!(domain_of("GPU Energy"), Some("gpu"));
        assert_eq!(domain_of("ANE0"), Some("ane"));
        assert_eq!(domain_of("PCPU0"), None);
        assert_eq!(domain_of("MCPU1_0"), None);
        assert_eq!(domain_of("GPU"), None);
    }

    /// Em hardware real (Apple Silicon) a medição tem de ver energia de CPU sob carga. Numa VM
    /// (CI) não há "Energy Model": `open` falha com a causa, e o teste só verifica isso.
    #[test]
    fn medidor_real_mede_ou_explica() {
        match Meter::open() {
            Ok(m) => {
                let a = m.sample().unwrap();
                let t = std::time::Instant::now();
                let mut x = 1u64;
                while t.elapsed().as_millis() < 200 {
                    x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                }
                std::hint::black_box(x);
                let b = m.sample().unwrap();
                let d = m.delta(&a, &b).unwrap();
                assert!(d.iter().all(|d| d.joules >= 0.0), "{d:?}");
                assert!(
                    total_joules(&d) > 0.0,
                    "200 ms de CPU sem energia medida: {d:?}"
                );
            }
            Err(e) => assert!(e.contains("no energy sensor"), "{e}"),
        }
    }
}
