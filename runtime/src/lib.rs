//! Pure-Rust micro-runtime (`libcune_rt.a`) for LLVM-compiled cune programs.
//! Zero C code. Exports a stable C ABI invoked from generated LLVM 21 IR.
//!
//! Module structure:
//! - `string`      — string pool, strings, formatting
//! - `memory`      — object headers, heap, RC/GC, slab allocator
//! - `collections` — arrays, maps, sets
//! - `io`          — file I/O, channels, tasks, core modules
//! - `ffi`         — math, time, rand, path, generic C FFI

pub mod serde_rt;

pub mod string;
pub mod memory;
pub mod collections;
pub mod io;
pub mod ffi;

// Re-export all public items at crate root for C ABI compatibility
pub use string::*;
pub use memory::*;
pub use collections::*;
pub use io::*;
pub use ffi::*;
