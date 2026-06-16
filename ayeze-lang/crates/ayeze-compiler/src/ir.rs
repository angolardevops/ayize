//! IR própria da Ayeze, em forma SSA (Static Single Assignment).
//!
//! Cada instrução produz exactamente um valor, identificado pelo seu índice
//! (`%0`, `%1`, ...). Isto torna as optimizações triviais: há sempre uma única
//! definição para cada valor.

use std::fmt;

/// Um valor SSA = o índice da instrução que o produz.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ValueId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IrOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Inst {
    ConstInt(i64),
    Bin { op: IrOp, lhs: ValueId, rhs: ValueId },
}

/// Uma função em IR: a lista de instruções (em SSA) e o valor de retorno.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct IrFunction {
    pub insts: Vec<Inst>,
    pub ret: Option<ValueId>,
}

impl IrFunction {
    pub fn new() -> Self {
        Self::default()
    }

    /// Emite uma instrução e devolve o seu `ValueId` (o índice na lista).
    pub fn push(&mut self, inst: Inst) -> ValueId {
        let id = ValueId(self.insts.len() as u32);
        self.insts.push(inst);
        id
    }
}

/// Imprime a IR num formato legível, estilo LLVM:
/// ```text
/// %0 = const 2
/// %1 = const 3
/// %2 = mul %0, %1
/// ret %2
/// ```
impl fmt::Display for IrFunction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, inst) in self.insts.iter().enumerate() {
            match inst {
                Inst::ConstInt(n) => writeln!(f, "%{i} = const {n}")?,
                Inst::Bin { op, lhs, rhs } => {
                    let m = match op {
                        IrOp::Add => "add",
                        IrOp::Sub => "sub",
                        IrOp::Mul => "mul",
                        IrOp::Div => "div",
                        IrOp::Mod => "mod",
                        IrOp::Pow => "pow",
                    };
                    writeln!(f, "%{i} = {m} %{}, %{}", lhs.0, rhs.0)?;
                }
            }
        }
        if let Some(r) = self.ret {
            write!(f, "ret %{}", r.0)?;
        }
        Ok(())
    }
}
