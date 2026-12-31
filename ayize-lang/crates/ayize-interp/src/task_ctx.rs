//! O estado do avaliador que pertence a UMA tarefa, num só sítio (AEP-0029, F1).
//!
//! Antes, este estado estava espalhado por nove `thread_local!` (em `conc`, `eval` e
//! `typing`). Isso só é correcto enquanto cada tarefa `spawn` tiver a sua própria
//! OS-thread. Com green threads (AEP-0029, F2), várias tarefas partilham uma thread e
//! uma tarefa pode retomar noutra: o estado tem de viajar COM a tarefa.
//!
//! Por isso [`TaskCtx`] junta esse estado. Cada corrotina tem o seu, na stack dela ([`enter`]), e a thread
//! só guarda um ponteiro para o da tarefa que está a correr: trocar de tarefa é trocar o ponteiro
//! ([`leave`] e [`resume`]), por muito estado que haja. As tarefas do backend `threads` entram da mesma
//! maneira, uma vez. Código fora de um programa usa o da própria thread.
//!
//! **Fica FORA daqui**, de propósito, o estado cujo escopo nunca contém uma passagem
//! do token (só vive dentro de uma operação que não chama código Ayize). Estes ficam
//! em `thread_local!`, e cada um é justificado em `THREAD_LOCAL_ALLOWLIST` (o teste
//! `thread_locals_sao_decididos`):
//! - `value::EQ_IN_PROGRESS`, `value::DEBUG_DEPTH`: guardas de recursão de `==` e de
//!   `{:?}`, que não chamam código Ayize;
//! - `linalg::FORCE_CPU`, `sqlite_write::BATCH` (stdlib): escopo de uma operação nativa.
//!
//! Cada regra está escrita no allowlist.

use crate::conc::ExecCtx;
use crate::eval::StrIndex;
use crate::typing::{EnumInfo, LambdaEntry, LetEntry, TypeInfo};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, DefaultHasher};
use std::rc::Rc;

/// Um frame da pilha de chamadas Ayize: `(função, última linha, span do statement, quantas
/// funções saíram deste lugar por uma chamada em cauda)`.
pub(crate) type Frame = (Rc<str>, u32, ayize_lexer::Span, u32);

/// `HashMap` com hasher fixo, para o [`TaskCtx`] poder ser inicializado em `const`
/// (um `thread_local!` `const` evita a verificação de inicialização preguiçosa em cada
/// acesso, que fica no caminho quente: cada chamada e cada statement). As chaves são
/// endereços e nomes de tipos do próprio programa, não dados de rede: não há risco de
/// HashDoS a evitar com sementes aleatórias.
pub(crate) type FixedMap<K, V> = HashMap<K, V, BuildHasherDefault<DefaultHasher>>;

const fn fixed_map<K, V>() -> FixedMap<K, V> {
    HashMap::with_hasher(BuildHasherDefault::new())
}

/// Um programa carregado num env preguiçoso e esse env (fraco), cujos tipos se registam
/// no primeiro pedido (ver `typing::type_info`).
pub(crate) type LazyTypes = (Rc<crate::env::LazyGlobal>, std::rc::Weak<RefCell<crate::env::Scope>>);

