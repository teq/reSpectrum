use std::rc::Rc;

use crate::{
    core::{BusState, Identifiable, Identifier, NoReturnTask},
    devs::Device,
    yield_wait
};

/// Simulated Z80 CPU (based on a transistor/gate netlist)
#[derive(Default)]
pub struct SimZ80 {
    id: Identifier,
    bus: Rc<BusState>,
}

impl SimZ80 {

    /// Create a new simulated Z80.
    pub fn new(id: Identifier, bus: &Rc<BusState>) -> Self {
        Self {
            id,
            bus: Rc::clone(bus),
            ..Default::default()
        }
    }

}

impl Identifiable for SimZ80 {
    fn id(&self) -> Identifier { self.id }
}

impl Device for SimZ80 {

    fn run<'a>(&'a self) -> Box<dyn NoReturnTask + 'a> {

        Box::new(#[coroutine] move || {

            loop {
                yield_wait!(self.bus.clock.to_falling(1));
            }

        })

    }

}
