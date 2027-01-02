//! Side-effect-free Z80 instruction decoding for observations.

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisassembledInstruction {
    pub address: u16,
    pub bytes: Vec<u8>,
    pub mnemonic: String,
}

struct Reader<F> {
    next: u16,
    bytes: Vec<u8>,
    read: F,
}

impl<F: FnMut(u16) -> u8> Reader<F> {
    fn byte(&mut self) -> u8 {
        let value = (self.read)(self.next);
        self.next = self.next.wrapping_add(1);
        self.bytes.push(value);
        value
    }

    fn word(&mut self) -> u16 {
        u16::from_le_bytes([self.byte(), self.byte()])
    }

    fn relative(&mut self) -> u16 {
        let offset = self.byte().cast_signed();
        self.next.wrapping_add_signed(i16::from(offset))
    }
}

#[derive(Clone, Copy)]
enum Index {
    Ix,
    Iy,
}

impl Index {
    fn pair(self) -> &'static str {
        match self {
            Self::Ix => "IX",
            Self::Iy => "IY",
        }
    }

    fn indirect(self, displacement: u8) -> String {
        let offset = displacement.cast_signed();
        format!(
            "({}{}{:02X}H)",
            self.pair(),
            if offset < 0 { '-' } else { '+' },
            offset.unsigned_abs()
        )
    }
}

const R: [&str; 8] = ["B", "C", "D", "E", "H", "L", "(HL)", "A"];
const CC: [&str; 8] = ["NZ", "Z", "NC", "C", "PO", "PE", "P", "M"];
const ALU: [&str; 8] = [
    "ADD A,", "ADC A,", "SUB ", "SBC A,", "AND ", "XOR ", "OR ", "CP ",
];

/// Decodes one instruction from the selected CPU's address space.
pub fn disassemble(address: u16, read: impl FnMut(u16) -> u8) -> DisassembledInstruction {
    let mut reader = Reader {
        next: address,
        bytes: Vec::with_capacity(4),
        read,
    };
    let mut index = None;
    let mnemonic = loop {
        let opcode = reader.byte();
        match opcode {
            0xdd | 0xfd => {
                index = Some(if opcode == 0xdd { Index::Ix } else { Index::Iy });
                if reader.next == address {
                    break "DB (index prefixes)".into();
                }
            }
            0xcb => {
                let indirect = index.map(|index| index.indirect(reader.byte()));
                break cb(reader.byte(), indirect.as_deref());
            }
            0xed => {
                let opcode = reader.byte();
                break ed(&mut reader, opcode);
            }
            _ => break base(&mut reader, opcode, index),
        }
    };
    DisassembledInstruction {
        address,
        bytes: reader.bytes,
        mnemonic,
    }
}

