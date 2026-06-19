//! Conjunto **fechado e tipado** dos códigos de erro de runtime da Ayize.
//!
//! Antes os códigos eram strings espalhadas (`rt("E0547", …)`), validadas só por
//! convenção/grep. Aqui são um `enum`: cada variante = **UMA causa** (documentada na
//! linha de cima), o conjunto é fechado, e um código inexistente ou um typo passa a
//! ser um **erro de compilação**. `native_err` valida contra este conjunto, por isso
//! nenhum código emitido pela stdlib escapa à taxonomia.

/// Define o enum `Code` + `as_str`/`from_str`/`doc` a partir de `(variante, "doc")`.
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
            /// Reconhece um código textual (validação de códigos vindos da stdlib).
            pub fn from_code(s: &str) -> Option<Code> {
                match s { $(s if s == stringify!($variant) => Some(Code::$variant),)* _ => None }
            }
        }
    };
}

define_codes! {
    (E0420, "name is not defined at runtime"),
    (E0426, "cannot assign to an undeclared name (use `let`)"),
    (E0501, "division or modulo by zero"),
    (E0502, "index out of range for a list, tuple or string"),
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
    (E0575, "unknown function in `spawn`"),
    (E0576, "deadlock: every task is blocked"),
    (E0577, "`close` expects a channel argument"),
    (E0578, "a `select` send case has no value"),
    (E0579, "enum constructor arity mismatch"),
    (E0580, "return/break/continue inside an expression branch of if/match"),
    (E0581, "wrong number of arguments to a function (arity)"),
    (E0582, "`recv_ok` expects a channel argument"),
    (E0600, "image: truncated PPM header"),
    (E0601, "image: not a P6 (binary RGB) PPM"),
    (E0602, "image: invalid width"),
    (E0603, "image: invalid height"),
    (E0604, "image: invalid maxval"),
    (E0605, "image: only 8-bit PPM (maxval 255) is supported"),
    (E0606, "image: PPM pixel data truncated"),
    (E0590, "regex: unexpected character"),
    (E0591, "regex: unbalanced `(`"),
    (E0592, "regex: trailing `\\`"),
    (E0593, "regex: unexpected token"),
    (E0594, "regex: unexpected end"),
    (E0595, "regex: trailing `\\` in class"),
    (E0596, "regex: bad range in class"),
    (E0597, "regex: unbalanced `[`"),
}

#[cfg(test)]
mod tests {
    use super::Code;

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

    #[test]
    fn codes_emitidos_pela_stdlib_sao_validos() {
        // TODOS os códigos emitidos pela stdlib/runtime (não só uma amostra) têm de
        // existir no enum — senão `native_err` rebaixa-os a E0531 em silêncio e a
        // taxonomia ganha buracos (foi assim que o gap dormente do `image` apareceu).
        let emitted = [
            "E0420", "E0426", "E0501", "E0502", "E0503", "E0504", "E0505", "E0510", "E0511",
            "E0512", "E0521", "E0522", "E0523", "E0524", "E0530", "E0531", "E0533", "E0534",
            "E0535", "E0536", "E0540", "E0541", "E0542", "E0543", "E0544", "E0545", "E0546",
            "E0547", "E0548", "E0549", "E0550", "E0551", "E0552", "E0553", "E0562", "E0563",
            "E0564", "E0570", "E0571", "E0572", "E0573", "E0574", "E0575", "E0576", "E0577",
            "E0578", "E0579", "E0580", "E0581", "E0582", "E0590", "E0591", "E0592", "E0593",
            "E0594", "E0595", "E0596", "E0597", "E0600", "E0601", "E0602", "E0603", "E0604",
            "E0605", "E0606",
        ];
        for s in emitted {
            assert!(Code::from_code(s).is_some(), "{s} é emitido mas não está no enum Code");
        }
    }
}
