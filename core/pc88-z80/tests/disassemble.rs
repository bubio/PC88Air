use pc88_z80::disassemble::disassemble;

/// Eight opcodes per row. Lowercase marks an operand: `b` a byte, `w` a word
/// and `e` the target of a relative jump. Prefixes are empty.
const BASE: [&str; 32] = [
    "NOP|LD BC,w|LD (BC),A|INC BC|INC B|DEC B|LD B,b|RLCA",
    "EX AF,AF'|ADD HL,BC|LD A,(BC)|DEC BC|INC C|DEC C|LD C,b|RRCA",
    "DJNZ e|LD DE,w|LD (DE),A|INC DE|INC D|DEC D|LD D,b|RLA",
    "JR e|ADD HL,DE|LD A,(DE)|DEC DE|INC E|DEC E|LD E,b|RRA",
    "JR NZ,e|LD HL,w|LD (w),HL|INC HL|INC H|DEC H|LD H,b|DAA",
    "JR Z,e|ADD HL,HL|LD HL,(w)|DEC HL|INC L|DEC L|LD L,b|CPL",
    "JR NC,e|LD SP,w|LD (w),A|INC SP|INC (HL)|DEC (HL)|LD (HL),b|SCF",
    "JR C,e|ADD HL,SP|LD A,(w)|DEC SP|INC A|DEC A|LD A,b|CCF",
    "LD B,B|LD B,C|LD B,D|LD B,E|LD B,H|LD B,L|LD B,(HL)|LD B,A",
    "LD C,B|LD C,C|LD C,D|LD C,E|LD C,H|LD C,L|LD C,(HL)|LD C,A",
    "LD D,B|LD D,C|LD D,D|LD D,E|LD D,H|LD D,L|LD D,(HL)|LD D,A",
    "LD E,B|LD E,C|LD E,D|LD E,E|LD E,H|LD E,L|LD E,(HL)|LD E,A",
    "LD H,B|LD H,C|LD H,D|LD H,E|LD H,H|LD H,L|LD H,(HL)|LD H,A",
    "LD L,B|LD L,C|LD L,D|LD L,E|LD L,H|LD L,L|LD L,(HL)|LD L,A",
    "LD (HL),B|LD (HL),C|LD (HL),D|LD (HL),E|LD (HL),H|LD (HL),L|HALT|LD (HL),A",
    "LD A,B|LD A,C|LD A,D|LD A,E|LD A,H|LD A,L|LD A,(HL)|LD A,A",
    "ADD A,B|ADD A,C|ADD A,D|ADD A,E|ADD A,H|ADD A,L|ADD A,(HL)|ADD A,A",
    "ADC A,B|ADC A,C|ADC A,D|ADC A,E|ADC A,H|ADC A,L|ADC A,(HL)|ADC A,A",
    "SUB B|SUB C|SUB D|SUB E|SUB H|SUB L|SUB (HL)|SUB A",
    "SBC A,B|SBC A,C|SBC A,D|SBC A,E|SBC A,H|SBC A,L|SBC A,(HL)|SBC A,A",
    "AND B|AND C|AND D|AND E|AND H|AND L|AND (HL)|AND A",
    "XOR B|XOR C|XOR D|XOR E|XOR H|XOR L|XOR (HL)|XOR A",
    "OR B|OR C|OR D|OR E|OR H|OR L|OR (HL)|OR A",
    "CP B|CP C|CP D|CP E|CP H|CP L|CP (HL)|CP A",
    "RET NZ|POP BC|JP NZ,w|JP w|CALL NZ,w|PUSH BC|ADD A,b|RST 00H",
    "RET Z|RET|JP Z,w||CALL Z,w|CALL w|ADC A,b|RST 08H",
    "RET NC|POP DE|JP NC,w|OUT (b),A|CALL NC,w|PUSH DE|SUB b|RST 10H",
    "RET C|EXX|JP C,w|IN A,(b)|CALL C,w||SBC A,b|RST 18H",
    "RET PO|POP HL|JP PO,w|EX (SP),HL|CALL PO,w|PUSH HL|AND b|RST 20H",
    "RET PE|JP (HL)|JP PE,w|EX DE,HL|CALL PE,w||XOR b|RST 28H",
    "RET P|POP AF|JP P,w|DI|CALL P,w|PUSH AF|OR b|RST 30H",
    "RET M|LD SP,HL|JP M,w|EI|CALL M,w||CP b|RST 38H",
];

