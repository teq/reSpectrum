/// Transistor definition loaded from `transistors.csv`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TransDef {
    pub id: u16,
    pub gate: u16,
    pub c1: u16,
    pub c2: u16,
}
