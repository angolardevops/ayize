//! Conjunto **fechado e tipado** dos códigos de erro de runtime da Ayize.
//!
//! Vive no crate base (`ayize-stdlib`) para que **tanto o interpretador como a
//! stdlib** possam emitir os códigos de forma tipada na ORIGEM (`err(Code::E0533, …)`),
//! e não como strings validadas só na ingestão. Cada variante = **UMA causa**
//! (documentada); o conjunto é fechado, por isso um código inexistente ou um typo
//! passa a ser um **erro de compilação**.

/// Define o enum `Code` + `as_str`/`from_code`/`doc` a partir de `(variante, "doc")`.
macro_rules! define_codes {
    ($(($variant:ident, $doc:literal)),* $(,)?) => {
        /// Código de erro de runtime (conjunto fechado; uma causa por variante).
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Code { $(#[doc = $doc] $variant),* }

        impl Code {
            /// O código textual (`"E0547"`), tal como aparece ao utilizador.
            pub fn as_str(self) -> &'static str {
                match self { $(Code::$variant => stringify!($variant)),* }
            }
            /// A causa única deste código (uma frase).
            pub fn doc(self) -> &'static str {
                match self { $(Code::$variant => $doc),* }
            }
            /// Reconhece um código textual (validação de códigos vindos de strings).
            pub fn from_code(s: &str) -> Option<Code> {
                match s { $(s if s == stringify!($variant) => Some(Code::$variant),)* _ => None }
            }
        }
    };
}

define_codes! {
    (E0420, "name is not defined at runtime"),
    (E0426, "unknown module / cannot assign to an undeclared name"),
    (E0427, "circular import of a module"),
    (E0501, "division or modulo by zero"),
    (E0502, "index out of range for a list, tuple, string or bytes"),
    (E0503, "a map index must be a string"),
    (E0504, "cannot destructure a value into the given number of names"),
    (E0505, "a condition must be a boolean"),
    (E0510, "invalid operation between two values of these types"),
    (E0511, "unary operator applied to the wrong type (`-`/`!`)"),
    (E0512, "negative exponent in an integer power (use floats)"),
    (E0521, "integer overflow"),
    (E0522, "recursion limit exceeded (possible infinite recursion)"),
    (E0523, "`?` used on a value that is not a Result"),
    (E0524, "an error propagated out of the program"),
    (E0530, "value is not callable"),
    (E0531, "wrong argument TYPE for a native function"),
    (E0533, "missing argument for a native function (arity)"),
    (E0534, "argument out of the valid range/domain"),
    (E0535, "value cannot be serialized to JSON"),
    (E0536, "file I/O read/write error"),
    (E0537, "distributed transport / network error"),
    (E0538, "serving / KV-cache error (paged attention)"),
    (E0539, "an opaque object handle cannot cross into native (compiled) code"),
    (E0540, "cannot access a field on a value of this type"),
    (E0541, "struct has no such field"),
    (E0542, "type has no such method"),
    (E0543, "cannot call a method on a value of this type"),
    (E0544, "module has no such member"),
    (E0545, "`len` used on an unsupported type or with arguments"),
    (E0546, "invalid argument to a list/collection method"),
    (E0547, "non-exhaustive match: no arm matched (add a `_` arm)"),
    (E0548, "map keys must be strings"),
    (E0549, "non-finite loss (NaN/Inf): training diverged"),
    (E0550, "assertion failed"),
    (E0551, "cannot destructure a value that is not a tuple/list"),
    (E0552, "destructuring arity mismatch"),
    (E0553, "key or column not found in a map/frame (lookup miss)"),
    (E0562, "tensor/frame shape mismatch"),
    (E0563, "parse/format error (CSV/JSON/safetensors)"),
    (E0564, "invalid HTTP request (URL/host/body)"),
    (E0570, "a concurrency op needs a running program (use `ayize run`)"),
    (E0571, "value cannot cross a channel (not transferable)"),
    (E0572, "send on a closed channel"),
    (E0573, "expected a channel"),
    (E0574, "invalid channel capacity"),
    (E0575, "`spawn` failed: unknown function, or the OS refused the task's thread or stack"),
    (E0576, "deadlock: every task is blocked"),
    (E0577, "`close` expects a channel argument"),
    (E0578, "a `select` send case has no value"),
    (E0579, "enum constructor arity mismatch"),
    (E0580, "return/break/continue inside an expression branch of if/match"),
    (E0581, "wrong number of arguments to a function (arity)"),
    (E0582, "`recv_ok` expects a channel argument"),
    (E0583, "one or more spawned tasks failed (unhandled error or internal panic)"),
    (E0584, "a test left containers alive in reference cycles: unreachable, freed only by the cycle collector (`ayize test --leaks`)"),
    (E0585, "memory limit exceeded (`AYIZE_MEMLIMIT`)"),
    (E0586, "the task was cancelled (`t.cancel()`, or its `task.scope` stopped)"),
    (E0587, "the `task.scope` deadline was exceeded"),
    (E0588, "regex: match step budget exhausted (a pattern that re-scans the text quadratically)"),
    (E0589, "GPU device error (out of GPU memory, kernel/driver failure, or device unusable after a fatal one)"),
    (E0600, "image: truncated PPM header"),
    (E0601, "image: not a P6 (binary RGB) PPM"),
    (E0602, "image: invalid width"),
    (E0603, "image: invalid height"),
    (E0604, "image: invalid maxval"),
    (E0605, "image: only 8-bit PPM (maxval 255) is supported"),
    (E0606, "image: PPM pixel data truncated"),
    (E0610, "parquet/arrow interop error"),
    (E0611, "invalid `@property`/`@setter` declaration in an `impl` block"),
    (E0612, "misuse of a property: assigning a read-only one, calling it like a method, or its setter returned Err"),
    (E0613, "invalid generic type parameter"),
    (E0614, "ffi: the native library is not allowed (`[ffi] allow` in Ayize.toml, or `--allow-ffi`)"),
    (E0615, "ffi: the native library or function cannot be loaded, or its signature is not supported"),
    (E0616, "the function is too large (more than 65,535 statements, constants or registers)"),
    (E0617, "unknown type name in an annotation"),
    (E0618, "annotation that is unknown, or not allowed on this declaration"),
    (E0619, "two `fn test_*` with the same name in one file"),
    (E0620, "the process ended in the middle of a test (`os.exit`, a crash, or a memory limit)"),
    (E0623, "`@pure` function that changes a value, does I/O, or uses something that is not pure"),
    (E0621, "a test left spawned tasks blocked or still running"),
    (E0622, "a test took longer than the `--timeout` of `ayize test`"),
    (E0629, "invalid `const`: not a constant expression, a name reused, or a float as a match pattern"),
    (E0630, "`infer` on a model that has both `predict` and `generate`"),
    (E0632, "a model does not do what its contract promises (`ayize test --model`)"),
    (E0631, "a model's `train`, `predict`, `generate` or `embed` returned an `Err`"),
    (E0640, "a decimal result does not fit in 28 digits without rounding"),
    (E0626, "incomplete signature: a parameter, a return value or a struct field without a type"),
    (E0627, "non-exhaustive match on a known type"),
    (E0628, "the type of a variable cannot be inferred: write it"),
    (E0590, "regex: unexpected character"),
    (E0591, "regex: unbalanced `(`"),
    (E0592, "regex: trailing `\\`"),
    (E0593, "regex: unexpected token"),
    (E0594, "regex: unexpected end"),
    (E0595, "regex: trailing `\\` in class"),
    (E0596, "regex: bad range in class"),
    (E0597, "regex: unbalanced `[`"),
    (E0598, "regex: backreferences are not supported"),
    (E0599, "regex: negated shorthand class is not supported inside `[...]`"),
    (E0554, "argument does not match the parameter's annotated type"),
    (E0555, "returned value does not match the function's annotated return type"),
    (E0556, "struct literal or field assignment does not match the struct declaration"),
    (E0557, "a `_`-prefixed module member is private to its module"),
    (E0558, "a `parallel.go`/`parallel.map` function mutates a captured value (the change would be lost)"),
    (E0559, "allocation limit exceeded (string repeat / range too large)"),
    (E0565, "channel already closed (`close` called twice)"),
    (E0566, "value does not match the variable's annotated type (`let x: T = …`)"),
}

