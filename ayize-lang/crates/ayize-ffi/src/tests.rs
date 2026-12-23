//! Chamadas a sério, contra a libc e a libm do sistema e contra funções `extern "C"` deste ficheiro.
use super::*;

// O `Ret` e o `Arg` levam ponteiros, que não se comparam: aqui comparam-se só os valores.
impl PartialEq for Ret {
    fn eq(&self, o: &Ret) -> bool {
        match (self, o) {
            (Ret::Int(a), Ret::Int(b)) => a == b,
            (Ret::Float(a), Ret::Float(b)) => a == b,
            (Ret::Bool(a), Ret::Bool(b)) => a == b,
            (Ret::Str(a), Ret::Str(b)) => a == b,
            (Ret::Ptr(None), Ret::Ptr(None)) | (Ret::Void, Ret::Void) => true,
            _ => false,
        }
    }
}
impl std::fmt::Debug for Ret {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Ret::Int(n) => write!(f, "Int({n})"),
            Ret::Float(x) => write!(f, "Float({x})"),
            Ret::Bool(b) => write!(f, "Bool({b})"),
            Ret::Str(s) => write!(f, "Str({s:?})"),
            Ret::Ptr(p) => write!(f, "Ptr(nulo: {})", p.is_none()),
            Ret::Void => write!(f, "Void"),
        }
    }
}

fn direct(addr: usize, args: &[Ty], ret: Ty) -> Func {
    Func { name: "t".into(), addr, args: args.into(), ret, lock: None }
}

fn system(name: &str) -> Lib {
    let handle = sys::open(name, &policy::Target::System).unwrap();
    Lib { name: name.into(), handle, lock: Some(lock_for(handle)) }
}

#[test]
fn sem_lista_nada_abre() {
    // Nenhum teste deste crate chama `policy::set`: é o estado de quem se esqueceu.
    assert!(matches!(open("c", false), Err(Error::NotAllowed(_))));
}

#[test]
fn strlen_e_pow() {
    let strlen = system("c").func("strlen", &[Ty::Str], Ty::U64).unwrap();
    assert_eq!(strlen.call(&[Arg::Str("ayize")]), Ok(Ret::Int(5)));
    assert_eq!(strlen.call(&[Arg::Str("")]), Ok(Ret::Int(0)));
    let pow = system("m").func("pow", &[Ty::F64, Ty::F64], Ty::F64).unwrap();
    assert_eq!(pow.call(&[Arg::Float(2.0), Arg::Int(10)]), Ok(Ret::Float(1024.0)));
}

// A ordem alternada é o que a forma única de chamada tem de acertar.
extern "C" fn misto(a: i32, x: f64, b: u32, y: f32, c: i64, d: bool) -> f64 {
    a as f64 + x * 10.0 + b as f64 * 100.0 + y as f64 * 1000.0 + c as f64 * 1e4 + if d { 1e6 } else { 0.0 }
}
extern "C" fn seis_f32(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> f32 {
    a - b * 2.0 + c * 3.0 - d * 4.0 + e * 5.0 - f * 6.0
}
extern "C" fn seis_i64(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64) -> i64 {
    a - b * 2 + c * 3 - d * 4 + e * 5 - f * 6
}
extern "C" fn neg(a: i32) -> i32 {
    -a
}
extern "C" fn nao(a: bool) -> bool {
    !a
}
extern "C" fn tudo_a_um() -> u64 {
    u64::MAX
}
extern "C" fn nulo() -> *const std::ffi::c_char {
    std::ptr::null()
}
extern "C" fn latin1() -> *const std::ffi::c_char {
    c"\xe9".as_ptr()
}

#[test]
fn argumentos_misturados_chegam_ao_sitio_certo() {
    let f = direct(misto as *const () as usize, &[Ty::I32, Ty::F64, Ty::U32, Ty::F32, Ty::I64, Ty::Bool], Ty::F64);
    let r = f.call(&[Arg::Int(-1), Arg::Float(2.0), Arg::Int(3), Arg::Float(4.0), Arg::Int(5), Arg::Bool(true)]);
    assert_eq!(r, Ok(Ret::Float(-1.0 + 20.0 + 300.0 + 4000.0 + 50000.0 + 1e6)));
    let v = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0].map(Arg::Float);
    let f = direct(seis_f32 as *const () as usize, &[Ty::F32; 6], Ty::F32);
    assert_eq!(f.call(&v), Ok(Ret::Float(-21.0)));
    let v = [1, 2, 3, 4, 5, 6].map(Arg::Int);
    let f = direct(seis_i64 as *const () as usize, &[Ty::I64; 6], Ty::I64);
    assert_eq!(f.call(&v), Ok(Ret::Int(-21)));
}