/// O estado da tarefa que está a correr nesta thread.
pub(crate) struct TaskCtx {
    /// Contexto de concorrência (escalonador, id, programa). `Rc`, para quem o usa
    /// poder largar o `borrow` antes de uma operação que passa o token.
    pub(crate) exec: RefCell<Option<Rc<ExecCtx>>>,
    /// `true` enquanto a tarefa corre uma secção de `conc::blocking` (fora do token).
    pub(crate) outside_token: Cell<bool>,
    /// Contador da preempção determinista (`conc::maybe_yield`). É POR TAREFA: se fosse
    /// por thread, a intercalação dependeria de que tarefas partilham a thread.
    pub(crate) yield_ticks: Cell<u32>,
    /// Profundidade de chamadas (o `MAX_CALL_DEPTH`, E0522).
    pub(crate) call_depth: Cell<usize>,
    /// A maior profundidade que a tarefa atingiu (decide se a stack dela volta ao pool:
    /// ver `green::recycle`).
    pub(crate) max_call_depth: Cell<usize>,
    /// Pilha de frames activos, para o traceback.
    pub(crate) frames: RefCell<Vec<Frame>>,
    /// Cache de uma entrada do índice de caracteres (`s[i]`). Guarda um `Rc<String>`
    /// DA tarefa: noutra tarefa da mesma thread, largá-lo seria tocar no contador de
    /// referências de um valor que não é dela.
    pub(crate) str_index: RefCell<Option<StrIndex>>,
    /// Tipagem gradual: `let` anotados, assinaturas e tipos declarados, registados
    /// quando a tarefa constrói o seu env a partir do programa.
    pub(crate) lets: RefCell<FixedMap<usize, LetEntry>>,
    pub(crate) lambdas: RefCell<FixedMap<usize, LambdaEntry>>,
    /// `None` = procurado e não declarado (não volta a procurar-se: ver `lazy_types`).
    pub(crate) types: RefCell<FixedMap<String, Option<Rc<TypeInfo>>>>,
    /// Os `enum` declarados, como `types` (AEP-0050: a leitura tipada de JSON).
    pub(crate) enums: RefCell<FixedMap<String, Option<Rc<EnumInfo>>>>,
    /// Os programas carregados num env preguiçoso, cujos tipos só se registam quando
    /// alguém os pede (ver `typing::type_info`). O env é fraco: o registo não pode
    /// segurar o env de uma tarefa (ou da `main` de uma corrida) depois do `teardown`.
    pub(crate) lazy_types: RefCell<Vec<LazyTypes>>,
    /// Os sockets e ponteiros que mudaram de tarefa e a que esta ainda tem uma referência (ver `crossing`).
    pub(crate) moved: RefCell<Vec<crate::crossing::MovedResource>>,
    /// Pilha de módulos em carregamento (qualifica os nomes dos tipos).
    pub(crate) module: RefCell<Vec<String>>,
    /// Os `test.describe` activos nesta tarefa (o caminho de um `it`). Uma tarefa
    /// `spawn` começa com o caminho de quem a criou.
    pub(crate) test_path: RefCell<Vec<String>>,
    /// As etiquetas desses `test.describe`, todas juntas.
    pub(crate) test_tags: RefCell<Vec<String>>,
    /// Os `test.expect(x)` desta tarefa que ainda não compararam nada: `(id, linha)`. Os que
    /// sobram no fim de um teste fazem-no falhar (ver `testrun::check_expects`).
    pub(crate) open_expects: RefCell<Vec<(u64, u32)>>,
    /// O teste a que esta tarefa pertence: o que ela está a correr, ou o que a criou.
    pub(crate) test_case: RefCell<Option<std::sync::Arc<crate::testrun::TestCase>>>,
    /// Endereço do `Yielder` da corrotina desta tarefa (backend `green`, AEP-0029 F2);
    /// `0` no backend `threads`.
    pub(crate) yielder: Cell<usize>,
    /// Depurador (`ayize debug`): a pilha desta tarefa, o ficheiro em carregamento, os
    /// corpos que o env dela registou, e se o cliente está a avaliar uma expressão.
    pub(crate) debug_frames: RefCell<Vec<crate::debug::LocalFrame>>,
    pub(crate) debug_loading_file: RefCell<Option<Rc<str>>>,
    pub(crate) debug_body_file: RefCell<FixedMap<usize, Rc<str>>>,
    pub(crate) debug_in_eval: Cell<bool>,
    /// O colector de ciclos (`gc`): os candidatos são `Weak` de valores DESTA tarefa.
    /// `None` até ao primeiro candidato, e numa `Box`, para uma tarefa parada não pagar
    /// o registo na sua stack.
    pub(crate) gc: RefCell<Option<Box<crate::gc::GcState>>>,
    /// O último tique do perfil que a tarefa viu (`profile`). Quem retoma recomeça a contar de agora
    /// (`profile::resume`).
    pub(crate) profile_seen: Cell<u64>,
}

impl TaskCtx {
    pub(crate) const fn new() -> Self {
        TaskCtx {
            exec: RefCell::new(None),
            outside_token: Cell::new(false),
            yield_ticks: Cell::new(0),
            call_depth: Cell::new(0),
            max_call_depth: Cell::new(0),
            frames: RefCell::new(Vec::new()),
            str_index: RefCell::new(None),
            lets: RefCell::new(fixed_map()),
            lambdas: RefCell::new(fixed_map()),
            types: RefCell::new(fixed_map()),
            enums: RefCell::new(fixed_map()),
            lazy_types: RefCell::new(Vec::new()),
            moved: RefCell::new(Vec::new()),
            module: RefCell::new(Vec::new()),
            test_path: RefCell::new(Vec::new()),
            test_tags: RefCell::new(Vec::new()),
            open_expects: RefCell::new(Vec::new()),
            test_case: RefCell::new(None),
            yielder: Cell::new(0),
            debug_frames: RefCell::new(Vec::new()),
            debug_loading_file: RefCell::new(None),
            debug_body_file: RefCell::new(fixed_map()),
            debug_in_eval: Cell::new(false),
            gc: RefCell::new(None),
            profile_seen: Cell::new(crate::profile::UNSEEN),
        }
    }
}

