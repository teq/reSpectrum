use std::{
    cell::Cell, ops::{Coroutine, CoroutineState, Deref}, pin::Pin, rc::Rc
};

use crate::{
    core::{BusState, Identifiable, Identifier, NoReturnTask, Task, U16Cell}, cpu::{
        Flags, decoder::instruction_decoder, tokens::{AluOp, BlockOp, Condition, IntMode, MCycle, Reg, RegPair, ShiftOp, Token, TokenType}
    }, devs::{BreakpointManager, Device}, mkword, spword, yield_break_if, yield_from, yield_wait
};

/// Z80 CPU registers and state
#[derive(Default)]
pub struct CpuState {
    pub af: U16Cell,
    pub bc: U16Cell,
    pub de: U16Cell,
    pub hl: U16Cell,
    pub alt_af: U16Cell,
    pub alt_bc: U16Cell,
    pub alt_de: U16Cell,
    pub alt_hl: U16Cell,
    pub ix: U16Cell,
    pub iy: U16Cell,
    pub sp: U16Cell,
    pub wz: U16Cell,
    pub ir: U16Cell,
    pub pc: U16Cell,
    pub iff1: Cell<bool>,
    pub iff2: Cell<bool>,
    pub im: Cell<IntMode>,
    pub int: Cell<bool>,
    pub nmi: Cell<bool>,
    pub halt: Cell<bool>,
}

/// Software-interpreted Z80 CPU
#[derive(Default)]
pub struct SoftZ80 {
    id: Identifier,
    bus: Rc<BusState>,
    breakpoints: Rc<BreakpointManager>,
    state: CpuState,
    /// Absolute htcycle when the current M-cycle started
    mcycle_start: Cell<u64>,
}

impl Deref for SoftZ80 {
    type Target = CpuState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl Identifiable for SoftZ80 {
    fn id(&self) -> Identifier { self.id }
}

impl Device for SoftZ80 {

    /// Run CPU device task
    fn run<'a>(&'a self) -> Box<dyn NoReturnTask + 'a> {

