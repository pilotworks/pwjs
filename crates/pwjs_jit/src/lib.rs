//! The JIT compiler. So far it only works on ARM64 with macOS. Elsewhere, everything runs in
//! the interpreter.

use pwjs_runtime::jit::Compiler;

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
pub mod arm64;
#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
mod baseline;
#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
pub mod memory;
#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
mod objects;
#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
mod optimizing;

/// The compiler for this platform, if there is one.
#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
pub const COMPILER: Option<Compiler> = Some(Compiler {
    compile: baseline::compile,
    compile_loop: optimizing::compile,
    compile_unit: optimizing::compile_unit,
});
#[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
pub const COMPILER: Option<Compiler> = None;