#[test]
fn retornos() {
    let f = direct(neg as *const () as usize, &[Ty::I32], Ty::I32);
    assert_eq!(f.call(&[Arg::Int(7)]), Ok(Ret::Int(-7)));
    assert_eq!(f.call(&[Arg::Int(-7)]), Ok(Ret::Int(7)));
    let f = direct(nao as *const () as usize, &[Ty::Bool], Ty::Bool);
    assert_eq!(f.call(&[Arg::Bool(true)]), Ok(Ret::Bool(false)));
    assert_eq!(f.call(&[Arg::Bool(false)]), Ok(Ret::Bool(true)));
    let addr = tudo_a_um as *const () as usize;
    assert!(matches!(direct(addr, &[], Ty::U64).call(&[]), Err(Error::Range(_))));
    assert_eq!(direct(addr, &[], Ty::I64).call(&[]), Ok(Ret::Int(-1)));
    assert_eq!(direct(addr, &[], Ty::U32).call(&[]), Ok(Ret::Int(u32::MAX as i64)));
    assert_eq!(direct(addr, &[], Ty::Void).call(&[]), Ok(Ret::Void));
    assert_eq!(direct(nulo as *const () as usize, &[], Ty::Str).call(&[]), Ok(Ret::Str(None)));
    assert!(matches!(direct(latin1 as *const () as usize, &[], Ty::Str).call(&[]), Err(Error::Range(_))));
}

#[test]
fn argumentos_errados_sao_erros_antes_da_chamada() {
    // Endereço 0: se a chamada acontecesse, o teste morria.
    let f = |t: Ty| direct(0, &[t], Ty::Void);
    for (t, n) in [(Ty::I32, 1i64 << 31), (Ty::I32, i64::MIN), (Ty::U32, -1), (Ty::U32, 1 << 32), (Ty::U64, -1)] {
        assert!(matches!(f(t).call(&[Arg::Int(n)]), Err(Error::Range(_))), "{t:?} {n}");
    }
    assert!(matches!(f(Ty::F32).call(&[Arg::Float(1e300)]), Err(Error::Range(_))));
    assert!(matches!(f(Ty::Str).call(&[Arg::Str("a\0b")]), Err(Error::Range(_))));
    assert!(matches!(f(Ty::I64).call(&[Arg::Float(1.0)]), Err(Error::Type(_))));
    assert!(matches!(f(Ty::Bool).call(&[Arg::Int(1)]), Err(Error::Type(_))));
    assert!(matches!(f(Ty::Str).call(&[Arg::Other("nil")]), Err(Error::Type(_))));
    assert!(matches!(f(Ty::I64).call(&[]), Err(Error::Arity(_))));
}

#[test]
fn assinaturas_e_nomes_invalidos() {
    let c = system("c");
    assert!(matches!(c.func("strlen", &[Ty::I64; 7], Ty::Void), Err(Error::Signature(_))));
    assert!(matches!(c.func("strlen", &[Ty::Void], Ty::Void), Err(Error::Signature(_))));
    assert!(matches!(c.func("nao_existe_de_todo", &[], Ty::Void), Err(Error::Load(_))));
    assert!(matches!(c.func("a\0b", &[], Ty::Void), Err(Error::Signature(_))));
    assert!(matches!(sys::open("nao_existe_de_todo", &policy::Target::System), Err(Error::Load(_))));
}

#[test]
fn a_mesma_biblioteca_partilha_o_trinco() {
    let (a, b) = (system("c"), system("c"));
    assert!(Arc::ptr_eq(a.lock.as_ref().unwrap(), b.lock.as_ref().unwrap()));
}

static DENTRO: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static MAX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
extern "C" fn conta() {
    use std::sync::atomic::Ordering::SeqCst;
    MAX.fetch_max(DENTRO.fetch_add(1, SeqCst) + 1, SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(5));
    DENTRO.fetch_sub(1, SeqCst);
}

#[test]
fn uma_chamada_de_cada_vez_por_omissao() {
    let mut f = direct(conta as *const () as usize, &[], Ty::Void);
    let run = |f: &Func| {
        MAX.store(0, std::sync::atomic::Ordering::SeqCst);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| f.call(&[]).unwrap());
            }
        });
        MAX.load(std::sync::atomic::Ordering::SeqCst)
    };
    assert!(run(&f) > 1, "sem trinco as chamadas coincidem");
    f.lock = Some(Arc::default());
    assert_eq!(run(&f), 1);
}

extern "C" fn inverte(p: *mut u8, n: u64) {
    // SAFETY: os testes passam sempre o comprimento verdadeiro.
    unsafe { std::slice::from_raw_parts_mut(p, n as usize) }.reverse();
}

#[test]
fn bytes_vai_por_copia_e_o_buffer_por_endereco() {
    let f = direct(inverte as *const () as usize, &[Ty::Bytes, Ty::U64], Ty::Void);
    let original = *b"abc";
    f.call(&[Arg::Bytes(&original), Arg::Int(3)]).unwrap();
    assert_eq!(&original, b"abc", "o C escreveu num `bytes` imutável");
    let b = Buffer::from_bytes(b"abc").unwrap();
    f.call(&[Arg::Buffer(&b), Arg::Int(3)]).unwrap();
    assert_eq!(b.bytes(None).unwrap(), b"cba");
    assert_eq!(b.bytes(Some(2)).unwrap(), b"cb");
    assert!(matches!(b.bytes(Some(4)), Err(Error::Range(_))));
    f.call(&[Arg::Bytes(b""), Arg::Int(0)]).unwrap();
    f.call(&[Arg::Buffer(&Buffer::zeroed(0).unwrap()), Arg::Int(0)]).unwrap();
}