        Box::new(#[coroutine] move || {

            self.bus.m1.drive(self, false);
            self.bus.busak.drive(self, false);

            let mut pc = self.rp(RegPair::PC).get();

            // Instruction loop
            'fetch: loop {

                self.rp(RegPair::PC).set(pc);

                yield_break_if!(self.breakpoints.before_opcode_read(pc));
                yield_break_if!(self.breakpoints.cpu_state_match(&self.state));

                // Reset HALT state if NMI or INT triggered
                if self.nmi.get() || (self.int.get() && self.iff1.get()) {
                    self.halt.set(false);
                }
                self.bus.halt.drive(self, self.halt.get());

                let mut decoder = instruction_decoder();
                let mut upnext = TokenType::Opcode;

                // Instruction decode loop
                let instruction = loop {

                    // Read the next byte using appropriate M-cycle
                    let byte: u8 = match upnext {
                        TokenType::Opcode => {
                            // Process possible interrupts (NMI or INT)
                            if self.nmi.get() {
                                // Handle non maskable interrupt: push PC, jump to 0x0066
                                self.nmi.set(false);
                                self.iff1.set(false);
                                yield_from!(self.opcode_read(pc)); // CPU reads the opcode, but ignores it
                                yield_from!(self.mcycle_extend(5)); // Extend M1 to 5 t-cycles
                                yield_from!(self.stack_push(pc));
                                pc = 0x0066;
                                continue 'fetch;
                            } else if self.int.get() && self.iff1.get() {
                                // Handle maskable interrupt
                                self.int.set(false);
                                self.iff1.set(false);
                                self.iff2.set(false);
                                let vec_byte = yield_from!(self.interrupt_response(pc));
                                match self.im.get() {
                                    // IM0: external device supplies opcode; it is responsible for
                                    // pushing PC (e.g. via an injected RST instruction)
                                    IntMode::IM0 | IntMode::IM01 => vec_byte,
                                    IntMode::IM1 => {
                                        // Push PC and jump to fixed address 0x0038
                                        yield_from!(self.mcycle_extend(7)); // Extend IR to 7 t-cycles
                                        yield_from!(self.stack_push(pc));
                                        pc = 0x0038;
                                        continue 'fetch;
                                    },
                                    IntMode::IM2 => {
                                        // Push PC, read 16-bit vector from table at (I:vec_byte)
                                        yield_from!(self.mcycle_extend(7)); // Extend IR to 7 t-cycles
                                        yield_from!(self.stack_push(pc));
                                        let vec_addr = mkword!(self.rg(Reg::I).get(), vec_byte);
                                        let lo = yield_from!(self.memory_read(vec_addr));
                                        let hi = yield_from!(self.memory_read(vec_addr.wrapping_add(1)));
                                        pc = mkword!(hi, lo);
                                        continue 'fetch;
                                    },
                                }
                            } else {
                                // Normal instruction fetch
                                yield_from!(self.opcode_read(pc))
                            }
                        },
                        TokenType::Displacement | TokenType::Data => yield_from!(self.memory_read(pc))
                    };

                    pc = pc.wrapping_add(1);

                    match Pin::new(&mut decoder).resume(byte) {
                        CoroutineState::Yielded(result) => upnext = result.upnext,
                        CoroutineState::Complete(instruction) => break instruction
                    }
                };

                // Process instruction
                match instruction.opcode {

                    // 8-bit Load

                    Token::LD_RG_RG(dst @ (Reg::AtIX | Reg::AtIY), src) => {
                        yield_from!(self.mcycle_extend(5)); // Extend M3 to 5 t-cycles for index calculation
                        let addr = self.idx_addr(dst, instruction.displacement.unwrap());
                        yield_from!(self.memory_write(addr, self.rg(src).get()));
                    },
                    Token::LD_RG_RG(dst, src @ (Reg::AtIX | Reg::AtIY)) => {
                        yield_from!(self.mcycle_extend(5)); // Extend M3 to 5 t-cycles for index calculation
                        let addr = self.idx_addr(src, instruction.displacement.unwrap());
                        self.rg(dst).set(yield_from!(self.memory_read(addr)));
                    },
                    Token::LD_RG_RG(Reg::AtHL, src) => {
                        let addr = self.rp(RegPair::HL).get();
                        yield_from!(self.memory_write(addr, self.rg(src).get()));
                    },
                    Token::LD_RG_RG(dst, Reg::AtHL) => {
                        let addr = self.rp(RegPair::HL).get();
                        self.rg(dst).set(yield_from!(self.memory_read(addr)));
                    },
                    Token::LD_RG_RG(dst @ (Reg::I | Reg::R), Reg::A) => {
                        yield_from!(self.mcycle_extend(5)); // Extend M1 to 5 t-cycles
                        self.rg(dst).set(self.rg(Reg::A).get());
                    },
                    Token::LD_RG_RG(Reg::A, src @ (Reg::I | Reg::R)) => {
                        yield_from!(self.mcycle_extend(5)); // Extend M1 to 5 t-cycles
                        let value = self.rg(src).get();
                        self.rg(Reg::A).set(value);
                        let mut flags = (self.get_flags() & Flags::C) | (Flags::from(value) & Flags::XY);
                        flags.set_zs_flags_u8(value);
                        flags.set(Flags::P, self.iff2.get());
                        self.set_flags(flags);
                    },
                    Token::LD_RG_RG(dst, src) => {
                        self.rg(dst).set(self.rg(src).get());
                    },
                    Token::LD_RG_N(reg) => {
                        if matches!(reg, Reg::AtIX | Reg::AtIY) {
                            yield_from!(self.mcycle_extend(5)); // Extend M3 to 5 t-cycles for index calculation
                        }
                        yield_from!(self.write_register(reg, instruction.expect_byte_data(), instruction.displacement));
                    },
                    Token::LD_A_AtRP(rpair) => {
                        let addr = self.rp(rpair).get();
                        self.rg(Reg::A).set(yield_from!(self.memory_read(addr)));
                    },
                    Token::LD_AtRP_A(rpair) => {
                        let addr = self.rp(rpair).get();
                        yield_from!(self.memory_write(addr, self.rg(Reg::A).get()));
                    },
                    Token::LD_A_MM => {
                        let addr = instruction.expect_word_data();
                        self.rg(Reg::A).set(yield_from!(self.memory_read(addr)));
                    },
                    Token::LD_MM_A => {
                        let addr = instruction.expect_word_data();
                        yield_from!(self.memory_write(addr, self.rg(Reg::A).get()));
                    },

                    // 16-bit Load

                    Token::LD_RP_NN(rpair) => {
                        self.rp(rpair).set(instruction.expect_word_data());
                    },
                    Token::LD_RP_MM(rpair) => {
                        let addr = instruction.expect_word_data();
                        let lo = yield_from!(self.memory_read(addr));
                        let hi = yield_from!(self.memory_read(addr + 1));
                        self.rp(rpair).set(mkword!(hi, lo));
                    },
                    Token::LD_MM_RP(rpair) => {
                        let addr = instruction.expect_word_data();
                        let (hi, lo) = spword!(self.rp(rpair).get());
                        yield_from!(self.memory_write(addr, lo));
                        yield_from!(self.memory_write(addr + 1, hi));
                    },
                    Token::LD_SP_RP(rpair) => {
                        yield_from!(self.mcycle_extend(6)); // Extend M1 to 6 t-cycles
                        self.rp(RegPair::SP).set(self.rp(rpair).get());
                    },
                    Token::POP(rpair) => {
                        self.rp(rpair).set(yield_from!(self.stack_pop()));
                    },
                    Token::PUSH(rpair) => {
                        yield_from!(self.mcycle_extend(5)); // Extend M1 to 5 t-cycles
                        yield_from!(self.stack_push(self.rp(rpair).get()));
                    },

                    // Exchange

                    Token::EX_DE_HL => self.swap_hlde(),
                    Token::EX_AF => self.swap_acc(),
                    Token::EXX => self.swap_regfile(),
                    Token::EX_AtSP_RP(rpair) => {
                        let addr = self.rp(RegPair::SP).get();
                        let rd_lo = yield_from!(self.memory_read(addr));
                        let rd_hi = yield_from!(self.memory_read(addr + 1));
                        yield_from!(self.mcycle_extend(4)); // Extend MR to 4 t-cycles
                        let (wr_hi, wr_lo) = spword!(self.rp(rpair).get());
                        self.rp(rpair).set(mkword!(rd_hi, rd_lo));
                        yield_from!(self.memory_write(addr + 1, wr_hi));
                        yield_from!(self.memory_write(addr, wr_lo));
                        yield_from!(self.mcycle_extend(5)); // Extend MW to 5 t-cycles
                    },

                    // Block transfer, search group

                    Token::BLOP(op @ (BlockOp::LDI | BlockOp::LDD | BlockOp::LDIR | BlockOp::LDDR))  => {
                        let src = self.rp(RegPair::HL).get();
                        let dst = self.rp(RegPair::DE).get();
                        let ctr = self.rp(RegPair::BC).get().wrapping_sub(1);
                        let val = yield_from!(self.memory_read(src));
                        yield_from!(self.memory_write(dst, val));
                        yield_from!(self.mcycle_extend(5)); // Extend MW to 5 t-cycles
                        let increment = matches!(op, BlockOp::LDI | BlockOp::LDIR);
                        self.rp(RegPair::HL).update(|hl| if increment { hl.wrapping_add(1) } else { hl.wrapping_sub(1) });
                        self.rp(RegPair::DE).update(|de| if increment { de.wrapping_add(1) } else { de.wrapping_sub(1) });
                        self.rp(RegPair::BC).set(ctr);
                        let n = self.rg(Reg::A).get().wrapping_add(val);
                        let mut flags = self.get_flags() & Flags::C;
                        flags.set(Flags::P, ctr != 0);
                        flags.set(Flags::Y, n & (1 << 1) != 0);
                        flags.set(Flags::X, n & (1 << 3) != 0);
                        self.set_flags(flags);
                        if matches!(op, BlockOp::LDIR | BlockOp::LDDR) && flags.contains(Flags::P) { // repeat
                            yield_from!(self.mcycle_run(MCycle::IOP, 5));
                            pc = pc.wrapping_sub(2); // rewind PC 2 bytes back
                        }
                    },

                    Token::BLOP(op @ (BlockOp::CPI | BlockOp::CPD | BlockOp::CPIR | BlockOp::CPDR))  => {
                        let src = self.rp(RegPair::HL).get();
                        let ctr = self.rp(RegPair::BC).get().wrapping_sub(1);
                        let lhs = self.rg(Reg::A).get();
                        let rhs = yield_from!(self.memory_read(src));
                        yield_from!(self.mcycle_run(MCycle::IOP, 5));
                        let increment = matches!(op, BlockOp::CPI | BlockOp::CPIR);
                        self.rp(RegPair::HL).update(|hl| if increment { hl.wrapping_add(1) } else { hl.wrapping_sub(1) });
                        self.rp(RegPair::BC).set(ctr);
                        let mut n = lhs.wrapping_sub(rhs);
                        let mut flags = (self.get_flags() & Flags::C) | Flags::N;
                        flags.set_zs_flags_u8(n);
                        flags.set(Flags::H, (lhs << 4).overflowing_sub(rhs << 4).1);
                        if flags.contains(Flags::H) { n = n.wrapping_sub(1); }
                        flags.set(Flags::P, ctr != 0);
                        flags.set(Flags::Y, n & (1 << 1) != 0);
                        flags.set(Flags::X, n & (1 << 3) != 0);
                        self.set_flags(flags);
                        if matches!(op, BlockOp::CPIR | BlockOp::CPDR) && flags.contains(Flags::P) { // repeat
                            yield_from!(self.mcycle_run(MCycle::IOP, 5));
                            pc = pc.wrapping_sub(2); // rewind PC 2 bytes back
                        }
                    },

                    // 8-bit arithmetic and logic

                    Token::ALU(op, maybe_reg) => {
                        let lhs = self.rg(Reg::A).get();
                        let rhs = if let Some(reg) = maybe_reg {
                            if matches!(reg, Reg::AtIX | Reg::AtIY) {
                                yield_from!(self.mcycle_run(MCycle::IOP, 5)); // index calculation delay
                            }
                            yield_from!(self.read_register(reg, instruction.displacement))
                        } else {
                            instruction.expect_byte_data()
                        };
                        let mut flags = self.get_flags() & Flags::C;
                        let result = match op {
                            AluOp::ADD | AluOp::ADC => {
                                let (result, carry) = lhs.carrying_add(rhs, op == AluOp::ADC && flags.contains(Flags::C));
                                flags.set(Flags::C, carry);
                                flags.set(Flags::P, (!(lhs ^ rhs) & (lhs ^ result)) & 0x80 != 0);
                                flags.set(Flags::H, (lhs ^ rhs ^ result) & 0x10 != 0);
                                result
                            },
                            AluOp::CP | AluOp::SUB | AluOp::SBC => {
                                flags.insert(Flags::N);
                                let (result, carry) = lhs.borrowing_sub(rhs, op == AluOp::SBC && flags.contains(Flags::C));
                                flags.set(Flags::C, carry);
                                flags.set(Flags::P, ((lhs ^ rhs) & (lhs ^ result)) & 0x80 != 0);
                                flags.set(Flags::H, (lhs ^ rhs ^ result) & 0x10 != 0);
                                result
                            },
                            AluOp::AND | AluOp::XOR | AluOp::OR => {
                                let result = match op {
                                    AluOp::AND => lhs & rhs,
                                    AluOp::XOR => lhs ^ rhs,
                                    AluOp::OR => lhs | rhs,
                                    _ => unreachable!()
                                };
                                flags.set_parity_flag(result);
                                result
                            },
                        };
                        flags |= Flags::from(result) & Flags::XY;
                        flags.set_zs_flags_u8(result);
                        self.set_flags(flags);
                        if op != AluOp::CP {
                            self.rg(Reg::A).set(result);
                        }
                    },

                    Token::INC_RG(reg) | Token::DEC_RG(reg) => {
                        if matches!(reg, Reg::AtIX | Reg::AtIY) {
                            yield_from!(self.mcycle_run(MCycle::IOP, 5)); // Index calculation
                        }
                        let value = yield_from!(self.read_register(reg, instruction.displacement));
                        if matches!(reg, Reg::AtIX | Reg::AtIY | Reg::AtHL) {
                            yield_from!(self.mcycle_extend(4)); // Extend MR to 4 t-cycles
                        }
                        let mut flags = self.get_flags() & Flags::C;
                        let result = if let Token::INC_RG(..) = instruction.opcode {
                            flags.set(Flags::P, (value as i8).overflowing_add(1 as i8).1);
                            flags.set(Flags::H, (value << 4).overflowing_add(1 << 4).1);
                            value.wrapping_add(1)
                        } else {
                            flags.insert(Flags::N);
                            flags.set(Flags::P, (value as i8).overflowing_sub(1 as i8).1);
                            flags.set(Flags::H, (value << 4).overflowing_sub(1 << 4).1);
                            value.wrapping_sub(1)
                        };
                        flags |= Flags::from(result) & Flags::XY;
                        flags.set_zs_flags_u8(result);
                        self.set_flags(flags);
                        yield_from!(self.write_register(reg, result, instruction.displacement));
                    },

                    // General-Purpose Arithmetic and CPU Control

                    Token::DAA => {
                        let value = self.rg(Reg::A).get();
                        let mut flags = self.get_flags();
                        let mut correction: u8 = 0;
                        if value & 0x0f > 0x09 || flags.contains(Flags::H) { correction |= 0x06; }
                        if value & 0xf0 > 0x90 || flags.contains(Flags::C) { correction |= 0x60; }
                        let (result, carry) = if flags.contains(Flags::N) {
                            value.overflowing_sub(correction)
                        } else {
                            value.overflowing_add(correction)
                        };
                        flags.set(Flags::C, carry);
                        flags.set(Flags::H, if flags.contains(Flags::N) {
                            (value << 4).overflowing_sub(correction << 4).1
                        } else {
                            (value << 4).overflowing_add(correction << 4).1
                        });
                        flags |= Flags::from(result) & Flags::XY;
                        flags.set_zs_flags_u8(result);
                        flags.set_parity_flag(result);
                        self.set_flags(flags);
                        self.rg(Reg::A).set(result);
                    },
                    Token::CPL => {
                        let result = !self.rg(Reg::A).get();
                        self.rg(Reg::A).set(result);
                        self.set_flags(
                            (self.get_flags() & !Flags::XY) |
                            (Flags::from(result) & Flags::XY) |
                            Flags::H | Flags::N
                        );
                    },
                    Token::NEG => {
                        let value = self.rg(Reg::A).get();
                        let (result, carry) = (0 as u8).overflowing_sub(value);
                        let mut flags = Flags::N | (Flags::from(result) & Flags::XY);
                        flags.set(Flags::C, carry);
                        flags.set(Flags::P, (0 as i8).overflowing_sub(value as i8).1);
                        flags.set(Flags::H, (0 as u8).overflowing_sub(value << 4).1);
                        flags.set_zs_flags_u8(result);
                        self.set_flags(flags);
                        self.rg(Reg::A).set(result);
                    },
                    Token::CCF => {
                        self.set_flags(self.get_flags() ^ Flags::C);
                    },
                    Token::SCF => {
                        self.set_flags(self.get_flags() | Flags::C);
                    },
                    Token::NOP => {},
                    Token::HALT => {
                        self.halt.set(true);
                        pc = pc.wrapping_sub(1); // rewind PC 1 byte back
                    },
                    Token::DI => {
                        self.iff1.set(false);
                        self.iff2.set(false);
                    },
                    Token::EI => {
                        self.iff1.set(true);
                        self.iff2.set(true);
                    },
                    Token::IM(mode) => {
                        self.im.set(mode);
                    },

                    // 16-Bit Arithmetic

                    Token::ADD_RP_RP(dst, src) => {
                        yield_from!(self.mcycle_run(MCycle::IOP, 7)); // Last 2 M-cycles = 4+3 t-cycles
                        let lhs = self.rp(dst).get();
                        let rhs = self.rp(src).get();
                        let (result, carry) = lhs.overflowing_add(rhs);
                        let mut flags = self.get_flags() & !Flags::N;
                        flags.set(Flags::C, carry);
                        flags.set(Flags::H, (lhs << 4).overflowing_add(rhs << 4).1);
                        self.rp(dst).set(result);
                        self.set_flags(flags);
                    },
                    Token::ADC_HL_RP(rpair) => {
                        yield_from!(self.mcycle_run(MCycle::IOP, 7)); // Last 2 M-cycles = 4+3 t-cycles
                        let lhs = self.rp(RegPair::HL).get();
                        let rhs = self.rp(rpair).get();
                        let mut flags = self.get_flags();
                        let (result, carry) = lhs.carrying_add(rhs, flags.contains(Flags::C));
                        flags = Flags::NONE;
                        flags.set_zs_flags_u16(result);
                        flags.set(Flags::C, carry);
                        flags.set(Flags::P, (!(lhs ^ rhs) & (lhs ^ result)) & 0x8000 != 0);
                        flags.set(Flags::H, (lhs ^ rhs ^ result) & 0x1000 != 0);
                        self.rp(RegPair::HL).set(result);
                        self.set_flags(flags);
                    },
                    Token::SBC_HL_RP(rpair) => {
                        yield_from!(self.mcycle_run(MCycle::IOP, 7)); // Last 2 M-cycles = 4+3 t-cycles
                        let lhs = self.rp(RegPair::HL).get();
                        let rhs = self.rp(rpair).get();
                        let mut flags = self.get_flags();
                        let (result, carry) = lhs.borrowing_sub(rhs, flags.contains(Flags::C));
                        flags = Flags::NONE;
                        flags.set_zs_flags_u16(result);
                        flags.set(Flags::C, carry);
                        flags.set(Flags::P, ((lhs ^ rhs) & (lhs ^ result)) & 0x8000 != 0);
                        flags.set(Flags::H, (lhs ^ rhs ^ result) & 0x1000 != 0);
                        self.rp(RegPair::HL).set(result);
                        self.set_flags(flags);
                    },
                    Token::INC_RP(rpair) => {
                        yield_from!(self.mcycle_extend(6)); // Extend M1 to 6 t-cycles
                        self.rp(rpair).update(|rp| rp.wrapping_add(1));
                    },
                    Token::DEC_RP(rpair) => {
                        yield_from!(self.mcycle_extend(6)); // Extend M1 to 6 t-cycles
                        self.rp(rpair).update(|rp| rp.wrapping_sub(1));
                    },

                    // Rotate and Shift

                    Token::SHOP(op, reg, maybe_dst) => {
                        if matches!(reg, Reg::AtIX | Reg::AtIY) {
                            yield_from!(self.mcycle_extend(5)); // Extend M1 to 5 t-cycles
                        }
                        let val = yield_from!(self.read_register(reg, instruction.displacement));
                        if matches!(reg, Reg::AtHL | Reg::AtIX | Reg::AtIY) {
                            yield_from!(self.mcycle_extend(4)); // Extend MR to 4 t-cycles
                        }

                        let mut flags = self.get_flags() & !(Flags::H | Flags::N);

                        let result = match op {
                            ShiftOp::RLC => {
                                let val = val.rotate_left(1);
                                flags.set(Flags::C, val & 0x1 != 0);
                                val
                            },
                            ShiftOp::RRC => {
                                let val = val.rotate_right(1);
                                flags.set(Flags::C, val & 0x80 != 0);
                                val
                            },
                            ShiftOp::RL => {
                                let mut val = val.rotate_left(1);
                                let carry = val & 0x1 != 0; val &= !0x1;
                                if flags.contains(Flags::C) { val |= 0x1; }
                                flags.set(Flags::C, carry);
                                val
                            },
                            ShiftOp::RR => {
                                let mut val = val.rotate_right(1);
                                let carry = val & 0x80 != 0; val &= !0x80;
                                if flags.contains(Flags::C) { val |= 0x80; }
                                flags.set(Flags::C, carry);
                                val
                            },
                            ShiftOp::SLA => {
                                let mut val = val.rotate_left(1);
                                let carry = val & 0x1 != 0; val &= !0x1;
                                flags.set(Flags::C, carry);
                                val
                            },
                            ShiftOp::SRA => {
                                let mut val = val.rotate_right(1);
                                let carry = val & 0x80 != 0; val &= !0x80;
                                val |= (val | 0x40) << 1;
                                flags.set(Flags::C, carry);
                                val
                            },
                            ShiftOp::SLL => {
                                let mut val = val.rotate_left(1);
                                let carry = val & 0x1 != 0; val |= 0x1;
                                flags.set(Flags::C, carry);
                                val
                            },
                            ShiftOp::SRL => {
                                let mut val = val.rotate_right(1);
                                let carry = val & 0x80 != 0; val &= !0x80;
                                flags.set(Flags::C, carry);
                                val
                            },
                            ShiftOp::RLCA => {
                                let val = val.rotate_left(1);
                                flags.set(Flags::C, val & 0x1 != 0);
                                val
                            },
                            ShiftOp::RRCA => {
                                let val = val.rotate_right(1);
                                flags.set(Flags::C, val & 0x80 != 0);
                                val
                            },
                            ShiftOp::RLA => {
                                let mut val = val.rotate_left(1);
                                let carry = val & 0x1 != 0; val &= !0x1;
                                if flags.contains(Flags::C) { val |= 0x1; }
                                flags.set(Flags::C, carry);
                                val
                            },
                            ShiftOp::RRA => {
                                let mut val = val.rotate_right(1);
                                let carry = val & 0x80 != 0; val &= !0x80;
                                if flags.contains(Flags::C) { val |= 0x80; }
                                flags.set(Flags::C, carry);
                                val
                            },
                            ShiftOp::RLD => {
                                yield_from!(self.mcycle_extend(7)); // Extend MR event more, to 7 t-cycles
                                let acc = self.rg(Reg::A).get();
                                self.rg(Reg::A).set((acc & 0xf0) | (val >> 4));
                                (val << 4) | (acc & 0xf)
                            },
                            ShiftOp::RRD => {
                                yield_from!(self.mcycle_extend(7)); // Extend MR event more, to 7 t-cycles
                                let acc = self.rg(Reg::A).get();
                                self.rg(Reg::A).set((acc & 0xf0) | val & 0xf);
                                (val >> 4) | (acc << 4)
                            },
                        };

                        match op {
                            ShiftOp::RLCA | ShiftOp::RRCA | ShiftOp::RLA | ShiftOp::RRA => (),
                            _ => { // Set Z,S,P flags for all ops except above
                                flags.set_zs_flags_u8(result);
                                flags.set_parity_flag(result);
                            }
                        }

                        yield_from!(self.write_register(reg, result, instruction.displacement));

                        // Covers undocumented CCCB/FDCB opcodes which additionally write result
                        // to some register. E.g. RLC (IX+n),B
                        if let Some(dst) = maybe_dst {
                            self.rg(dst).set(result);
                        }

                        self.set_flags(flags);
                    },

                    // Bit Set, Reset and Test

                    Token::BIT(bit, reg) => {
                        if matches!(reg, Reg::AtIX | Reg::AtIY) {
                            yield_from!(self.mcycle_extend(5)); // Extend M1 to 5 t-cycles
                        }
                        let val = yield_from!(self.read_register(reg, instruction.displacement));
                        if matches!(reg, Reg::AtHL | Reg::AtIX | Reg::AtIY) {
                            yield_from!(self.mcycle_extend(4)); // Extend MR to 4 t-cycles
                        }
                        let mut flags = self.get_flags() | Flags::H & !Flags::N;
                        let zero = (val >> bit) & 0x1 == 0;
                        flags.set(Flags::Z, zero);
                        flags.set(Flags::P, zero);
                        self.set_flags(flags);
                    },
                    Token::SET(bit, reg, maybe_dst) | Token::RES(bit, reg, maybe_dst) => {
                        if matches!(reg, Reg::AtIX | Reg::AtIY) {
                            yield_from!(self.mcycle_extend(5)); // Extend M1 to 5 t-cycles
                        }
                        let val = yield_from!(self.read_register(reg, instruction.displacement));
                        if matches!(reg, Reg::AtHL | Reg::AtIX | Reg::AtIY) {
                            yield_from!(self.mcycle_extend(4)); // Extend MR to 4 t-cycles
                        }

                        let result = if let Token::SET(..) = instruction.opcode {
                            val | (0x1 << bit)
                        } else {
                            val & !(0x1 << bit)
                        };

                        yield_from!(self.write_register(reg, result, instruction.displacement));

                        // Covers undocumented CCCB/FDCB opcodes which additionally write result
                        // to some register. E.g. RLC (IX+n),B
                        if let Some(dst) = maybe_dst {
                            self.rg(dst).set(result);
                        }
                    },

                    // Jump, Call and Return

                    Token::JP(cond) => {
                        if self.get_flags().satisfy(cond) {
                            pc = instruction.expect_word_data();
                        }
                    },
                    Token::JP_RP(rpair) => {
                        pc = self.rp(rpair).get();
                    },
                    Token::JR(cond) => {
                        if self.get_flags().satisfy(cond) {
                            yield_from!(self.mcycle_run(MCycle::IOP, 5));
                            let offset = instruction.displacement.unwrap();
                            pc = pc.wrapping_add_signed(offset as i16);
                        }
                    },
                    Token::DJNZ => {
                        // DJNZ is a bit weird, seems like it updates B register during first M1 (usually 4 t-cycles)
                        // and docs says it takes (5,3,5) if condition is met and (5,3) if not.
                        // For simplicity we'll append this extra t-cycle to MR (displacement read) for now,
                        // but likely we'll need to reconsider as it affects instruction timing:
                        // (OCF:4, MR:3+1, optional IOP: 5) instead of:
                        // (OCF:5, MR:3, optional IOP: 5) as documentation suggests.
                        yield_from!(self.mcycle_extend(4)); // Extend MR to 4 t-cycles
                        self.rg(Reg::B).update(|b| b.wrapping_sub(1));
                        if self.rg(Reg::B).get() != 0 {
                            yield_from!(self.mcycle_run(MCycle::IOP, 5)); // M3 = 5 T-cycles
                            let offset = instruction.displacement.unwrap();
                            pc = pc.wrapping_add_signed(offset as i16);
                        }
                    },
                    Token::CALL(cond) => {
                        if self.get_flags().satisfy(cond) {
                            yield_from!(self.mcycle_extend(4)); // Extend M3 to 4 t-cycles
                            yield_from!(self.stack_push(pc));
                            pc = instruction.expect_word_data();
                        }
                    },
                    Token::RET(Condition::None) => {
                        pc = yield_from!(self.stack_pop());
                    },
                    Token::RET(cond) => {
                        yield_from!(self.mcycle_extend(5)); // Extend M1 to 5 t-cycles
                        if self.get_flags().satisfy(cond) {
                            pc = yield_from!(self.stack_pop());
                        }
                    },
                    Token::RETN | Token::RETI => {
                        // NOTE: According to the official Z80 documentation,
                        // RETI should behave like RET (not copying IFF2 to IFF1).
                        // But in practice it copies it the same way as RETN.
                        self.iff1.set(self.iff2.get());
                        pc = yield_from!(self.stack_pop());
                    },
                    Token::RST(addr) => {
                        yield_from!(self.mcycle_extend(5)); // Extend M1 to 5 t-cycles
                        yield_from!(self.stack_push(pc));
                        pc = addr as u16;
                    },

                    // IO group

                    Token::IN_A_N => {
                        let addr = mkword!(self.rg(Reg::A).get(), instruction.expect_byte_data());
                        self.rg(Reg::A).set(yield_from!(self.io_read(addr)));
                    },
                    Token::OUT_N_A => {
                        let addr = mkword!(self.rg(Reg::A).get(), instruction.expect_byte_data());
                        yield_from!(self.io_write(addr, self.rg(Reg::A).get()));
                    },
                    Token::IN_RG_AtBC(reg) => {
                        let addr = self.rp(RegPair::BC).get();
                        self.rg(reg).set(yield_from!(self.io_read(addr)));
                    },
                    Token::OUT_AtBC_RG(reg) => {
                        let addr = self.rp(RegPair::BC).get();
                        yield_from!(self.io_write(addr, self.rg(reg).get()));
                    },
                    Token::IN_AtBC => {
                        let addr = self.rp(RegPair::BC).get();
                        yield_from!(self.io_read(addr));
                    },
                    Token::OUT_AtBC_0 => {
                        let addr = self.rp(RegPair::BC).get();
                        yield_from!(self.io_write(addr, 0));
                    },
                    Token::BLOP(op @ (BlockOp::INI | BlockOp::IND | BlockOp::INIR | BlockOp::INDR))  => {
                        let src = self.rp(RegPair::BC).get();
                        let dst = self.rp(RegPair::HL).get();
                        let ctr = self.rg(Reg::B).get().wrapping_sub(1);
                        yield_from!(self.mcycle_extend(5)); // Extend M1 to 5 t-cycles
                        let val = yield_from!(self.io_read(src));
                        yield_from!(self.memory_write(dst, val));
                        yield_from!(self.mcycle_extend(4)); // Extend MW to 4 t-cycles
                        let increment = matches!(op, BlockOp::INI | BlockOp::INIR);
                        self.rp(RegPair::HL).update(|hl| if increment { hl.wrapping_add(1) } else { hl.wrapping_sub(1) });
                        self.rg(Reg::B).set(ctr);
                        let mut flags = (self.get_flags() & Flags::C) | Flags::N;
                        flags.set_zs_flags_u8(ctr);
                        self.set_flags(flags);
                        if matches!(op, BlockOp::INIR | BlockOp::INDR) && !flags.contains(Flags::Z) { // repeat
                            yield_from!(self.mcycle_run(MCycle::IOP, 5));
                            pc = pc.wrapping_sub(2); // rewind PC 2 bytes back
                        }
                    },
                    Token::BLOP(op @ (BlockOp::OUTI | BlockOp::OUTD | BlockOp::OTIR | BlockOp::OTDR)) => {
                        let src = self.rp(RegPair::HL).get();
                        let dst = self.rp(RegPair::BC).get();
                        let ctr = self.rg(Reg::B).get().wrapping_sub(1);
                        yield_from!(self.mcycle_extend(5)); // Extend M1 to 5 t-cycles
                        let val = yield_from!(self.memory_read(src));
                        yield_from!(self.io_write(dst, val));
                        yield_from!(self.mcycle_extend(4)); // Extend PW to 4 t-cycles
                        let increment = matches!(op, BlockOp::OUTI | BlockOp::OTIR);
                        self.rp(RegPair::HL).update(|hl| if increment { hl.wrapping_add(1) } else { hl.wrapping_sub(1) });
                        self.rg(Reg::B).set(ctr);
                        let mut flags = (self.get_flags() & Flags::C) | Flags::N;
                        flags.set_zs_flags_u8(ctr);
                        self.set_flags(flags);
                        if matches!(op, BlockOp::OTIR | BlockOp::OTDR) && !flags.contains(Flags::Z) { // repeat
                            yield_from!(self.mcycle_run(MCycle::IOP, 5));
                            pc = pc.wrapping_sub(2); // rewind PC 2 bytes back
                        }
                    },

                    // Non-opcode is not expected

                    Token::Prefix(..) | Token::Displacement(..) | Token::Data(..) => unreachable!()

                }

            }

        })

    }

}

