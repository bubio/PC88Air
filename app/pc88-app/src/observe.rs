use crate::{CommandResult, Frame, Session, SessionSnapshot};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StatusObservation {
    pub snapshot: SessionSnapshot,
    pub main_pc: u16,
    pub main_t_states: u64,
    pub frame_ticks: u64,
}

impl Session {
    pub fn observe_status(&self) -> CommandResult<StatusObservation> {
        let cpu = self.machine.main_cpu();
        self.result(StatusObservation {
            snapshot: self.snapshot(),
            main_pc: cpu.registers.pc,
            main_t_states: cpu.t_states(),
            frame_ticks: self.machine.frame_ticks(),
        })
    }

    pub fn observe_text(&self) -> CommandResult<String> {
        self.result(self.machine.screen_text())
    }

    pub fn observe_screen(&self) -> CommandResult<Frame> {
        self.result(self.machine.observe_frame())
    }
}