/// ED 40h to 7Fh. Empty opcodes are undefined.
const ED_40: [&str; 8] = [
    "IN B,(C)|OUT (C),B|SBC HL,BC|LD (w),BC|NEG|RETN|IM 0|LD I,A",
    "IN C,(C)|OUT (C),C|ADC HL,BC|LD BC,(w)|NEG|RETI|IM 0|LD R,A",
    "IN D,(C)|OUT (C),D|SBC HL,DE|LD (w),DE|NEG|RETN|IM 1|LD A,I",
    "IN E,(C)|OUT (C),E|ADC HL,DE|LD DE,(w)|NEG|RETN|IM 2|LD A,R",
    "IN H,(C)|OUT (C),H|SBC HL,HL|LD (w),HL|NEG|RETN|IM 0|RRD",
    "IN L,(C)|OUT (C),L|ADC HL,HL|LD HL,(w)|NEG|RETN|IM 0|RLD",
    "IN (C)|OUT (C),0|SBC HL,SP|LD (w),SP|NEG|RETN|IM 1|",
    "IN A,(C)|OUT (C),A|ADC HL,SP|LD SP,(w)|NEG|RETN|IM 2|",
];

/// ED A0h to BFh.
const ED_A0: [&str; 4] = [
    "LDI|CPI|INI|OUTI||||",
    "LDD|CPD|IND|OUTD||||",
    "LDIR|CPIR|INIR|OTIR||||",
    "LDDR|CPDR|INDR|OTDR||||",
];

const REGISTERS: [&str; 8] = ["B", "C", "D", "E", "H", "L", "(HL)", "A"];

/// The bytes after an opcode, with a positive and a negative first byte.
const OPERANDS: [[u8; 4]; 2] = [[0x34, 0x12, 0x56, 0x78], [0xfe, 0x80, 0x9a, 0xbc]];

fn opcodes(rows: &'static [&'static str]) -> impl Iterator<Item = &'static str> {
    rows.iter().flat_map(|row| {
        let names: Vec<_> = row.split('|').collect();
        assert_eq!(names.len(), 8, "{row}");
        names
    })
}

fn decode_at(address: u16, code: &[u8]) -> (String, Vec<u8>) {
    let instruction = disassemble(address, |at| {
        let offset = usize::from(at.wrapping_sub(address));
        *code.get(offset).expect("reads only the instruction")
    });
    assert_eq!(instruction.address, address);
    (instruction.mnemonic, instruction.bytes)
}

/// Replaces the operand of `template` with the bytes in `operands`. Returns
/// the text and how many of them it uses. `start` is the address of the first.
fn fill(template: &str, operands: &[u8], start: u16) -> (String, usize) {
    if template.contains('w') {
        let word = u16::from_le_bytes([operands[0], operands[1]]);
        (template.replace('w', &format!("{word:04X}H")), 2)
    } else if template.contains('b') {
        (template.replace('b', &format!("{:02X}H", operands[0])), 1)
    } else if template.contains('e') {
        let offset = i16::from(operands[0].cast_signed());
        let target = start.wrapping_add(1).wrapping_add_signed(offset);
        (template.replace('e', &format!("{target:04X}H")), 1)
    } else {
        (template.into(), 0)
    }
}

fn displaced(index: &str, displacement: u8) -> String {
    match displacement {
        0x34 => format!("({index}+34H)"),
        0xfe => format!("({index}-02H)"),
        other => panic!("no text for {other:02x}"),
    }
}

/// Checks `prefix` and `opcode` followed by each of `OPERANDS`. The address
/// makes the operands wrap around the end of memory.
fn check(prefix: &[u8], opcode: u8, template: &str) {
    const ADDRESS: u16 = 0xfffe;
    for operands in OPERANDS {
        let mut code = [prefix, &[opcode]].concat();
        let length = code.len();
        code.extend(operands);
        let (text, used) = fill(template, &operands, ADDRESS.wrapping_add(length as u16));
        let expected = (text, code[..length + used].to_vec());
        assert_eq!(decode_at(ADDRESS, &code), expected, "{code:02x?}");
    }
}

