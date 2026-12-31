//! Guardar e conferir passwords com Argon2id (AEP-0063 §6), no formato PHC. O algoritmo é do crate `argon2`.
//!
//! PORQUÊ limites ao conferir: o texto guardado diz quanta memória e quantas passagens pede. Quem o conseguisse
//! escrever punha o servidor a gastar as que quisesse.

use crate::secret::equal;
use argon2::password_hash::phc::{Ident, PasswordHash};
use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};

/// Os da OWASP, e os que o crate traz por omissão. Escritos aqui para uma versão nova do crate não os mudar.
const MEMORY_KIB: u32 = 19 * 1024;
const PASSES: u32 = 2;
const LANES: u32 = 1;
const SALT: usize = 16;
const OUTPUT: usize = 32;

/// O mais que `verify` aceita gastar.
pub const MAX_MEMORY_KIB: u32 = 256 * 1024;
pub const MAX_PASSES: u32 = 16;

fn argon2id(memory: u32, passes: u32, lanes: u32, output: usize) -> Result<Argon2<'static>, String> {
    let params = Params::new(memory, passes, lanes, Some(output)).map_err(|e| e.to_string())?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

/// `$argon2id$v=19$m=19456,t=2,p=1$sal$resumo`, com um sal novo.
pub fn hash(password: &str) -> Result<String, String> {
    let fail = |e: String| format!("cannot hash the password: {e}");
    let mut salt = [0; SALT];
    getrandom::fill(&mut salt).map_err(|e| fail(e.to_string()))?;
    let hasher = argon2id(MEMORY_KIB, PASSES, LANES, OUTPUT).map_err(fail)?;
    let made = hasher.hash_password_with_salt(password.as_bytes(), &salt).map_err(|e| fail(e.to_string()))?;
    Ok(made.to_string())
}

/// Os três parâmetros, cada um uma vez e mais nenhum, e dentro dos limites.
fn costs(stored: &PasswordHash) -> Result<(u32, u32, u32), String> {
    let mut found = [None; 3];
    for (name, value) in stored.params.iter() {
        let slot = ["m", "t", "p"].iter().position(|n| *n == name.as_str());
        let slot = slot.ok_or_else(|| format!("unknown parameter `{name}`"))?;
        let value = value.decimal().map_err(|_| format!("`{name}` is not a number"))?;
        if found[slot].replace(value).is_some() {
            return Err(format!("`{name}` appears twice"));
        }
    }
    let [Some(memory), Some(passes), Some(lanes)] = found else {
        return Err("it needs the parameters `m`, `t` and `p`".into());
    };
    if memory > MAX_MEMORY_KIB {
        return Err(format!("it asks for {memory} KiB of memory, and the limit is {MAX_MEMORY_KIB}"));
    }
    if passes > MAX_PASSES {
        return Err(format!("it asks for {passes} passes, and the limit is {MAX_PASSES}"));
    }
    Ok((memory, passes, lanes))
}

