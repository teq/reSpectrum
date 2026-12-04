/// Net definition loaded from `nets.csv`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetDef {
    pub id: u16,
    pub has_pullup: bool,
    pub name: Option<String>,
    pub comment: Option<String>,
}
