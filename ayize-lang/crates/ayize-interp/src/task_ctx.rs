//! O estado do avaliador que pertence a UMA tarefa, num só sítio (AEP-0029, F1).
//!
//! Antes, este estado estava espalhado por nove `thread_local!` (em `conc`, `eval` e
//! `typing`). Isso só é correcto enquanto cada tarefa `spawn` tiver a sua própria
//! OS-thread. Com green threads (AEP-0029, F2), várias tarefas partilham uma thread e
//! uma tarefa pode retomar noutra: o estado tem de viajar COM a tarefa.
//!
//! Por isso [`TaskCtx`] junta esse estado, e [`take`]/[`install`] guardam-no e
//! repõem-no. O escalonador já faz isso em cada espera pelo token (ver `sched::park`),
//! ainda sobre OS-threads: é a mesma sequência que a F2 vai precisar. Sobre OS-threads,
//! guardar e repor na mesma thread não muda nada. Mas, se alguém segurar um `borrow`
//! deste estado ao atravessar uma passagem do token (o que a F2 tornaria num bug de
//! memória partilhada), [`take`] deteta-o já: um `debug_assert!` nos testes e no
//! conformance, e nunca um pânico em release.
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
use crate::typing::{LetEntry, TypeInfo};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, DefaultHasher};
use std::rc::Rc;

/// Um frame da pilha de chamadas Ayize: `(função, última linha, span do statement)`.
pub(crate) type Frame = (Rc<str>, u32, ayize_lexer::Span);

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
    /// `None` = procurado e não declarado (não volta a procurar-se: ver `lazy_types`).
    pub(crate) types: RefCell<FixedMap<String, Option<Rc<TypeInfo>>>>,
    /// Os programas carregados num env preguiçoso, cujos tipos só se registam quando
    /// alguém os pede (ver `typing::type_info`). O env é fraco: o registo não pode
    /// segurar o env de uma tarefa (ou da `main` de uma corrida) depois do `teardown`.
    pub(crate) lazy_types: RefCell<Vec<LazyTypes>>,
    /// Pilha de módulos em carregamento (qualifica os nomes dos tipos).
    pub(crate) module: RefCell<Vec<String>>,
    /// Os `test.describe` activos nesta tarefa (o caminho de um `it`). Uma tarefa
    /// `spawn` começa com o caminho de quem a criou.
    pub(crate) test_path: RefCell<Vec<String>>,
    /// Os `test.expect(x)` desta tarefa que ainda não compararam nada: `(id, linha)`. Os que
    /// sobram no fim de um teste fazem-no falhar (ver `testrun::check_expects`).
    pub(crate) open_expects: RefCell<Vec<(u64, u32)>>,
    /// O teste a que esta tarefa pertence: o que ela está a correr, ou o que a criou.
    pub(crate) test_case: RefCell<Option<std::sync::Arc<crate::testrun::TestCase>>>,
    /// Endereço do `Yielder` da corrotina desta tarefa (backend `green`, AEP-0029 F2);
    /// `0` se a tarefa não for uma corrotina (`main`, ou o backend `threads`).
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
    /// O último tique do perfil que a tarefa viu (`profile`). Não viaja no [`TaskState`]: quem
    /// retoma recomeça a contar de agora (`profile::resume`).
    pub(crate) profile_seen: Cell<u64>,
}

