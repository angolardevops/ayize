//! O módulo [`http_reactor`](crate::http_reactor) em WebAssembly, onde não há sockets nem threads. O
//! `http.serve` recusa ao abrir o endereço, por isso `run` nunca chega a ser chamado.

use crate::sched::OwnedValue;
use ayize_parser::ast::Program;
use ayize_stdlib::http_server::ServerLimits;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[allow(dead_code)] // os campos do reactor verdadeiro, que quem chama preenche
pub(crate) struct Config {
    pub workers: usize,
    pub max_conns: usize,
    pub idle: Duration,
    pub write_deadline: Duration,
    pub out_high_water: usize,
    pub limits: ServerLimits,
    pub raw: bool,
    pub extra: Vec<OwnedValue>,
}

pub(crate) const OUT_HIGH_WATER: usize = 1 << 20;

pub(crate) fn run(_: &TcpListener, _: &str, _: Config, _: Arc<Program>, _: Option<PathBuf>) -> Result<(), String> {
    ayize_target::host_supports(ayize_target::Feature::Network)
}