/// `Err` se `stored` não for um resumo Argon2id válido, ou se pedir mais do que os limites.
pub fn verify(password: &str, stored: &str) -> Result<bool, String> {
    let bad = |e: String| format!("not a valid password hash: {e}");
    let stored = PasswordHash::new(stored).map_err(|e| bad(e.to_string()))?;
    if stored.algorithm != Ident::new_unwrap("argon2id") {
        return Err(bad(format!("the algorithm is `{}`, and only `argon2id` is accepted", stored.algorithm)));
    }
    if stored.version != Some(Version::V0x13.into()) {
        return Err(bad("the Argon2 version must be 19".into()));
    }
    let (memory, passes, lanes) = costs(&stored).map_err(bad)?;
    let (Some(salt), Some(want)) = (stored.salt, stored.hash) else {
        return Err(bad("the salt or the hash is missing".into()));
    };
    let mut got = vec![0; want.as_bytes().len()];
    let hasher = argon2id(memory, passes, lanes, got.len()).map_err(bad)?;
    hasher.hash_password_into(password.as_bytes(), &salt, &mut got).map_err(|e| bad(e.to_string()))?;
    Ok(equal(&got, want.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 9106, 5.3. Leva um segredo e dados associados, que a API não expõe: prende o crate.
    #[test]
    fn vector_do_rfc_9106() {
        use argon2::{AssociatedData, ParamsBuilder};
        let data = AssociatedData::new(&[4; 12]).unwrap();
        let params = ParamsBuilder::new().m_cost(32).t_cost(3).p_cost(4).data(data).output_len(32).build().unwrap();
        let hasher = Argon2::new_with_secret(&[3; 8], Algorithm::Argon2id, Version::V0x13, params).unwrap();
        let mut out = [0; 32];
        hasher.hash_password_into(&[1; 32], &[2; 16], &mut out).unwrap();
        let want = "0d640df58d78766c08c037a34a8b53c9d01ef0452d75b65eb52520e96b01e659";
        assert_eq!(crate::encoding::hex_encode(&out), want);
    }

    /// Os textos que a libsodium escreve conferem, com vários custos.
    #[test]
    fn confere_os_da_libsodium() {
        let mut seen = 0;
        for line in include_str!("../tests/vectors/libsodium-password.txt").lines().filter(|l| !l.starts_with('#')) {
            let (password, stored) = line.rsplit_once(' ').unwrap();
            assert_eq!(verify(password, stored), Ok(true), "{line}");
            assert_eq!(verify(&format!("{password}x"), stored), Ok(false), "{line}");
            seen += 1;
        }
        assert_eq!(seen, 12);
    }

    #[test]
    fn ida_e_volta_com_sal_novo() {
        let (a, b) = (hash("çorreia 🔑").unwrap(), hash("çorreia 🔑").unwrap());
        assert!(a.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{a}");
        assert_ne!(a, b);
        assert_eq!(verify("çorreia 🔑", &a), Ok(true));
        assert_eq!(verify("correia 🔑", &a), Ok(false));
        assert_eq!(verify("", &a), Ok(false));
    }

    const TAIL: &str = "c29tZXNhbHRzb21lc2FsdA$rOFsLGpcxgxjXOdsVBCd1vrfFw7VfGzQnTVDuvEhYnY";

    /// Um limite que falhasse só se notava pela conta: aqui mede-se a recusa, e que ela é imediata.
    #[test]
    fn recusa_custos_exagerados_sem_os_gastar() {
        let t0 = std::time::Instant::now();
        for (params, want) in [
            ("m=262145,t=1,p=1", "262145 KiB of memory, and the limit is 262144"),
            ("m=4294967295,t=1,p=1", "4294967295 KiB"),
            ("m=64,t=17,p=1", "17 passes, and the limit is 16"),
            ("m=64,t=4294967295,p=1", "4294967295 passes"),
        ] {
            let e = verify("x", &format!("$argon2id$v=19${params}${TAIL}")).unwrap_err();
            assert!(e.contains(want), "{params}: {e}");
        }
        assert!(t0.elapsed().as_millis() < 500);
        assert_eq!(verify("x", &format!("$argon2id$v=19$m=64,t=16,p=1${TAIL}")), Ok(false));
    }

    #[test]
    fn recusa_o_que_nao_e_um_resumo_argon2id() {
        for bad in [
            "", "x", "$", "$argon2id", "$argon2id$v=19$m=64,t=1,p=1",
            "$argon2id$v=19$m=64,t=1,p=1$c29tZXNhbHRzb21lc2FsdA",
            "$2b$12$R9h/cIPz0gi.URNNX3kh2OPST9/PgBkqquzi.Ss7KIUgO2t0jWMUW",
        ] {
            assert!(verify("x", bad).unwrap_err().starts_with("not a valid password hash: "), "{bad}");
        }
        for (head, want) in [
            ("$argon2i$v=19$m=64,t=1,p=1", "only `argon2id`"),
            ("$argon2d$v=19$m=64,t=1,p=1", "only `argon2id`"),
            ("$argon2id$v=16$m=64,t=1,p=1", "version must be 19"),
            ("$argon2id$m=64,t=1,p=1", "version must be 19"),
            ("$argon2id$v=19$m=64,t=1", "needs the parameters"),
            ("$argon2id$v=19$m=64,t=1,p=1,keyid=YWJj", "unknown parameter `keyid`"),
            ("$argon2id$v=19$m=4,t=1,p=1", "not a valid"),
            ("$argon2id$v=19$m=64,t=0,p=1", "not a valid"),
            ("$argon2id$v=19$m=64,t=1,p=0", "not a valid"),
            ("$argon2id$v=19$m=64,t=1,p=16777215", "not a valid"),
        ] {
            let e = verify("x", &format!("{head}${TAIL}")).unwrap_err();
            assert!(e.contains(want), "{head}: {e}");
        }
    }
}
