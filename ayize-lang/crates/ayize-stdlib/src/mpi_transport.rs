//! Backend de transporte distribuído **MPI** (AEP-21) — FFI DIRETO a `libmpi` (OpenMPI), SEM
//! crates de terceiros, exactamente como o backend CUDA fala com a GPU. Implementa o mesmo trait
//! `Transport` que o `TcpTransport`, mas as colectivas são as do MPI (`MPI_Allreduce`/`Allgatherv`/
//! `Bcast`/`Barrier`) — bandwidth-optimal e multi-nó, executadas por `mpirun -np N`.
//!
//! **Alvo: OpenMPI.** Os handles do MPI (`MPI_Comm`/`MPI_Datatype`/`MPI_Op`) são, no OpenMPI,
//! PONTEIROS para structs globais (`ompi_mpi_comm_world`, `ompi_mpi_double`, `ompi_mpi_op_sum`…);
//! tomamos o endereço desses símbolos. (No MPICH seriam inteiros — um backend à parte.)
//!
//! NOTA de determinismo: a ordem de redução do `MPI_Allreduce` é definida pela implementação, por
//! isso o resultado bate o `dist`/`TcpTransport` até à tolerância de vírgula-flutuante (não
//! bit-a-bit). Para um treino, a sincronia de pesos entre ranks mantém-se (todos recebem o MESMO
//! resultado do all-reduce).

use crate::dist::Op;
use crate::transport::Transport;
use std::ffi::c_void;
use std::os::raw::c_int;

fn e(msg: impl std::fmt::Display) -> String {
    format!("{}: {msg}", crate::codes::Code::E0537.as_str())
}

// Handles do OpenMPI: structs globais cujos ENDEREÇOS são os handles MPI.
extern "C" {
    static ompi_mpi_comm_world: c_void;
    static ompi_mpi_double: c_void;
    static ompi_mpi_int: c_void;
    static ompi_mpi_op_sum: c_void;
    static ompi_mpi_op_max: c_void;
    static ompi_mpi_op_min: c_void;
}

type Handle = *mut c_void;

fn comm_world() -> Handle {
    std::ptr::addr_of!(ompi_mpi_comm_world) as Handle
}
fn mpi_double() -> Handle {
    std::ptr::addr_of!(ompi_mpi_double) as Handle
}
fn mpi_int() -> Handle {
    std::ptr::addr_of!(ompi_mpi_int) as Handle
}
fn op_handle(op: Op) -> Handle {
    // Mean = Sum seguido de divisão por world_size (o MPI não tem MPI_MEAN).
    match op {
        Op::Sum | Op::Mean => std::ptr::addr_of!(ompi_mpi_op_sum) as Handle,
        Op::Max => std::ptr::addr_of!(ompi_mpi_op_max) as Handle,
        Op::Min => std::ptr::addr_of!(ompi_mpi_op_min) as Handle,
    }
}

extern "C" {
    fn MPI_Init(argc: *mut c_int, argv: *mut *mut *mut i8) -> c_int;
    fn MPI_Initialized(flag: *mut c_int) -> c_int;
    fn MPI_Comm_rank(comm: Handle, rank: *mut c_int) -> c_int;
    fn MPI_Comm_size(comm: Handle, size: *mut c_int) -> c_int;
    fn MPI_Allreduce(
        sendbuf: *const c_void,
        recvbuf: *mut c_void,
        count: c_int,
        datatype: Handle,
        op: Handle,
        comm: Handle,
    ) -> c_int;
    fn MPI_Allgather(
        sendbuf: *const c_void,
        sendcount: c_int,
        sendtype: Handle,
        recvbuf: *mut c_void,
        recvcount: c_int,
        recvtype: Handle,
        comm: Handle,
    ) -> c_int;
    fn MPI_Allgatherv(
        sendbuf: *const c_void,
        sendcount: c_int,
        sendtype: Handle,
        recvbuf: *mut c_void,
        recvcounts: *const c_int,
        displs: *const c_int,
        recvtype: Handle,
        comm: Handle,
    ) -> c_int;
    fn MPI_Bcast(buffer: *mut c_void, count: c_int, datatype: Handle, root: c_int, comm: Handle) -> c_int;
    fn MPI_Barrier(comm: Handle) -> c_int;
    fn MPI_Finalize() -> c_int;
    fn MPI_Finalized(flag: *mut c_int) -> c_int;
}

fn check(code: c_int, what: &str) -> Result<(), String> {
    if code == 0 {
        Ok(())
    } else {
        Err(e(format!("MPI {what} failed (code {code})")))
    }
}