impl SoftZ80 {

    /// Returns half T-cycles to perform a complete M-cycle
    fn mcycle_run<'a>(&'a self, mcycle: MCycle, total_tcycles: u64) -> impl Task<()> + 'a {
        #[coroutine] move || {
            yield_from!(self.mcycle_begin(mcycle));
            yield_from!(self.mcycle_extend(total_tcycles));
        }
    }

    /// Sets a M-cycle begin checkpoint to be later used with `mcycle_extend`
    fn mcycle_begin<'a>(&'a self, mcycle: MCycle) -> impl Task<()> + 'a {
        #[coroutine] move || {
            yield_wait!(self.bus.clock.to_rising(1)); // wait for next rising edge to start M-cycle
            self.bus.log(format!("{:?}", mcycle));
            self.mcycle_start.set(self.bus.clock.get());
        }
    }

    /// Returns half T-cycles to pad the current M-cycle to exactly `total_tcycles` T-cycles.
    fn mcycle_extend<'a>(&'a self, total_tcycles: u64) -> impl Task<()> + 'a {
        #[coroutine] move || {
            let target_htcycle = self.mcycle_start.get() + total_tcycles * 2;
            let current_htcycle = self.bus.clock.get();
            if target_htcycle > current_htcycle {
                yield_wait!(target_htcycle - current_htcycle);
            }
        }
    }

}