#[test]
fn buffer_le_e_escreve_valores_dentro_dos_limites() {
    let b = Buffer::zeroed(16).unwrap();
    let vai_e_vem = |ty, v: Arg, r: Ret| {
        b.set(ty, 3, &v).unwrap();
        assert_eq!(b.get(ty, 3).unwrap(), r, "{ty:?}");
    };
    vai_e_vem(Ty::I32, Arg::Int(-5), Ret::Int(-5));
    vai_e_vem(Ty::U32, Arg::Int(u32::MAX as i64), Ret::Int(u32::MAX as i64));
    vai_e_vem(Ty::I64, Arg::Int(i64::MIN), Ret::Int(i64::MIN));
    vai_e_vem(Ty::U64, Arg::Int(i64::MAX), Ret::Int(i64::MAX));
    vai_e_vem(Ty::F32, Arg::Float(1.5), Ret::Float(1.5));
    vai_e_vem(Ty::F64, Arg::Float(0.1), Ret::Float(0.1));
    vai_e_vem(Ty::Bool, Arg::Bool(true), Ret::Bool(true));
    vai_e_vem(Ty::Ptr, Arg::Nil, Ret::Ptr(None));
    b.set(Ty::I64, 0, &Arg::Int(-1)).unwrap();
    b.set(Ty::I32, 0, &Arg::Int(0)).unwrap();
    assert_eq!(b.get(Ty::U32, 4).unwrap(), Ret::Int(u32::MAX as i64), "um i32 só escreve 4 bytes");
    b.set(Ty::I64, 0, &Arg::Int(-1)).unwrap();
    assert!(matches!(b.get(Ty::U64, 0), Err(Error::Range(_))));
    b.get(Ty::I32, 12).unwrap();
    for at in [13, 16, usize::MAX] {
        assert!(matches!(b.get(Ty::I32, at), Err(Error::Range(_))), "{at}");
        assert!(matches!(b.set(Ty::I32, at, &Arg::Int(1)), Err(Error::Range(_))), "{at}");
    }
    assert!(matches!(b.set(Ty::I32, 0, &Arg::Int(1 << 40)), Err(Error::Range(_))));
    assert!(matches!(b.set(Ty::Str, 0, &Arg::Str("a")), Err(Error::Type(_))));
    assert!(matches!(b.get(Ty::Bytes, 0), Err(Error::Type(_))));
    assert!(matches!(Buffer::zeroed(usize::MAX), Err(Error::Range(_))));
}

static LIVRES: Mutex<Vec<usize>> = Mutex::new(Vec::new());
extern "C" fn liberta(p: usize) -> i32 {
    LIVRES.lock().unwrap().push(p);
    7
}
fn libertado(p: usize) -> usize {
    LIVRES.lock().unwrap().iter().filter(|x| **x == p).count()
}
extern "C" fn eco(p: usize) -> usize {
    p
}

#[test]
fn o_destrutor_corre_uma_vez() {
    let free = || direct(liberta as *const () as usize, &[Ty::Ptr], Ty::Void);
    // Ao largar o valor.
    let p = Ptr::new(0x10);
    p.own(free()).unwrap();
    assert_eq!(libertado(0x10), 0);
    drop(p);
    assert_eq!(libertado(0x10), 1);
    // `close` antes, e outra vez, e o fim do valor: uma só.
    let p = Ptr::new(0x20);
    p.own(free()).unwrap();
    assert!(matches!(p.own(free()), Err(Error::Range(_))), "dois destrutores seriam dois free");
    p.close().unwrap();
    p.close().unwrap();
    let e = direct(eco as *const () as usize, &[Ty::Ptr], Ty::Ptr);
    assert!(matches!(e.call(&[Arg::Ptr(&p)]), Err(Error::Range(m)) if m.contains("already freed")));
    assert!(p.own(free()).is_err());
    drop(p);
    assert_eq!(libertado(0x20), 1);
    // Sem destrutor, a memória é do C.
    let p = Ptr::new(0x30);
    assert!(p.close().is_err());
    drop(p);
    assert_eq!(libertado(0x30), 0);
}

#[test]
fn ponteiros_vao_e_voltam() {
    let e = direct(eco as *const () as usize, &[Ty::Ptr], Ty::Ptr);
    assert_eq!(e.call(&[Arg::Nil]).unwrap(), Ret::Ptr(None));
    let Ret::Ptr(Some(p)) = e.call(&[Arg::Ptr(&Ptr::new(0x40))]).unwrap() else { panic!() };
    assert_eq!(p.addr().unwrap(), 0x40);
    assert!(matches!(e.call(&[Arg::Int(1)]), Err(Error::Type(_))), "um inteiro não é um ponteiro");
    assert!(matches!(system("c").func("strlen", &[Ty::Str], Ty::Bytes), Err(Error::Signature(_))));
}
