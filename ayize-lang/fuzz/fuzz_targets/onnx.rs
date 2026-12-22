//! ONNX (protobuf `ModelProto` + execução do grafo: um shape forjado num initializer
//! é onde a execução poderia indexar fora dos limites).
#![no_main]
use ayize_stdlib::onnx;
use libfuzzer_sys::fuzz_target;
use std::collections::HashMap;

fuzz_target!(|data: &[u8]| {
    if let Ok(m) = onnx::parse(data) {
        let _ = onnx::run(&m, &HashMap::new());
    }
});
