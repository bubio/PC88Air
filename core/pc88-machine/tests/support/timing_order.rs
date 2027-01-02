//! Reference observation points and the scheduler's same-tick ordering.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    CrtcVerticalSync,
    CrtcTextDmaEnd,
    VrtcInterruptRequest,
    DmaVerticalRetrace,
    DmaTextTransfer,
    DmaTerminalCount,
    MainPioWrite,
    SubPioRead,
    FdcDataReady,
    FdcTerminalCount,
    FdcResult,
    FdcInterruptRequest,
    MainInterruptSample,
}

#[derive(Debug)]
pub struct ReferenceOrder {
    pub events: &'static [Event],
    pub source: &'static str,
    pub observation: &'static str,
}

// The reference batches CPU work by instruction. These edges are observable
// ordering constraints, not a record of equal T-state timestamps.
pub const CORE_SOURCE_ORDER: &[ReferenceOrder] = &[
    ReferenceOrder {
        events: &[
            Event::CrtcVerticalSync,
            Event::VrtcInterruptRequest,
            Event::DmaVerticalRetrace,
            Event::DmaTextTransfer,
        ],
        source: "Sources/Bubilator88Core/Machine.swift:onVSYNC",
        observation: "TextDMAStealTests: retrace schedules 12,000/15,000 stolen T-states in V1S (4/8 MHz).",
    },
    ReferenceOrder {
        events: &[Event::CrtcTextDmaEnd, Event::DmaTerminalCount],
        source: "Sources/Bubilator88Core/Machine.swift:onTextDMAEnd",
        observation: "Read channel 2 terminal count after CRTC signals DMA end.",
    },
    ReferenceOrder {
        events: &[Event::DmaTextTransfer, Event::MainInterruptSample],
        source: "Sources/Bubilator88Core/Machine.swift:tick",
        observation: "Trace the retrace DMA callback before main IRQ acknowledge.",
    },
    ReferenceOrder {
        events: &[Event::MainPioWrite, Event::SubPioRead],
        source: "Sources/Bubilator88Core/Machine.swift:tick,driveSub",
        observation: "Both clocks: main OUT FD(0xA5), then sub IN FC returns 0xA5 in the same main-step slice.",
    },
    ReferenceOrder {
        events: &[
            Event::FdcDataReady,
            Event::FdcTerminalCount,
            Event::FdcResult,
            Event::FdcInterruptRequest,
        ],
        source: "Sources/Peripherals/UPD765A.swift:readStatus,terminalCount,finishExecution",
        observation: "UPD765ATests: RQM returns at 128 T-states; TC at port F8 ends a partial read and enters result.",
    },
];

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum SameTickStage {
    DeviceDeadlineAndSignals,
    CpuBusCommit,
    InstructionBoundaryIrqSample,
}

/// Returns the stage for an event under controlled inputs at a shared tick.
pub fn stage(event: Event) -> SameTickStage {
    match event {
        Event::CrtcVerticalSync
        | Event::CrtcTextDmaEnd
        | Event::VrtcInterruptRequest
        | Event::DmaVerticalRetrace
        | Event::DmaTextTransfer
        | Event::DmaTerminalCount
        | Event::FdcDataReady => SameTickStage::DeviceDeadlineAndSignals,
        Event::MainPioWrite
        | Event::SubPioRead
        | Event::FdcTerminalCount
        | Event::FdcResult
        | Event::FdcInterruptRequest => SameTickStage::CpuBusCommit,
        Event::MainInterruptSample => SameTickStage::InstructionBoundaryIrqSample,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_event_sequences_follow_the_design_stage_order() {
        for case in CORE_SOURCE_ORDER {
            for pair in case.events.windows(2) {
                assert!(stage(pair[0]) <= stage(pair[1]), "{}", case.source);
            }
        }
    }
}