/// Constrói a string de erro de uma função nativa **com o código tipado na origem**:
/// `err(Code::E0533, "msg")` → `"E0533: msg"`. Um typo no código passa a ser erro de
/// compilação; `native_err` (no interp) volta a reconhecê-lo via `Code::from_code`.
pub fn err(code: Code, msg: impl Into<String>) -> String {
    format!("{}: {}", code.as_str(), msg.into())
}

#[cfg(test)]
mod tests {
    use super::{err, Code};

    #[test]
    fn err_prefixa_o_codigo() {
        assert_eq!(err(Code::E0533, "missing arg"), "E0533: missing arg");
    }

    #[test]
    fn round_trip() {
        for c in [Code::E0501, Code::E0547, Code::E0576, Code::E0582, Code::E0531] {
            assert_eq!(Code::from_code(c.as_str()), Some(c));
        }
    }

    #[test]
    fn unknown_code_is_none() {
        assert_eq!(Code::from_code("E9999"), None);
        assert_eq!(Code::from_code("nonsense"), None);
    }

    /// REGRESSÃO (painel Guido): E0598 voltou a significar SÓ "regex backreferences"; o handle de
    /// objecto a cruzar a fronteira nativa passou a ter o seu próprio E0539. Antes, ambos eram 598
    /// → um Tensor na ponte nativa surgia como "regex: backreferences not supported".
    #[test]
    fn e0598_e_e0539_nao_colidem() {
        assert!(Code::E0598.doc().contains("backreference"));
        assert!(!Code::E0598.doc().contains("object"));
        assert!(Code::E0539.doc().contains("object"));
        assert_ne!(Code::E0598.doc(), Code::E0539.doc());
    }
}