impl SoftZ80 {

    // Create new CPU instance
    pub fn new(id: Identifier, bus: &Rc<BusState>, breakpoints: &Rc<BreakpointManager>) -> Self {
        Self {
            id,
            bus: Rc::clone(bus),
            breakpoints: Rc::clone(breakpoints),
            ..Default::default()
        }
    }

    /// Get reference to register value
    pub fn rg(&self, reg: Reg) -> &Cell<u8> {
        match reg {
            Reg::B   => &self.bc.bytes().hi,
            Reg::C   => &self.bc.bytes().lo,
            Reg::D   => &self.de.bytes().hi,
            Reg::E   => &self.de.bytes().lo,
            Reg::H   => &self.hl.bytes().hi,
            Reg::L   => &self.hl.bytes().lo,
            Reg::A   => &self.af.bytes().hi,
            Reg::F   => &self.af.bytes().lo,
            Reg::I   => &self.ir.bytes().hi,
            Reg::R   => &self.ir.bytes().lo,
            Reg::IXH => &self.ix.bytes().hi,
            Reg::IXL => &self.ix.bytes().lo,
            Reg::IYH => &self.iy.bytes().hi,
            Reg::IYL => &self.iy.bytes().lo,
            _ => unreachable!()
        }
    }

    /// Get reference to regpair value
    pub fn rp(&self, rpair: RegPair) -> &Cell<u16> {
        match rpair {
            RegPair::BC => &self.bc.value(),
            RegPair::DE => &self.de.value(),
            RegPair::HL => &self.hl.value(),
            RegPair::AF => &self.af.value(),
            RegPair::SP => &self.sp.value(),
            RegPair::PC => &self.pc.value(),
            RegPair::IR => &self.ir.value(),
            RegPair::IX => &self.ix.value(),
            RegPair::IY => &self.iy.value(),
            _ => unreachable!()
        }
    }

