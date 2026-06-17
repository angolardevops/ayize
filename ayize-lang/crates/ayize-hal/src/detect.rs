//! Deteção das capacidades do hardware em runtime (degradação elegante).

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Caps {
    pub avx2: bool,
    pub avx512: bool,
}

/// Detecta as features do CPU. Em x86_64 usa os intrínsecos do Rust;
/// noutras arquitecturas devolve tudo `false` (caminho escalar).
pub fn detect() -> Caps {
    #[cfg(target_arch = "x86_64")]
    {
        Caps {
            avx2: std::is_x86_feature_detected!("avx2"),
            avx512: std::is_x86_feature_detected!("avx512f"),
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        Caps::default()
    }
}
