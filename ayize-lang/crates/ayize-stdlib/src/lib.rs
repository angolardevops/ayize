//! Biblioteca padrão da Ayize (Partes 14–16).
//!
//! Estado: alguns módulos são **reais e testados** (`json`, `flags`, `io`); os
//! restantes (net, http, tls, ssh, web, sql, ebpf, os, serving, científico, LLM)
//! são design — ver o tutor. À medida que a linguagem cresce, a superfície de cada
//! módulo migra de Rust para Ayize (`.az`).

pub mod autograd;
pub mod bpe;
pub mod unicode_tables;
pub mod chat;
pub mod checkpoint;
#[cfg(feature = "parquet")]
pub mod arrow_io;
pub mod codes;
pub mod complex;
pub mod context;
pub mod signal;
pub mod crypto;
pub mod csv;
pub mod cursor;
pub mod deque;
pub mod datetime;
pub mod encoding;
pub mod error;
pub mod flags;
pub mod column;
pub mod explore;
pub mod frame;
pub mod fs;
pub mod gguf;
mod tls;
pub mod toml;
pub mod vllm;
pub mod yaml;
pub mod zero;
pub mod gpt;
pub mod hash;
pub mod heap;
pub mod http;
pub mod http_server;
pub mod image;
pub mod io;
pub mod json;
pub mod kvcache;
pub mod linalg;
pub mod loader;
pub mod log;
pub mod model;
#[cfg(feature = "sql")]
pub mod mysql;
pub mod net;
pub mod netsec;
pub mod nn;
pub mod optim;
pub mod os;
pub mod path;
#[cfg(feature = "sql")]
pub mod postgres;
pub mod quant;
pub mod reshape;
pub mod rolling;
pub mod random;
pub mod regex;
pub mod s3;
pub mod safetensors;
pub mod scan;
pub mod sample;
pub mod sci;
#[cfg(feature = "sql")]
pub mod sql_wire;
#[cfg(feature = "sql")]
pub mod sqlite;
#[cfg(feature = "sql")]
pub mod sqlite_write;
pub mod stats;
pub mod strings;
pub mod serve;
pub mod dist;
pub mod transport;
#[cfg(feature = "mpi")]
pub mod mpi_transport;
pub mod dlpack;
pub mod energy;
pub mod trainbench;
pub mod onnx;
pub mod spm;
pub mod unicode_data;
pub mod table;
pub mod text;
pub mod vec;
pub mod uuid;
pub mod time;
pub mod tokenizer;
pub mod testkit;

pub use json::Json;
pub use random::Rng;
