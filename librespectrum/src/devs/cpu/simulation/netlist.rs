/// Maximum net id + 1 (net ids are sparsely distributed in `1..=3592`).
pub const MAX_NETS: usize = 3597;

/// Maximum transistor id + 1 (transistor ids are sparsely distributed in `251..=8880`).
pub const MAX_TRANS: usize = 8881;

use super::{NetDef, TransDef};

/// Mutable runtime state of a single net during a settle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NetState {
    /// Resolved logic level (false = low, true = high).
    pub state: bool,
    /// Whether this net is externally forced high.
    pub forced_high: bool,
    /// Whether this net is externally forced low.
    pub forced_low: bool,
    /// Whether this net can read as hi-Z (tri-state pin or internal bus).
    pub floats: bool,
}

/// The resolved netlist: static definitions plus derived adjacency and
/// per-settle runtime state.
///
/// Nets and transistors are stored in sparse, id-indexed vectors sized
/// [`MAX_NETS`] / [`MAX_TRANS`] respectively; absent ids are `None` (the
/// netlist has gaps, e.g. net 4 and transistor ids `< 251` are unused).
#[derive(Default)]
pub struct Netlist {
    pub nets: Vec<Option<NetDef>>,
    pub trans: Vec<Option<TransDef>>,
    /// Per net: transistors for which this net is the gate.
    pub net_gates: Vec<Vec<u16>>,
    /// Per net: transistors for which this net is a source/drain (c1 or c2).
    pub net_c1c2: Vec<Vec<u16>>,
    /// Per net: runtime state during settle.
    pub net_state: Vec<NetState>,
    /// Per transistor: whether it is currently on.
    pub trans_on: Vec<bool>,
}