#[test]
fn unprefixed_opcodes_match_the_table() {
    for (opcode, template) in (0..=u8::MAX).zip(opcodes(&BASE)) {
        if !template.is_empty() {
            check(&[], opcode, template);
        }
    }
}

#[test]
fn cb_opcodes_name_the_operation_bit_and_register() {
    const ROTATES: [&str; 8] = ["RLC", "RRC", "RL", "RR", "SLA", "SRA", "SLL", "SRL"];
    let names = ROTATES
        .map(|rotate| format!("{rotate} "))
        .into_iter()
        .chain(
            ["BIT", "RES", "SET"]
                .into_iter()
                .flat_map(|name| (0..8).map(move |bit| format!("{name} {bit},"))),
        );
    let names = names.flat_map(|name| REGISTERS.map(|register| (name.clone(), register)));
    for (opcode, (name, register)) in (0..=u8::MAX).zip(names) {
        check(&[0xcb], opcode, &format!("{name}{register}"));

        // The undocumented forms also copy the result to a register.
        let copy = if register == "(HL)" || name.starts_with("BIT") {
            String::new()
        } else {
            format!(",{register}")
        };
        for (prefix, index) in [(0xdd, "IX"), (0xfd, "IY")] {
            for displacement in [0x34, 0xfe] {
                let code = [prefix, 0xcb, displacement, opcode];
                let expected = format!("{name}{}{copy}", displaced(index, displacement));
                assert_eq!(decode_at(0x8000, &code), (expected, code.to_vec()));
            }
        }
    }
}

#[test]
fn ed_opcodes_match_the_table_and_others_are_data() {
    let undefined = |count| std::iter::repeat_n("", count);
    let names = undefined(0x40)
        .chain(opcodes(&ED_40))
        .chain(undefined(0x20))
        .chain(opcodes(&ED_A0))
        .chain(undefined(0x40));
    let mut count = 0;
    for (opcode, template) in (0..=u8::MAX).zip(names) {
        if template.is_empty() {
            check(&[0xed], opcode, &format!("DB EDH,{opcode:02X}H"));
        } else {
            check(&[0xed], opcode, template);
        }
        count += 1;
    }
    assert_eq!(count, 256);
}

/// `template` with HL replaced as an index prefix does, except for (HL).
fn indexed(template: &str, index: &str) -> String {
    if template == "EX DE,HL" {
        return template.into();
    }
    let template = template.replace("HL", index);
    let (name, operands) = template.split_once(' ').unwrap_or((&template, ""));
    let operands: Vec<_> = operands
        .split(',')
        .map(|operand| match operand {
            "H" | "L" => format!("{index}{operand}"),
            _ => operand.into(),
        })
        .collect();
    format!("{name} {}", operands.join(",")).trim_end().into()
}

#[test]
fn index_prefixes_replace_hl_or_add_a_displacement() {
    for (prefix, index) in [(0xdd, "IX"), (0xfd, "IY")] {
        for (opcode, template) in (0..=u8::MAX).zip(opcodes(&BASE)) {
            if template.is_empty() {
                continue;
            }
            // JP (HL) jumps to the register's value and reads no memory.
            if !template.contains("(HL)") || opcode == 0xe9 {
                check(&[prefix], opcode, &indexed(template, index));
                continue;
            }
            for displacement in [0x34, 0xfe] {
                let mut code = vec![prefix, opcode, displacement, 0x56];
                let template = template.replace("(HL)", &displaced(index, displacement));
                let (expected, used) = fill(&template, &code[3..], 0);
                code.truncate(3 + used);
                assert_eq!(decode_at(0x8000, &code), (expected, code));
            }
        }
    }
}

#[test]
fn the_last_index_prefix_counts_and_ed_ignores_it() {
    for (code, expected) in [
        (&[0xdd, 0xfd, 0x21, 0x34, 0x12][..], "LD IY,1234H"),
        (&[0xfd, 0xdd, 0xe5], "PUSH IX"),
        (&[0xdd, 0xed, 0xb0], "LDIR"),
    ] {
        assert_eq!(decode_at(0x8000, code), (expected.into(), code.to_vec()));
    }
}

#[test]
fn memory_full_of_index_prefixes_ends_after_one_round() {
    let instruction = disassemble(0x1234, |_| 0xdd);
    assert_eq!(instruction.mnemonic, "DB (index prefixes)");
    assert_eq!(instruction.bytes.len(), 0x10000);
}
