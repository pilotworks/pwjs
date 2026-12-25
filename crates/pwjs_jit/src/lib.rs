//! The JIT compilers. So far there is only the encoder for ARM64 and the memory for code.

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
pub mod arm64;
#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
pub mod memory;