thread_local! {
    /// O estado da tarefa que corre nesta thread; nulo = o da própria thread, [`OWN`].
    static CURRENT: Cell<*const TaskCtx> = const { Cell::new(std::ptr::null()) };
    /// O estado de quem corre nesta thread fora de um programa.
    static OWN: TaskCtx = const { TaskCtx::new() };
}

/// O endereço do [`TaskCtx`] da tarefa corrente, calculado de novo em cada chamada.
///
/// Com green threads (AEP-0029 F2), uma corrotina pode suspender-se numa OS-thread e ser
/// retomada noutra. O LLVM trata o endereço de um thread-local como constante dentro de
/// uma função, e podia reutilizar o que calculou antes de uma chamada que suspende: a
/// tarefa leria depois o `CURRENT` da thread antiga, que já é de outra tarefa. Por
/// isso o endereço vem de uma função que não é inlined e que, por causa do `black_box`,
/// o compilador não pode tratar como pura: cada acesso volta a perguntar à thread actual.
#[inline(never)]
fn current() -> *const TaskCtx {
    let t = std::hint::black_box(CURRENT.get());
    if t.is_null() {
        OWN.with(|t| std::hint::black_box(t as *const TaskCtx))
    } else {
        t
    }
}

/// Muda o estado corrente desta thread e devolve o que lá estava. Não inlinada, pela mesma razão de
/// [`current`]: um `CURRENT.get()` na raiz da corrotina deixava lá guardada a base dos thread-locals da
/// thread onde a tarefa começou, e largar a tarefa noutra, com a primeira já terminada, dava SIGSEGV.
#[inline(never)]
fn set_current(t: *const TaskCtx) -> *const TaskCtx {
    CURRENT.replace(t)
}

/// Acesso ao estado da tarefa corrente.
///
/// Regra: `f` nunca passa o token nem se suspende (só lê ou escreve campos). Quem precisa
/// de uma operação de escalonador tira primeiro o que precisa (ver `conc::current_exec`).
#[inline]
pub(crate) fn with<R>(f: impl FnOnce(&TaskCtx) -> R) -> R {
    // SAFETY: o ponteiro é o `OWN` desta thread, que vive enquanto ela viver, ou o de um [`enter`],
    // que o retira de `CURRENT` antes de o estado morrer e sempre que a corrotina se suspende. E `f` corre
    // já, nesta thread, sem se suspender (regra acima): a referência não sobrevive a nada disso.
    f(unsafe { &*current() })
}

/// As funções na pilha da tarefa e a linha de cada uma, da raiz para a folha. Vazio se não se puder
/// ler agora: quem chama é o alocador, que corre a meio de qualquer coisa (até de um `push` na
/// própria pilha, ou do fim da thread) e não pode entrar em pânico.
pub(crate) fn frames_if_readable() -> Vec<(String, u32)> {
    let read = |t: &TaskCtx| {
        let frames = t.frames.try_borrow().ok()?;
        Some(frames.iter().map(|(n, l, ..)| (n.to_string(), *l)).collect())
    };
    let t = CURRENT.get();
    if t.is_null() {
        return OWN.try_with(read).ok().flatten().unwrap_or_default();
    }
    // SAFETY: como em [`with`].
    read(unsafe { &*t }).unwrap_or_default()
}

/// O `Yielder` da corrotina corrente (`0` se a tarefa não for uma corrotina).
pub(crate) fn yielder() -> usize {
    with(|t| t.yielder.get())
}

/// Regista o `Yielder` da corrotina que começa a correr nesta thread.
pub(crate) fn set_yielder(y: usize) {
    with(|t| t.yielder.set(y));
}

/// Corre `f`, o corpo de uma tarefa, com `t` como estado dela. No fim volta o que lá estava.
pub(crate) fn enter<R>(t: &TaskCtx, f: impl FnOnce() -> R) -> R {
    /// Também num pânico, e quando uma corrotina suspensa é largada: `t` vai morrer.
    struct Leave(*const TaskCtx);
    impl Drop for Leave {
        fn drop(&mut self) {
            set_current(self.0);
        }
    }
    let _leave = Leave(set_current(t));
    f()
}

