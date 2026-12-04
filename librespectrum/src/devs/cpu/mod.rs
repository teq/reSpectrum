//! CPU devices.
//!
//! This submodule hosts Z80 CPU device implementations. Each presents the same
//! [`crate::devs::Device`] / [`crate::core::CpuBus`] interface and is therefore
//! interchangeable in the system.

mod soft_z80;
pub use soft_z80::*;

mod sim_z80;
pub use sim_z80::*;

pub mod simulation;