    /// Get CPU flags
    pub fn get_flags(&self) -> Flags {
        Flags::from(self.rg(Reg::F).get())
    }

    /// Set CPU flags
    pub fn set_flags(&self, flags: Flags) {
        self.rg(Reg::F).set(flags.bits())
    }

    /// Swap primary and alternative accumulator (AF)
    fn swap_acc(&self) {
        self.af.value().swap(&self.alt_af.value());
    }

    /// Swap primary and alternative BC,DE and HL
    fn swap_regfile(&self) {
        self.bc.value().swap(&self.alt_bc.value());
        self.de.value().swap(&self.alt_de.value());
        self.hl.value().swap(&self.alt_hl.value());
    }

    /// Swap HL and DE
    fn swap_hlde(&self) {
        self.hl.value().swap(&self.de.value());
    }

    /// Calculate absolute address for IX+d or IY+d offsets
    fn idx_addr(&self, reg: Reg, displacement: i8) -> u16 {
        let rpair = match reg {
            Reg::AtIX => RegPair::IX,
            Reg::AtIY => RegPair::IY,
            _ => unreachable!()
        };
        let addr = self.rp(rpair).get() as i32 + displacement as i32;
        return addr as u16;
    }

    /// Probe INT & NMI bus lines and sets corresponding CPU flags
    fn probe_interrupts(&self) {
        if self.bus.nmi.probe().unwrap_or(false) {
            self.nmi.set(true);
        }
        if self.bus.int.probe().unwrap_or(false) {
            self.int.set(true);
        }
    }