fn base(reader: &mut Reader<impl FnMut(u16) -> u8>, op: u8, index: Option<Index>) -> String {
    let (x, y, z) = (
        usize::from(op >> 6),
        usize::from(op >> 3 & 7),
        usize::from(op & 7),
    );
    let pair = ["BC", "DE", index.map_or("HL", Index::pair), "SP"];
    let rp = pair[y >> 1];
    let stack = if y >= 6 { "AF" } else { rp };
    let odd = y & 1 != 0;
    if op == 0x76 {
        return "HALT".into();
    }
    let has_memory = match x {
        0 => (4..=6).contains(&z) && y == 6,
        1 => y == 6 || z == 6,
        2 => z == 6,
        _ => false,
    };
    let indirect = index
        .filter(|_| has_memory)
        .map(|index| index.indirect(reader.byte()));
    let reg = |r: usize| match (r, index, indirect.as_deref()) {
        (6, _, Some(d)) => d.to_owned(),
        (4 | 5, Some(index), None) => format!("{}{}", index.pair(), R[r]),
        _ => R[r].into(),
    };
    match (x, z) {
        (0, 0) => match y {
            0 => "NOP".into(),
            1 => "EX AF,AF'".into(),
            2 => format!("DJNZ {:04X}H", reader.relative()),
            3 => format!("JR {:04X}H", reader.relative()),
            _ => format!("JR {},{:04X}H", CC[y - 4], reader.relative()),
        },
        (0, 1) if odd => format!("ADD {},{rp}", pair[2]),
        (0, 1) => format!("LD {rp},{:04X}H", reader.word()),
        (0, 2) => {
            let address = if y < 4 {
                format!("({rp})")
            } else {
                format!("({:04X}H)", reader.word())
            };
            let data = if (4..=5).contains(&y) { pair[2] } else { "A" };
            if odd {
                format!("LD {data},{address}")
            } else {
                format!("LD {address},{data}")
            }
        }
        (0, 3) => format!("{} {rp}", if odd { "DEC" } else { "INC" }),
        (0, 4) => format!("INC {}", reg(y)),
        (0, 5) => format!("DEC {}", reg(y)),
        (0, 6) => format!("LD {},{:02X}H", reg(y), reader.byte()),
        (0, 7) => ["RLCA", "RRCA", "RLA", "RRA", "DAA", "CPL", "SCF", "CCF"][y].into(),
        (1, _) => format!("LD {},{}", reg(y), reg(z)),
        (2, _) => format!("{}{}", ALU[y], reg(z)),
        (3, 0) => format!("RET {}", CC[y]),
        (3, 1) if !odd => format!("POP {stack}"),
        (3, 1) => match y {
            1 => "RET".into(),
            3 => "EXX".into(),
            5 => format!("JP ({})", pair[2]),
            _ => format!("LD SP,{}", pair[2]),
        },
        (3, 2) => format!("JP {},{:04X}H", CC[y], reader.word()),
        (3, 3) => match y {
            0 => format!("JP {:04X}H", reader.word()),
            2 => format!("OUT ({:02X}H),A", reader.byte()),
            3 => format!("IN A,({:02X}H)", reader.byte()),
            4 => format!("EX (SP),{}", pair[2]),
            5 => "EX DE,HL".into(),
            6 => "DI".into(),
            7 => "EI".into(),
            _ => unreachable!(),
        },
        (3, 4) => format!("CALL {},{:04X}H", CC[y], reader.word()),
        (3, 5) if !odd => format!("PUSH {stack}"),
        (3, 5) => format!("CALL {:04X}H", reader.word()),
        (3, 6) => format!("{}{:02X}H", ALU[y], reader.byte()),
        (3, 7) => format!("RST {:02X}H", y * 8),
        _ => unreachable!(),
    }
}

fn cb(op: u8, indexed: Option<&str>) -> String {
    let x = op >> 6;
    let y = usize::from(op >> 3 & 7);
    let z = usize::from(op & 7);
    let operand = indexed.unwrap_or(R[z]);
    let mut mnemonic = match x {
        0 => format!(
            "{} {operand}",
            ["RLC", "RRC", "RL", "RR", "SLA", "SRA", "SLL", "SRL"][y]
        ),
        1 => format!("BIT {y},{operand}"),
        2 => format!("RES {y},{operand}"),
        _ => format!("SET {y},{operand}"),
    };
    if indexed.is_some() && x != 1 && z != 6 {
        mnemonic.push(',');
        mnemonic.push_str(R[z]);
    }
    mnemonic
}

fn ed(reader: &mut Reader<impl FnMut(u16) -> u8>, op: u8) -> String {
    let (x, y, z) = (op >> 6, usize::from(op >> 3 & 7), op & 7);
    let pair = ["BC", "DE", "HL", "SP"][y >> 1];
    let odd = y & 1 != 0;
    match (x, z) {
        (1, 0) if y == 6 => "IN (C)".into(),
        (1, 0) => format!("IN {},(C)", R[y]),
        (1, 1) => format!("OUT (C),{}", if y == 6 { "0" } else { R[y] }),
        (1, 2) => format!("{} HL,{pair}", if odd { "ADC" } else { "SBC" }),
        (1, 3) if odd => format!("LD {pair},({:04X}H)", reader.word()),
        (1, 3) => format!("LD ({:04X}H),{pair}", reader.word()),
        (1, 4) => "NEG".into(),
        (1, 5) if y == 1 => "RETI".into(),
        (1, 5) => "RETN".into(),
        (1, 6) => format!("IM {}", [0, 0, 1, 2, 0, 0, 1, 2][y]),
        (1, 7) if y < 6 => ["LD I,A", "LD R,A", "LD A,I", "LD A,R", "RRD", "RLD"][y].into(),
        (2, 0..=3) if y >= 4 => [
            ["LDI", "CPI", "INI", "OUTI"],
            ["LDD", "CPD", "IND", "OUTD"],
            ["LDIR", "CPIR", "INIR", "OTIR"],
            ["LDDR", "CPDR", "INDR", "OTDR"],
        ][y - 4][usize::from(z)]
        .into(),
        _ => format!("DB EDH,{op:02X}H"),
    }
}
