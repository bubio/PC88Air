use std::num::NonZeroU32;

use encoding_rs::SHIFT_JIS;
use pc88_machine::{DisassembledInstruction, Registers, RunError};

use crate::{CommandResult, Cpu, Key, KeyAction, Session, SessionError, SessionMode};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StepResult {
    pub executed: u32,
    pub registers: Registers,
    pub next: DisassembledInstruction,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextProgress {
    pub frames: u32,
    pub complete: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionUnit {
    Instructions,
    Frames,
}

impl ExecutionUnit {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Instructions => "instructions",
            Self::Frames => "frames",
        }
    }
}

impl Session {
    /// Steps the selected CPU and observes the next instruction without a bus cycle.
    pub fn execute_steps(
        &mut self,
        cpu: Cpu,
        count: NonZeroU32,
    ) -> Result<CommandResult<StepResult>, SessionError> {
        self.execute_steps_until(cpu, count, None)
    }

    pub fn execute_steps_until(
        &mut self,
        cpu: Cpu,
        count: NonZeroU32,
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Result<CommandResult<StepResult>, SessionError> {
        self.ensure_open()?;
        if cpu == Cpu::Sub && self.machine.sub_cpu().is_none() {
            return Err(SessionError::Guest(RunError::MissingSubCpu));
        }
        check_interrupt(interrupt, ExecutionUnit::Instructions, 0)?;
        self.prepare_execution()?;
        self.advance_generation()?;
        for completed in 0..count.get() {
            if completed != 0 {
                check_interrupt(interrupt, ExecutionUnit::Instructions, completed)?;
            }
            if let Some(at) = self.step_debuggable(cpu)? {
                return Err(SessionError::Watch {
                    unit: ExecutionUnit::Instructions,
                    completed: completed + 1,
                    at,
                });
            }
        }
        let step = self.observe_step(cpu)?;
        Ok(self.result(StepResult {
            executed: count.get(),
            ..step
        }))
    }

    /// The selected CPU's registers and next instruction, with nothing executed.
    ///
    /// # Errors
    ///
    /// Reports a missing sub CPU.
    pub fn observe_step(&self, cpu: Cpu) -> Result<StepResult, SessionError> {
        let missing = SessionError::Guest(RunError::MissingSubCpu);
        let registers = match cpu {
            Cpu::Main => self.machine.main_cpu().registers,
            Cpu::Sub => self.machine.sub_cpu().ok_or(missing)?.registers,
        };
        let next = self.machine.peek_instruction(cpu).ok_or(missing)?;
        Ok(StepResult {
            executed: 0,
            registers,
            next,
        })
    }

    /// Advances exactly the requested number of guest frames.
    pub fn execute_frames(
        &mut self,
        count: NonZeroU32,
    ) -> Result<CommandResult<u32>, SessionError> {
        self.execute_frames_until(count, None)
    }

    pub fn execute_frames_until(
        &mut self,
        count: NonZeroU32,
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Result<CommandResult<u32>, SessionError> {
        check_interrupt(interrupt, ExecutionUnit::Frames, 0)?;
        self.prepare_execution()?;
        self.run_frames_until(count.get(), 0, interrupt)?;
        Ok(self.result(count.get()))
    }

    /// Applies a key action and returns the number of guest frames it ran.
    pub fn execute_key(&mut self, action: KeyAction) -> Result<CommandResult<u32>, SessionError> {
        self.execute_key_until(action, None)
    }

    pub fn execute_key_until(
        &mut self,
        action: KeyAction,
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Result<CommandResult<u32>, SessionError> {
        self.ensure_open()?;
        let frames = match action {
            KeyAction::Down(key) => {
                self.set_guest_key(key, true)?;
                0
            }
            KeyAction::Up(key) => {
                self.set_guest_key(key, false)?;
                0
            }
            KeyAction::ReleaseAll => {
                self.advance_generation()?;
                self.machine.release_keys();
                0
            }
            KeyAction::Tap { key, frames } => {
                let total = frames
                    .get()
                    .checked_mul(2)
                    .ok_or(SessionError::Guest(RunError::Clock))?;
                check_interrupt(interrupt, ExecutionUnit::Frames, 0)?;
                self.prepare_execution()?;
                let owned = self.press_for_input(key)?;
                let held = self.run_frames_until(frames.get(), 0, interrupt);
                let release = self.release_input(owned);
                held?;
                release?;
                self.run_frames_until(frames.get(), frames.get(), interrupt)?;
                total
            }
        };
        Ok(self.result(frames))
    }

    /// Types Shift JIS characters using the guest key timing and the frame budget.
    pub fn execute_text(
        &mut self,
        text: &str,
        max_frames: NonZeroU32,
    ) -> Result<CommandResult<TextProgress>, SessionError> {
        self.execute_text_until(text, max_frames, None)
    }

    pub fn execute_text_until(
        &mut self,
        text: &str,
        max_frames: NonZeroU32,
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Result<CommandResult<TextProgress>, SessionError> {
        self.ensure_open()?;
        let codes = paste_codes(text);
        if !codes.is_empty() {
            check_interrupt(interrupt, ExecutionUnit::Frames, 0)?;
            self.prepare_execution()?;
        }
        let mut frames = 0;
        for (index, code) in codes.iter().copied().enumerate() {
            let available = max_frames.get() - frames;
            let used = self.type_character(code, available, frames, interrupt)?;
            frames += used;
            if used < 12 || frames == max_frames.get() {
                let complete = used == 12 && index + 1 == codes.len();
                return Ok(self.result(TextProgress { frames, complete }));
            }
        }
        Ok(self.result(TextProgress {
            frames,
            complete: true,
        }))
    }

    fn type_character(
        &mut self,
        code: u16,
        budget: u32,
        prior: u32,
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Result<u32, SessionError> {
        let key = Key::new((code >> 4 & 15) as u8, (code & 7) as u8);
        let shift = Key::new(8, 6).filter(|_| code & 0x100 != 0);
        let kana = Key::new(8, 5).filter(|_| code & 0x1000 != 0);
        let mut owned = [None; 3];
        let used = budget.min(12);
        let progression = (|| {
            for tick in 0..used {
                check_interrupt(interrupt, ExecutionUnit::Frames, prior + tick)?;
                match tick {
                    0 => {
                        if let Some(shift) = shift {
                            owned[0] = self.press_for_input(shift)?;
                        }
                        if let Some(kana) = kana {
                            owned[1] = self.press_for_input(kana)?;
                        }
                    }
                    1 => {
                        if let Some(key) = key {
                            owned[2] = self.press_for_input(key)?;
                        }
                    }
                    10 => self.release_input(owned[2].take())?,
                    11 => {
                        self.release_input(owned[1].take())?;
                        self.release_input(owned[0].take())?;
                    }
                    _ => {}
                }
                self.run_frames(1)
                    .map_err(|error| offset(error, prior + tick))?;
            }
            Ok(used)
        })();
        let mut cleanup = Ok(());
        for key in owned.into_iter().flatten() {
            cleanup = self.release_input(Some(key)).and(cleanup);
        }
        progression.and(cleanup.map(|()| used))
    }

    fn press_for_input(&mut self, key: Key) -> Result<Option<Key>, SessionError> {
        if self.machine.key_pressed(key) {
            return Ok(None);
        }
        self.set_guest_key(key, true)?;
        Ok(Some(key))
    }

    fn release_input(&mut self, key: Option<Key>) -> Result<(), SessionError> {
        if let Some(key) = key {
            self.machine.set_key(key, false);
            self.advance_generation()?;
        }
        Ok(())
    }

    fn prepare_execution(&mut self) -> Result<(), SessionError> {
        self.ensure_open()?;
        if self.mode == SessionMode::Running {
            self.set_running(false)?;
        }
        Ok(())
    }

    fn run_frames(&mut self, frames: u32) -> Result<(), SessionError> {
        self.advance_generation()?;
        self.run_debuggable(frames)
    }

    fn run_frames_until(
        &mut self,
        count: u32,
        prior: u32,
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Result<(), SessionError> {
        if interrupt.is_none() {
            return self.run_frames(count).map_err(|error| offset(error, prior));
        }
        for completed in 0..count {
            check_interrupt(interrupt, ExecutionUnit::Frames, prior + completed)?;
            self.run_frames(1)
                .map_err(|error| offset(error, prior + completed))?;
        }
        Ok(())
    }
}

/// Counts a watch stop from the start of the command instead of the run.
fn offset(error: SessionError, prior: u32) -> SessionError {
    match error {
        SessionError::Watch {
            unit,
            completed,
            at,
        } => SessionError::Watch {
            unit,
            completed: prior + completed,
            at,
        },
        other => other,
    }
}

fn check_interrupt(
    interrupt: Option<&dyn Fn() -> bool>,
    unit: ExecutionUnit,
    completed: u32,
) -> Result<(), SessionError> {
    if interrupt.is_some_and(|should_stop| should_stop()) {
        Err(SessionError::Interrupted { unit, completed })
    } else {
        Ok(())
    }
}

fn paste_codes(text: &str) -> Vec<u16> {
    let (encoded, _, invalid) = SHIFT_JIS.encode(text);
    if invalid {
        return Vec::new();
    }
    let mut codes = Vec::new();
    let mut bytes = encoded.iter().copied();
    while let Some(byte) = bytes.next() {
        let code = match byte {
            b'\n' => 0x17,
            b'\t' => 0xa0,
            b' '..=b'~' => ASCII[usize::from(byte - b' ')],
            0xa1..=0xdf => KANA[usize::from(byte - 0xa1)],
            0x81..=0x9f | 0xe0..=0xfc => {
                bytes.next();
                continue;
            }
            _ => continue,
        };
        codes.push(code);
    }
    codes
}

// Low byte encodes the matrix row and bit. High bits select Shift and Kana.
const ASCII: [u16; 95] = [
    0x096, 0x161, 0x162, 0x163, 0x164, 0x165, 0x166, 0x167, 0x170, 0x171, 0x172, 0x173, 0x074,
    0x057, 0x075, 0x076, 0x060, 0x061, 0x062, 0x063, 0x064, 0x065, 0x066, 0x067, 0x070, 0x071,
    0x072, 0x073, 0x174, 0x157, 0x175, 0x176, 0x020, 0x121, 0x122, 0x123, 0x124, 0x125, 0x126,
    0x127, 0x130, 0x131, 0x132, 0x133, 0x134, 0x135, 0x136, 0x137, 0x140, 0x141, 0x142, 0x143,
    0x144, 0x145, 0x146, 0x147, 0x150, 0x151, 0x152, 0x053, 0x054, 0x055, 0x056, 0x177, 0x120,
    0x021, 0x022, 0x023, 0x024, 0x025, 0x026, 0x027, 0x030, 0x031, 0x032, 0x033, 0x034, 0x035,
    0x036, 0x037, 0x040, 0x041, 0x042, 0x043, 0x044, 0x045, 0x046, 0x047, 0x050, 0x051, 0x052,
    0x153, 0x154, 0x155, 0x156,
];

const KANA: [u16; 63] = [
    0x1175, 0x1153, 0x1155, 0x1174, 0x1176, 0x1160, 0x1163, 0x1125, 0x1164, 0x1165, 0x1166, 0x1167,
    0x1170, 0x1171, 0x1152, 0x1054, 0x1063, 0x1025, 0x1064, 0x1065, 0x1066, 0x1044, 0x1027, 0x1030,
    0x1072, 0x1022, 0x1050, 0x1024, 0x1042, 0x1040, 0x1023, 0x1041, 0x1021, 0x1052, 0x1047, 0x1043,
    0x1045, 0x1031, 0x1061, 0x1074, 0x1033, 0x1026, 0x1046, 0x1062, 0x1056, 0x1057, 0x1032, 0x1036,
    0x1055, 0x1076, 0x1035, 0x1067, 0x1070, 0x1071, 0x1037, 0x1034, 0x1075, 0x1073, 0x1077, 0x1060,
    0x1051, 0x1020, 0x1053,
];