    /// Drive control lines low
    fn deassert_control_lines(&self) {
        self.bus.mreq.drive(self, false);
        self.bus.iorq.drive(self, false);
        self.bus.rd.drive(self, false);
        self.bus.wr.drive(self, false);
        self.bus.rfsh.drive(self, false);
    }

    /// Probe WAIT signal and wait while it's set
    fn process_wait<'a>(&'a self) -> impl Task<()> + 'a {
        #[coroutine] move || {
            while self.bus.wait.probe().unwrap_or(false) {
                yield_wait!(self.bus.clock.to_falling(1)); // wait 1 t-cycle
            }
        }
    }

    /// Probe BUSRQ signal and set address, data and ctrl outputs
    /// to high impedance state while it's set
    fn process_busrq<'a>(&'a self) -> impl Task<()> + 'a {
        #[coroutine] move || {
            yield_wait!(self.bus.clock.to_rising(1));
            self.bus.busak.drive(self, true);
            self.bus.rfsh.drive(self, false); // RFSH is deasserted during BUSAK
            // Set address, data and control lines to high impedance state (floating)
            self.bus.data.release(self);
            self.bus.addr.release(self);
            self.bus.mreq.release(self);
            self.bus.iorq.release(self);
            self.bus.rd.release(self);
            self.bus.wr.release(self);
            while self.bus.busrq.probe().unwrap_or(false) {
                yield_wait!(self.bus.clock.to_rising(1)); // wait 1 t-cycle
            }
            yield_wait!(self.bus.clock.to_falling(1));
            self.bus.busak.drive(self, false);
        }
    }

    /// Interrupt response m-cycle. Takes 6 t-cycles.
    /// Similar to M1, but with 2 additional wait cycles
    /// and IORQ instead of MREQ & RD.
    fn interrupt_response<'a>(&'a self, addr: u16) -> impl Task<u8> + 'a {
        #[coroutine] move || {
            yield_from!(self.mcycle_begin(MCycle::IR));
            self.bus.data.release(self);
            self.bus.addr.drive(self, addr);
            self.deassert_control_lines();
            self.bus.m1.drive(self, true);
            yield_wait!(self.bus.clock.to_falling(3)); // TW1 falling
            self.bus.iorq.drive(self, true);
            yield_wait!(self.bus.clock.to_falling(1)); // TW2 falling
            yield_from!(self.process_wait());
            yield_wait!(self.bus.clock.to_rising(1)); // T3 rising
            let byte = self.bus.data.expect();
            // Increment R (lower 7 bits)
            let r = self.rg(Reg::R).get();
            self.rg(Reg::R).set(((r + 1) & 0x7f) | (r & 0x80));
            self.bus.addr.drive(self, self.rp(RegPair::IR).get());
            self.bus.m1.drive(self, false);
            self.bus.iorq.drive(self, false);
            self.bus.rfsh.drive(self, true);
            yield_wait!(self.bus.clock.to_falling(1)); // T3 falling
            self.bus.mreq.drive(self, true);
            yield_wait!(self.bus.clock.to_rising(1)); // T4 rising
            let busrq = self.bus.busrq.probe().unwrap_or(false);
            self.probe_interrupts();
            yield_wait!(self.bus.clock.to_falling(1)); // T4 falling
            self.bus.mreq.drive(self, false);
            if busrq { yield_from!(self.process_busrq()); }
            return byte;
        }
    }

    /// Instruction opcode fetch m-cycle
    /// (usually referred to as M1 or OCF). Takes 4 t-cycles.
    fn opcode_read<'a>(&'a self, addr: u16) -> impl Task<u8> + 'a {
        #[coroutine] move || {
            yield_from!(self.mcycle_begin(MCycle::OCF));
            self.bus.data.release(self);
            self.bus.addr.drive(self, addr);
            self.deassert_control_lines();
            self.bus.m1.drive(self, true);
            yield_wait!(self.bus.clock.to_falling(1)); // T1 falling
            self.bus.mreq.drive(self, true);
            self.bus.rd.drive(self, true);
            yield_wait!(self.bus.clock.to_falling(1)); // T2 falling
            yield_from!(self.process_wait());
            yield_wait!(self.bus.clock.to_rising(1)); // T3 rising
            let byte = self.bus.data.expect();
            // Increment R (lower 7 bits)
            let r = self.rg(Reg::R).get();
            self.rg(Reg::R).set(((r + 1) & 0x7f) | (r & 0x80));
            self.bus.addr.drive(self, self.rp(RegPair::IR).get());
            self.bus.m1.drive(self, false);
            self.bus.mreq.drive(self, false);
            self.bus.rd.drive(self, false);
            self.bus.rfsh.drive(self, true);
            yield_wait!(self.bus.clock.to_falling(1)); // T3 falling
            self.bus.mreq.drive(self, true);
            yield_wait!(self.bus.clock.to_rising(1)); // T4 rising
            let busrq = self.bus.busrq.probe().unwrap_or(false);
            self.probe_interrupts();
            yield_wait!(self.bus.clock.to_falling(1)); // T4 falling
            self.bus.mreq.drive(self, false);
            if busrq { yield_from!(self.process_busrq()); }
            return byte;
        }
    }

    /// Memory read m-cycle. Takes 3 t-cycles.
    fn memory_read<'a>(&'a self, addr: u16) -> impl Task<u8> + 'a {
        #[coroutine] move || {
            yield_from!(self.mcycle_begin(MCycle::MR));
            self.bus.data.release(self);
            self.bus.addr.drive(self, addr);
            self.deassert_control_lines();
            yield_wait!(self.bus.clock.to_falling(1)); // T1 falling
            self.bus.mreq.drive(self, true);
            self.bus.rd.drive(self, true);
            yield_wait!(self.bus.clock.to_falling(1)); // T2 falling
            yield_from!(self.process_wait());
            yield_wait!(self.bus.clock.to_rising(1)); // T3 rising
            let busrq = self.bus.busrq.probe().unwrap_or(false);
            self.probe_interrupts();
            yield_wait!(self.bus.clock.to_falling(1)); // T3 falling
            let byte = self.bus.data.expect();
            self.deassert_control_lines();
            if busrq { yield_from!(self.process_busrq()); }
            return byte;
        }
    }

    /// Memory write m-cycle. Takes 3 t-cycles.
    fn memory_write<'a>(&'a self, addr: u16, val: u8) -> impl Task<()> + 'a {
        #[coroutine] move || {
            yield_from!(self.mcycle_begin(MCycle::MW));
            self.bus.data.release(self);
            self.bus.addr.drive(self, addr);
            self.deassert_control_lines();
            yield_wait!(self.bus.clock.to_falling(1)); // T1 falling
            self.bus.data.drive(self, val);
            self.bus.mreq.drive(self, true);
            yield_wait!(self.bus.clock.to_falling(1)); // T2 falling
            self.bus.wr.drive(self, true);
            yield_from!(self.process_wait());
            yield_wait!(self.bus.clock.to_rising(1)); // T3 rising
            let busrq = self.bus.busrq.probe().unwrap_or(false);
            self.probe_interrupts();
            yield_wait!(self.bus.clock.to_falling(1)); // T3 falling
            self.deassert_control_lines();
            if busrq { yield_from!(self.process_busrq()); }
        }
    }

    /// IO read m-cycle. Takes 3 t-cycles.
    fn io_read<'a>(&'a self, addr: u16) -> impl Task<u8> + 'a {
        #[coroutine] move || {
            yield_from!(self.mcycle_begin(MCycle::PR));
            self.bus.data.release(self);
            self.bus.addr.drive(self, addr);
            self.deassert_control_lines();
            yield_wait!(self.bus.clock.to_rising(1)); // T2 rising
            self.bus.iorq.drive(self, true);
            self.bus.rd.drive(self, true);
            yield_wait!(self.bus.clock.to_falling(2)); // TW falling
            yield_from!(self.process_wait());
            yield_wait!(self.bus.clock.to_rising(1)); // T3 rising
            let busrq = self.bus.busrq.probe().unwrap_or(false);
            self.probe_interrupts();
            yield_wait!(self.bus.clock.to_falling(1)); // T3 falling
            let byte = self.bus.data.expect();
            self.deassert_control_lines();
            if busrq { yield_from!(self.process_busrq()); }
            return byte;
        }
    }

    /// IO write m-cycle. Takes 3 t-cycles.
    fn io_write<'a>(&'a self, addr: u16, val: u8) -> impl Task<()> + 'a {
        #[coroutine] move || {
            yield_from!(self.mcycle_begin(MCycle::PW));
            self.bus.data.release(self);
            self.bus.addr.drive(self, addr);
            self.deassert_control_lines();
            yield_wait!(self.bus.clock.to_falling(1)); // T1 falling
            self.bus.data.drive(self, val);
            yield_wait!(self.bus.clock.to_rising(1)); // T2 rising
            self.bus.iorq.drive(self, true);
            self.bus.wr.drive(self, true);
            yield_wait!(self.bus.clock.to_falling(2)); // TW falling
            yield_from!(self.process_wait());
            yield_wait!(self.bus.clock.to_rising(1)); // T3 rising
            let busrq = self.bus.busrq.probe().unwrap_or(false);
            self.probe_interrupts();
            yield_wait!(self.bus.clock.to_falling(1)); // T3 falling
            self.deassert_control_lines();
            if busrq { yield_from!(self.process_busrq()); }
        }
    }

    fn read_register<'a>(&'a self, reg: Reg, displacement: Option<i8>) -> impl Task<u8> + 'a {
        #[coroutine] move || {
            match reg {
                Reg::AtHL => {
                    let addr = self.rp(RegPair::HL).get();
                    let val  = yield_from!(self.memory_read(addr));
                    val
                },
                Reg::AtIX | Reg::AtIY => {
                    let addr = self.idx_addr(reg, displacement.unwrap());
                    let val = yield_from!(self.memory_read(addr));
                    val
                },
                reg => self.rg(reg).get(),
            }
        }
    }

    fn write_register<'a>(&'a self, reg: Reg, value: u8, displacement: Option<i8>) -> impl Task<()> + 'a {
        #[coroutine] move || {
            match reg {
                Reg::AtHL => {
                    let addr = self.rp(RegPair::HL).get();
                    yield_from!(self.memory_write(addr, value));
                },
                Reg::AtIX | Reg::AtIY => {
                    let addr = self.idx_addr(reg, displacement.unwrap());
                    yield_from!(self.memory_write(addr, value));
                },
                reg => self.rg(reg).set(value),
            }
        }
    }

    fn stack_pop<'a>(&'a self) -> impl Task<u16> + 'a {
        #[coroutine] move || {
            let addr = self.rp(RegPair::SP).get();
            let lo = yield_from!(self.memory_read(addr));
            let hi = yield_from!(self.memory_read(addr.wrapping_add(1)));
            self.rp(RegPair::SP).set(addr.wrapping_add(2));
            return mkword!(hi, lo);
        }
    }

    fn stack_push<'a>(&'a self, value: u16) -> impl Task<()> + 'a {
        #[coroutine] move || {
            let addr = self.rp(RegPair::SP).get();
            let (hi, lo) = spword!(value);
            yield_from!(self.memory_write(addr.wrapping_sub(1), hi));
            yield_from!(self.memory_write(addr.wrapping_sub(2), lo));
            self.rp(RegPair::SP).set(addr.wrapping_sub(2));
        }
    }
}