impl TaskCtx {
    const fn new() -> Self {
        TaskCtx {
            exec: RefCell::new(None),
            outside_token: Cell::new(false),
            yield_ticks: Cell::new(0),
            call_depth: Cell::new(0),
            max_call_depth: Cell::new(0),
            frames: RefCell::new(Vec::new()),
            str_index: RefCell::new(None),
            lets: RefCell::new(fixed_map()),
            types: RefCell::new(fixed_map()),
            lazy_types: RefCell::new(Vec::new()),
            module: RefCell::new(Vec::new()),
            test_path: RefCell::new(Vec::new()),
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
    static CURRENT: TaskCtx = const { TaskCtx::new() };
}

/// O endereço do `TaskCtx` desta thread, calculado de novo em cada chamada.
///
/// Com green threads (AEP-0029 F2), uma corrotina pode suspender-se numa OS-thread e ser
/// retomada noutra. O LLVM trata o endereço de um thread-local como constante dentro de
/// uma função, e podia reutilizar o que calculou antes de uma chamada que suspende: a
/// tarefa escreveria depois no `TaskCtx` da thread antiga, que já é de outra tarefa. Por
/// isso o endereço vem de uma função que não é inlined e que, por causa do `black_box`,
/// o compilador não pode tratar como pura: cada acesso volta a perguntar à thread actual.
#[inline(never)]
fn current() -> *const TaskCtx {
    CURRENT.with(|t| std::hint::black_box(t as *const TaskCtx))
}

/// Acesso ao estado da tarefa corrente.
///
/// Regra: `f` nunca passa o token nem se suspende (só lê ou escreve campos). Quem precisa
/// de uma operação de escalonador tira primeiro o que precisa (ver `conc::current_exec`).
#[inline]
pub(crate) fn with<R>(f: impl FnOnce(&TaskCtx) -> R) -> R {
    // SAFETY: o thread-local vive enquanto a thread viver, e `f` corre já, nesta thread,
    // sem se suspender (regra acima): a referência nunca é usada noutra thread nem depois
    // de a thread terminar.
    f(unsafe { &*current() })
}

/// As funções na pilha da tarefa e a linha de cada uma, da raiz para a folha. Vazio se não se puder
/// ler agora: quem chama é o alocador, que corre a meio de qualquer coisa (até de um `push` na
/// própria pilha, ou do fim da thread) e não pode entrar em pânico.
pub(crate) fn frames_if_readable() -> Vec<(String, u32)> {
    CURRENT
        .try_with(|t| {
            let frames = t.frames.try_borrow().ok()?;
            Some(frames.iter().map(|(n, l, _)| (n.to_string(), *l)).collect())
        })
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// O `Yielder` da corrotina corrente (`0` se a tarefa não for uma corrotina).
pub(crate) fn yielder() -> usize {
    with(|t| t.yielder.get())
}

/// Regista o `Yielder` da corrotina que começa a correr nesta thread.
pub(crate) fn set_yielder(y: usize) {
    with(|t| t.yielder.set(y));
}

/// O estado de uma tarefa parada, fora da thread: o que [`take`] devolve e
/// [`install`] repõe. `!Send` (tem `Rc`): na F2, mover isto entre threads é o `unsafe`
/// que a AEP-0029 isola em `green.rs`.
#[derive(Default)]
pub struct TaskState {
    exec: Option<Rc<ExecCtx>>,
    outside_token: bool,
    yield_ticks: u32,
    call_depth: usize,
    max_call_depth: usize,
    frames: Vec<Frame>,
    str_index: Option<StrIndex>,
    lets: FixedMap<usize, LetEntry>,
    types: FixedMap<String, Option<Rc<TypeInfo>>>,
    lazy_types: Vec<LazyTypes>,
    module: Vec<String>,
    test_path: Vec<String>,
    open_expects: Vec<(u64, u32)>,
    test_case: Option<std::sync::Arc<crate::testrun::TestCase>>,
    yielder: usize,
    debug_frames: Vec<crate::debug::LocalFrame>,
    debug_loading_file: Option<Rc<str>>,
    debug_body_file: FixedMap<usize, Rc<str>>,
    debug_in_eval: bool,
    gc: Option<Box<crate::gc::GcState>>,
    /// Campos que não foi possível trocar, porque alguém segurava um `borrow`. Ficaram
    /// na thread: [`install`] não os toca. Ver [`take`].
    held: Vec<&'static str>,
}

impl TaskState {
    /// Os campos que [`take`] teve de deixar na thread (vazio = troca completa).
    pub fn held(&self) -> &[&'static str] {
        &self.held
    }
}

/// Troca o conteúdo de `cell` com `slot`. Se `cell` estiver emprestado, não troca e
/// regista `name` em `held` (nunca entra em pânico).
fn swap_cell<T>(cell: &RefCell<T>, slot: &mut T, name: &'static str, held: &mut Vec<&'static str>) {
    match cell.try_borrow_mut() {
        Ok(mut cur) => std::mem::swap(&mut *cur, slot),
        Err(_) => held.push(name),
    }
}

/// Troca o estado da thread com `s`, campo a campo. Com `restoring`, só troca os
/// campos que `s` trouxe (os que ficaram retidos em `take` nunca saíram da thread).
fn swap_all(t: &TaskCtx, s: &mut TaskState, restoring: bool) {
    let held = std::mem::take(&mut s.held);
    let skip = |name: &str| restoring && held.contains(&name);
    let mut now_held = Vec::new();
    macro_rules! refcell {
        ($field:ident) => {
            if !skip(stringify!($field)) {
                swap_cell(&t.$field, &mut s.$field, stringify!($field), &mut now_held);
            }
        };
    }
    refcell!(exec);
    refcell!(frames);
    refcell!(str_index);
    refcell!(lets);
    refcell!(types);
    refcell!(lazy_types);
    refcell!(module);
    refcell!(test_path);
    refcell!(open_expects);
    refcell!(test_case);
    refcell!(debug_frames);
    refcell!(debug_loading_file);
    refcell!(debug_body_file);
    refcell!(gc);
    s.debug_in_eval = t.debug_in_eval.replace(s.debug_in_eval);
    s.outside_token = t.outside_token.replace(s.outside_token);
    s.yield_ticks = t.yield_ticks.replace(s.yield_ticks);
    s.call_depth = t.call_depth.replace(s.call_depth);
    s.max_call_depth = t.max_call_depth.replace(s.max_call_depth);
    s.yielder = t.yielder.replace(s.yielder);
    s.held = if restoring {
        now_held
    } else {
        held.into_iter().chain(now_held).collect()
    };
}

/// Retira o estado da tarefa corrente da thread (a thread fica com o estado de uma
/// tarefa nova) e devolve-o.
///
/// Um campo emprestado nesse momento fica na thread e é listado em
/// [`TaskState::held`]. Sobre OS-threads isso é inofensivo (a tarefa volta à mesma
/// thread), mas na F2 seria estado partilhado entre tarefas: os testes de debug
/// falham já com `debug_assert!`.
#[inline(never)] // inlinado, trazia cópias do estado para o frame de quem suspende
pub fn take() -> TaskState {
    let mut s = TaskState::default();
    with(|t| swap_all(t, &mut s, false));
    debug_assert!(
        s.held.is_empty(),
        "task_ctx::take: borrowed across a token hand-off: {:?} (AEP-0029 F1: no TaskCtx borrow may span a switch)",
        s.held
    );
    s
}

/// Como [`take`], mas para um `TaskState` que o chamador já tem (vazio), trocado no
/// lugar: quem suspende guarda um só `TaskState` no seu frame, sem cópias do retorno
/// (ver `Scheduler::park_green`).
#[inline(never)]
pub(crate) fn take_into(s: &mut TaskState) {
    with(|t| swap_all(t, s, false));
    debug_assert!(
        s.held.is_empty(),
        "task_ctx::take: borrowed across a token hand-off: {:?} (AEP-0029 F1: no TaskCtx borrow may span a switch)",
        s.held
    );
}

/// Como [`install`], no lugar: depois disto `s` tem o estado que a thread tinha.
#[inline(never)]
pub(crate) fn install_from(s: &mut TaskState) {
    with(|t| swap_all(t, s, true));
}

/// Repõe na thread o estado `s` de uma tarefa (o de [`take`]). Devolve o estado que a
/// thread tinha, que é descartado por quem não precisar dele.
#[inline(never)]
pub fn install(mut s: TaskState) -> TaskState {
    with(|t| swap_all(t, &mut s, true));
    s
}

/// Os `thread_local!` do workspace que ficam FORA do [`TaskCtx`], cada um com a razão
/// (AEP-0029 F1). `(ficheiro, nome, razão)`. Um thread-local novo no workspace faz
/// falhar o teste `thread_locals_sao_decididos` até ser decidido aqui: ou entra no
/// `TaskCtx`, ou fica provado que o seu escopo nunca contém uma passagem do token.
pub const THREAD_LOCAL_ALLOWLIST: &[(&str, &str, &str)] = &[
    (
        "ayize-interp/src/task_ctx.rs",
        "CURRENT",
        "o próprio TaskCtx da thread",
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
        let xs = crate::value::Value::List(Rc::new(RefCell::new(Vec::new())));
        crate::gc::note_container(&xs);
        assert_eq!(crate::gc::stats().candidates, antes + 1);
        let a = take();
        assert_eq!(crate::gc::stats().candidates, 0, "a outra tarefa começa sem candidatos");
        install(a);
        assert_eq!(crate::gc::stats().candidates, antes + 1);
    }

    /// `take` deixa a thread com o estado de uma tarefa nova e `install` repõe tudo,
    /// campo a campo, por cima de outro estado.
    #[test]
    fn take_e_install_trocam_todo_o_estado() {
        with(|t| {
            t.outside_token.set(true);
            t.yield_ticks.set(7);
            t.call_depth.set(3);
            t.frames.borrow_mut().push((Rc::from("f"), 12, 4..9));
            t.module.borrow_mut().push("lib".into());
        });
        let a = take();
        assert!(a.held().is_empty());
        with(|t| {
            assert!(!t.outside_token.get());
            assert_eq!(t.yield_ticks.get(), 0);
            assert_eq!(t.call_depth.get(), 0);
            assert!(t.frames.borrow().is_empty());
            assert!(t.module.borrow().is_empty());
            // estado de outra tarefa, a correr nesta thread
            t.call_depth.set(99);
            t.frames.borrow_mut().push((Rc::from("g"), 1, 0..1));
        });
        let b = install(a);
        assert_eq!(b.call_depth, 99);
        assert_eq!(b.frames.len(), 1);
        with(|t| {
            assert!(t.outside_token.get());
            assert_eq!(t.yield_ticks.get(), 7);
            assert_eq!(t.call_depth.get(), 3);
            assert_eq!(&*t.frames.borrow()[0].0, "f");
            assert_eq!(t.module.borrow().as_slice(), ["lib".to_string()]);
        });
        // limpa a thread do teste
        drop(take());
    }

    /// Um `borrow` vivo durante a troca não pode entrar em pânico em release: o campo
    /// fica na thread, é listado, e `install` não o sobrescreve.
    #[test]
    fn campo_emprestado_fica_na_thread_sem_panico() {
        with(|t| t.module.borrow_mut().push("m".into()));
        let mut s = TaskState::default();
        with(|t| {
            let _b = t.module.borrow();
            swap_all(t, &mut s, false);
        });
        assert_eq!(s.held(), ["module"]);
        with(|t| assert_eq!(t.module.borrow().as_slice(), ["m".to_string()]));
        with(|t| t.module.borrow_mut().push("n".into()));
        let _prev = install(s);
        // `module` nunca saiu da thread: install não o tocou
        with(|t| assert_eq!(t.module.borrow().len(), 2));
        drop(take());
    }
}