/// Transporte MPI. O `rank`/`size` vêm de `MPI_COMM_WORLD` (definidos pelo `mpirun`).
pub struct MpiTransport {
    rank: usize,
    size: usize,
}

impl MpiTransport {
    /// Inicializa o MPI (idempotente — só uma vez por processo) e lê o rank/size de
    /// `MPI_COMM_WORLD`. Tem de ser chamado num processo lançado por `mpirun`.
    ///
    /// # Safety
    /// FFI a `libmpi`. Seguro se o processo foi lançado por `mpirun` (ou MPI singleton).
    pub fn init() -> Result<MpiTransport, String> {
        unsafe {
            let mut inited: c_int = 0;
            check(MPI_Initialized(&mut inited), "Initialized")?;
            if inited == 0 {
                check(MPI_Init(std::ptr::null_mut(), std::ptr::null_mut()), "Init")?;
            }
            let mut rank: c_int = 0;
            let mut size: c_int = 0;
            check(MPI_Comm_rank(comm_world(), &mut rank), "Comm_rank")?;
            check(MPI_Comm_size(comm_world(), &mut size), "Comm_size")?;
            Ok(MpiTransport { rank: rank as usize, size: size as usize })
        }
    }
}

impl Transport for MpiTransport {
    fn rank(&self) -> usize {
        self.rank
    }
    fn world_size(&self) -> usize {
        self.size
    }

    fn all_reduce(&mut self, buf: &mut [f64], op: Op) -> Result<(), String> {
        let n: c_int = crate::transport::mpi_count(buf.len(), "all_reduce")?;
        let mut recv = vec![0.0f64; buf.len()];
        unsafe {
            check(
                MPI_Allreduce(
                    buf.as_ptr() as *const c_void,
                    recv.as_mut_ptr() as *mut c_void,
                    n,
                    mpi_double(),
                    op_handle(op),
                    comm_world(),
                ),
                "Allreduce",
            )?;
        }
        if op == Op::Mean {
            let k = self.size as f64;
            for r in &mut recv {
                *r /= k;
            }
        }
        buf.copy_from_slice(&recv);
        Ok(())
    }

    fn all_gather(&mut self, local: &[f64]) -> Result<Vec<f64>, String> {
        // 1) troca os comprimentos (um int por rank) → counts.
        let my_len: c_int = crate::transport::mpi_count(local.len(), "all_gather")?;
        let mut counts = vec![0i32; self.size];
        unsafe {
            check(
                MPI_Allgather(
                    &my_len as *const c_int as *const c_void,
                    1,
                    mpi_int(),
                    counts.as_mut_ptr() as *mut c_void,
                    1,
                    mpi_int(),
                    comm_world(),
                ),
                "Allgather(counts)",
            )?;
        }
        // 2) displs (prefix-sum) + total — verificados (um `i32` que desse a volta fazia o MPI
        //    escrever fora de `recv`).
        let (displs, total) = crate::transport::gather_displacements(&counts)?;
        let mut recv = vec![0.0f64; total];
        // 3) Allgatherv dos buffers de f64.
        unsafe {
            check(
                MPI_Allgatherv(
                    local.as_ptr() as *const c_void,
                    my_len,
                    mpi_double(),
                    recv.as_mut_ptr() as *mut c_void,
                    counts.as_ptr(),
                    displs.as_ptr(),
                    mpi_double(),
                    comm_world(),
                ),
                "Allgatherv",
            )?;
        }
        Ok(recv)
    }

    fn broadcast(&mut self, buf: &mut [f64], root: usize) -> Result<(), String> {
        if root >= self.size {
            return Err(e(format!("broadcast root {root} out of range (world {})", self.size)));
        }
        let n: c_int = crate::transport::mpi_count(buf.len(), "broadcast")?;
        unsafe {
            check(
                MPI_Bcast(buf.as_mut_ptr() as *mut c_void, n, mpi_double(), root as c_int, comm_world()),
                "Bcast",
            )?;
        }
        Ok(())
    }

    fn barrier(&mut self) -> Result<(), String> {
        unsafe { check(MPI_Barrier(comm_world()), "Barrier") }
    }
}

impl Drop for MpiTransport {
    /// Finaliza o MPI quando o transporte cai (saída limpa — o `mpirun` exige `MPI_Finalize` antes
    /// de o processo sair, senão reporta terminação anormal). Idempotente via `MPI_Finalized`.
    fn drop(&mut self) {
        unsafe {
            let mut fin: c_int = 0;
            if MPI_Finalized(&mut fin) == 0 && fin == 0 {
                MPI_Finalize();
            }
        }
    }
}