/// [`enter`] com o estado que já é o corrente: a `main` do backend `threads` continua com o de quem a
/// chama. PORQUÊ, se não muda nada: com o ponteiro posto, [`current`] não tem de ir ao [`OWN`], que
/// custava 4 % em código só com chamadas.
pub(crate) fn enter_here<R>(f: impl FnOnce() -> R) -> R {
    // SAFETY: é o estado corrente desta thread, que não muda de dono nem morre enquanto `f` corre nela.
    enter(unsafe { &*current() }, f)
}

/// Esta thread deixa de ter uma corrotina a correr: chama-se antes de ela se suspender. Devolve o estado
/// dela, para [`resume`].
pub(crate) fn leave() -> *const TaskCtx {
    set_current(std::ptr::null())
}

/// A corrotina de quem é `t` (o que [`leave`] lhe devolveu) voltou a correr, talvez noutra thread.
pub(crate) fn resume(t: *const TaskCtx) {
    set_current(t);
}

/// Os `thread_local!` do workspace que ficam FORA do [`TaskCtx`], cada um com a razão
/// (AEP-0029 F1). `(ficheiro, nome, razão)`. Um thread-local novo no workspace faz
/// falhar o teste `thread_locals_sao_decididos` até ser decidido aqui: ou entra no
/// `TaskCtx`, ou fica provado que o seu escopo nunca contém uma passagem do token.
pub const THREAD_LOCAL_ALLOWLIST: &[(&str, &str, &str)] = &[
    (
        "ayize-interp/src/task_ctx.rs",
        "CURRENT",
        "o ponteiro para o TaskCtx da tarefa que corre: muda em cada troca",
    ),
    (
        "ayize-interp/src/task_ctx.rs",
        "OWN",
        "o TaskCtx da própria thread, de quem corre fora de um programa",
    ),
    (
        "ayize-interp/src/num.rs",
        "TYPES",
        "tabela constante dos tipos numéricos: nunca muda, e é igual em todas as threads",
    ),
    (
        "ayize-interp/src/value.rs",
        "EQ_IN_PROGRESS",
        "guarda de ciclos de `==`, vazia fora de uma comparação; `==` não chama código Ayize",
    ),
    (
        "ayize-interp/src/value.rs",
        "DEBUG_DEPTH",
        "guarda de profundidade de `{:?}`; a formatação não chama código Ayize",
    ),
    (
        "ayize-interp/src/vm/mod.rs",
        "POOL",
        "blocos de registos do bytecode que ninguém está a usar: vazios, sem valores de tarefa nenhuma",
    ),
    (
        "ayize-stdlib/src/linalg.rs",
        "FORCE_CPU",
        "escopo de `cpu_only(f)`, em que `f` é uma operação nativa de linalg (sem código Ayize)",
    ),
    (
        "ayize-stdlib/src/sqlite_write.rs",
        "BATCH",
        "escopo de `with_batch`, dentro de um `sql.exec_many` nativo (sem código Ayize)",
    ),
    (
        "ayize-rt/src/lib.rs",
        "DYN_ERROR",
        "runtime nativo (AOT): o backend nativo não baixa `spawn`",
    ),
    (
        "ayize-rt/src/lib.rs",
        "CHECKED_PENDING",
        "runtime nativo (AOT): idem",
    ),
    (
        "ayize-rt/src/lib.rs",
        "EFFECTS",
        "runtime nativo (AOT): idem",
    ),
    (
        "ayize-rt-std/src/lib.rs",
        "CELLS",
        "ponte do runtime nativo (AOT e JIT): idem; cada chamada à ponte repõe o valor ao sair",
    ),
    (
        "ayize-cli/src/fmt.rs",
        "COMMENTS",
        "`ayize fmt`: corre fora do avaliador e do escalonador",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Encontra os `static` declarados em `thread_local!` (ficheiro relativo a
    /// `crates/`, nome). `Err` se um `thread_local!` não tiver nenhum `static`
    /// reconhecível, para o teste não passar por não ter percebido o código.
    fn thread_locals_in(crates: &std::path::Path) -> Result<Vec<(String, String)>, String> {
        let mut found = Vec::new();
        let mut stack = vec![crates.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if path.is_dir() {
                    if name != "target" && !name.starts_with('.') {
                        stack.push(path);
                    }
                    continue;
                }
                if !name.ends_with(".rs") {
                    continue;
                }
                let src = std::fs::read_to_string(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                let rel = path
                    .strip_prefix(crates)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                for (at, _) in src.match_indices("thread_local!") {
                    // só as macros, não as menções em comentários ou strings
                    let line_start = src[..at].rfind('\n').map_or(0, |i| i + 1);
                    let before = src[line_start..at].trim();
                    if !before.is_empty() {
                        continue;
                    }
                    let body = &src[at..];
                    let end = body
                        .find("\n}")
                        .or_else(|| body.find("\n    }"))
                        .unwrap_or(body.len());
                    let statics: Vec<String> = body[..end]
                        .split("static ")
                        .skip(1)
                        .filter_map(|rest| rest.split(':').next())
                        .map(|n| n.trim().to_string())
                        .filter(|n| {
                            !n.is_empty()
                                && n.chars().all(|c| {
                                    c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'
                                })
                        })
                        .collect();
                    if statics.is_empty() {
                        return Err(format!("{rel}: thread_local! sem `static` reconhecível"));
                    }
                    found.extend(statics.into_iter().map(|n| (rel.clone(), n)));
                }
            }
        }
        found.sort();
        Ok(found)
    }

    /// Todo o `thread_local!` do workspace tem uma decisão escrita (AEP-0029 F1): o
    /// estado por tarefa vai para o `TaskCtx`; o resto fica listado, com a razão, em
    /// [`THREAD_LOCAL_ALLOWLIST`]. E nenhuma entrada do allowlist fica obsoleta.
    #[test]
    fn thread_locals_sao_decididos() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let crates = crates.canonicalize().expect("pasta crates/");
        let found = thread_locals_in(&crates).expect("ler o workspace");
        let undecided: Vec<_> = found
            .iter()
            .filter(|(f, n)| {
                !THREAD_LOCAL_ALLOWLIST
                    .iter()
                    .any(|(af, an, _)| af == f && an == n)
            })
            .collect();
        assert!(
            undecided.is_empty(),
            "thread_local! sem decisão (AEP-0029 F1): {undecided:?}. Se é estado da tarefa, \
             põe-no no TaskCtx; se o seu escopo nunca passa o token, junta-o a \
             THREAD_LOCAL_ALLOWLIST com a razão."
        );
        let stale: Vec<_> = THREAD_LOCAL_ALLOWLIST
            .iter()
            .filter(|(af, an, _)| !found.iter().any(|(f, n)| f == af && n == an))
            .map(|(f, n, _)| (f, n))
            .collect();
        assert!(
            stale.is_empty(),
            "entradas obsoletas em THREAD_LOCAL_ALLOWLIST: {stale:?}"
        );
    }

    /// Os candidatos do colector são da tarefa: outra tarefa na mesma thread não os vê, e
    /// voltam com a tarefa (no `green`, com um registo por thread, uma tarefa recolhia
    /// contentores de outra).
    #[test]
    fn candidatos_do_colector_viajam_com_a_tarefa() {
        crate::gc::collect();
        let antes = crate::gc::stats().candidates;
        let xs = crate::value::Value::list(Vec::new());
        crate::gc::note_container(&xs);
        assert_eq!(crate::gc::stats().candidates, antes + 1);
        enter(&TaskCtx::new(), || assert_eq!(crate::gc::stats().candidates, 0, "a outra tarefa começa sem candidatos"));
        assert_eq!(crate::gc::stats().candidates, antes + 1);
    }

    /// Cada corrotina tem o seu estado: o da thread, e o de outra, não se vêem, e o dela volta com ela,
    /// mesmo noutra thread.
    #[test]
    fn o_estado_e_de_cada_tarefa() {
        with(|t| t.call_depth.set(3));
        let (a, b) = (TaskCtx::new(), TaskCtx::new());
        enter(&a, || {
            with(|t| {
                assert_eq!(t.call_depth.get(), 0);
                t.call_depth.set(99);
                t.frames.borrow_mut().push((Rc::from("g"), 1, 0..1, 0));
            });
            assert_eq!(frames_if_readable(), [("g".to_string(), 1)]);
            let suspended = leave();
            with(|t| assert_eq!(t.call_depth.get(), 3, "suspensa, a thread volta ao estado dela"));
            enter(&b, || with(|t| assert!(t.call_depth.get() == 0 && t.frames.borrow().is_empty())));
            resume(suspended);
            with(|t| assert_eq!((t.call_depth.get(), t.frames.borrow().len()), (99, 1)));
        });
        with(|t| assert_eq!(t.call_depth.replace(0), 3));
    }

    /// Um pânico na corrotina não pode deixar a thread a apontar para um estado que já morreu.
    #[test]
    fn um_panico_nao_deixa_o_estado_na_thread() {
        let r = std::panic::catch_unwind(|| {
            let t = TaskCtx::new();
            enter(&t, || std::panic::resume_unwind(Box::new(())))
        });
        assert!(r.is_err() && CURRENT.get().is_null());
    }
}
