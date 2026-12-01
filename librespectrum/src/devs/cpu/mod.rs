//! CPU devices.
//!
//! This submodule hosts Z80 CPU device implementations. Each presents the same
//! [`crate::devs::Device`] / [`crate::core::CpuBus`] interface and is therefore
//! interchangeable in the system.
//!
//! [`crate::devs::SoftZ80`] is the software-interpreted implementation: it
//! fetches and decodes opcodes in software. Alternative simulation-based
//! implementations (e.g. a netlist simulator) can be added as sibling modules.

mod soft_z80;
pub use soft_z80::*;
