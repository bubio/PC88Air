use pc88_app::SessionMode;
use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub(crate) enum Tool {
    Status,
    Reset,
    Step,
    RunFrames,
    Key,
    TypeText,
    Screenshot,
    ReadText,
    MountDisk,
    EjectDisk,
    DiskImages,
    SetWriteProtect,
    Pause,
    Resume,
    SetVolume,
    ReadMemory,
    WaitFor,
    CaptureAudio,
    WatchAdd,
    WatchList,
    WatchRemove,
    RunSequence,
    MeasureSpeed,
    SaveState,
    LoadState,
}

impl Tool {
    const ALL: [Self; 25] = [
        Self::Status,
        Self::Reset,
        Self::RunFrames,
        Self::Pause,
        Self::Resume,
        Self::Step,
        Self::Key,
        Self::TypeText,
        Self::Screenshot,
        Self::ReadText,
        Self::MountDisk,
        Self::EjectDisk,
        Self::DiskImages,
        Self::SetWriteProtect,
        Self::SetVolume,
        Self::ReadMemory,
        Self::WaitFor,
        Self::CaptureAudio,
        Self::WatchAdd,
        Self::WatchList,
        Self::WatchRemove,
        Self::RunSequence,
        Self::MeasureSpeed,
        Self::SaveState,
        Self::LoadState,
    ];

    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Reset => "reset",
            Self::Step => "step",
            Self::RunFrames => "run_frames",
            Self::Key => "key",
            Self::TypeText => "type_text",
            Self::Screenshot => "screenshot",
            Self::ReadText => "read_text",
            Self::MountDisk => "mount_disk",
            Self::EjectDisk => "eject_disk",
            Self::DiskImages => "disk_images",
            Self::SetWriteProtect => "set_write_protect",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::SetVolume => "set_volume",
            Self::ReadMemory => "read_memory",
            Self::WaitFor => "wait_for",
            Self::CaptureAudio => "capture_audio",
            Self::WatchAdd => "watch_add",
            Self::WatchList => "watch_list",
            Self::WatchRemove => "watch_remove",
            Self::RunSequence => "run_sequence",
            Self::MeasureSpeed => "measure_speed",
            Self::SaveState => "save_state",
            Self::LoadState => "load_state",
        }
    }

    pub(crate) fn catalog(mode: SessionMode) -> Vec<Value> {
        Self::ALL
            .into_iter()
            .filter(|tool| mode != SessionMode::Headless || !tool.needs_real_time())
            .map(|tool| {
                let (description, properties, required) = tool.definition();
                json!({"name":tool.name(), "description":description, "inputSchema":{
                    "type":"object", "properties":properties, "required":required,
                    "additionalProperties":false,
                }})
            })
            .collect()
    }

    /// Tools that only a desktop session, with its clock and speakers, offers.
    pub(crate) const fn needs_real_time(self) -> bool {
        matches!(self, Self::Pause | Self::Resume | Self::SetVolume)
    }

    pub(crate) fn definition(self) -> (&'static str, Value, &'static [&'static str]) {
        let brain = json!({"type":"string","enum":["main","sub"],"default":"main"});
        let path = json!({"type":"string","description":"Absolute file path."});
        let drive = json!({"type":"integer","enum":[1,2]});
        let address = json!({"type":["integer","string"],"description":"0-65535, or hex as \"0xC000\", \"C000H\" or \"$C000\"."});
        let space = json!({"type":"string","enum":["cpu","ram","tvram","gvram-blue","gvram-red","gvram-green"],"default":"cpu"});
        let region = json!({
            "type":"object",
            "description":"PC88Air: the part of the 640x400 screen to compare. Default the whole screen.",
            "properties":{
                "x":{"type":"integer","minimum":0,"maximum":639},
                "y":{"type":"integer","minimum":0,"maximum":399},
                "width":{"type":"integer","minimum":1,"maximum":640},
                "height":{"type":"integer","minimum":1,"maximum":400},
            },
            "required":["x","y","width","height"],
            "additionalProperties":false,
        });
        match self {
            Self::Status => ("Observe machine and media status.", json!({}), &[]),
            Self::Reset => (
                "Reset the machine.",
                json!({
                    "warm": {"type":"boolean","default":false},
                    "mode": {"type":"string","enum":["n88-v2","n88-v1h","n88-v1s","n-basic"]},
                    "clock": {"type":"string","enum":["4mhz","8mhz"]},
                    "ext_ram": {"type":"string","enum":["none","128kb","1mb"]},
                }),
                &[],
            ),
            Self::Step => (
                "Execute Z80 instructions.",
                json!({
                    "cpu":brain,"count":{"type":"integer","minimum":1,"maximum":100000,"default":1},
                }),
                &[],
            ),
            Self::RunFrames => (
                "Execute a number of guest frames.",
                json!({
                    "frames":{"type":"integer","minimum":1,"maximum":36000,"default":60},
                    "screenshot":{"type":"boolean","default":false},
                }),
                &[],
            ),
            Self::Key => (
                "Press, release, or tap a guest key.",
                json!({
                    "action":{"type":"string","enum":["tap","down","up","release_all"],"default":"tap"},
                    "key":{"type":"string"},
                    "frames":{"type":"integer","minimum":1,"maximum":600,"default":3},
                }),
                &[],
            ),
            Self::TypeText => (
                "Type text using the guest keyboard.",
                json!({
                    "text":{"type":"string"},
                    "max_frames":{"type":"integer","minimum":1,"maximum":36000,"default":6000},
                }),
                &["text"],
            ),
            Self::Screenshot => ("Return a 640×400 screen PNG.", json!({"path":path}), &[]),
            Self::ReadText => ("Read the guest text screen as Unicode.", json!({}), &[]),
            Self::MountDisk => (
                "Mount a D88 image.",
                json!({
                    "drive":drive,"path":path,"image":{"type":"integer","minimum":0,"maximum":255,"default":0},
                    "write_protected":{"type":"boolean","default":false},
                }),
                &["drive", "path"],
            ),
            Self::EjectDisk => (
                "Eject the selected drive's image.",
                json!({"drive":drive}),
                &["drive"],
            ),
            Self::DiskImages => (
                "List the images in a D88 file.",
                json!({"path":path}),
                &["path"],
            ),
            Self::SetWriteProtect => (
                "Set user write protection.",
                json!({
                    "drive":drive,"protected":{"type":"boolean"},
                }),
                &["drive", "protected"],
            ),
            Self::Pause => ("Pause real-time guest execution.", json!({}), &[]),
            Self::Resume => ("Resume real-time guest execution.", json!({}), &[]),
            Self::ReadMemory => (
                "Hex dump of memory. space cpu reads what the CPU sees at the address now. The other spaces read the main CPU's memory where it physically lives, by offset: ram (64KB), tvram (4KB) and gvram-blue/red/green (16KB each). Reading changes nothing.",
                json!({
                    "address":address,
                    "length":{"type":"integer","minimum":1,"maximum":4096,"default":256},
                    "cpu":brain,
                    "space":space,
                }),
                &["address"],
            ),
            Self::WaitFor => (
                "Run frames until the text screen contains text, or until the screen has not changed for stable_frames frames. PC88Air also waits until a region changes (changed) or until its hash equals hash. Give exactly one condition. region limits the screen conditions. Stops early at a watch. Reports the region's hash.",
                json!({
                    "text":{"type":"string"},
                    "stable_frames":{"type":"integer","minimum":2,"maximum":3600},
                    "changed":{"type":"boolean","description":"PC88Air: wait until the region differs from now."},
                    "hash":{"type":"string","description":"PC88Air: wait until the region's hash, as wait_for reports it, equals this."},
                    "region":region,
                    "max_frames":{"type":"integer","minimum":1,"maximum":36000,"default":600},
                    "screenshot":{"type":"boolean","default":false},
                }),
                &[],
            ),
            Self::CaptureAudio => (
                "Run frames while recording the mixed guest sound, which no host device or volume affects, and report how loud it was and the frames and samples it covers. Back-to-back captures join without losing samples. Optionally save a 16-bit stereo 48kHz WAV, or return it.",
                json!({
                    "frames":{"type":"integer","minimum":1,"maximum":3600,"default":120},
                    "path":{"type":"string","description":"Absolute path of a .wav file to also save."},
                    "audio":{"type":"boolean","default":false,"description":"PC88Air: also return the WAV as audio content."},
                }),
                &[],
            ),
            Self::WatchAdd => (
                "Stop run_frames, step, key, type_text, wait_for, capture_audio and run_sequence after the main CPU instruction that first writes into a range. space cpu watches CPU addresses whatever is mapped there; the other spaces watch physical memory by offset. Up to 64 watches.",
                json!({
                    "address":address,
                    "length":{"type":"integer","minimum":1,"maximum":65536,"default":1},
                    "space":space,
                }),
                &["address"],
            ),
            Self::WatchList => ("List the watches.", json!({}), &[]),
            Self::WatchRemove => (
                "Remove one watch by id, or all of them.",
                json!({"id":{"type":"string"},"all":{"type":"boolean"}}),
                &[],
            ),
            Self::RunSequence => (
                "PC88Air: run a list of steps in one call and return each screenshot with its frame. A step is {\"run\":frames}, {\"key\":name,\"action\":\"tap\"|\"down\"|\"up\",\"frames\":n}, {\"action\":\"release_all\"} or {\"screenshot\":true,\"label\":text}. audio_path records the whole sequence as one WAV. Stops early at a watch.",
                json!({
                    "steps":{"type":"array","minItems":1,"maxItems":1000,"items":{"type":"object"}},
                    "audio_path":{"type":"string","description":"Absolute path of a .wav file for the whole sequence."},
                }),
                &["steps"],
            ),
            Self::MeasureSpeed => (
                "PC88Air: run frames one at a time and report how long this host took: frame_ms against the guest's frame length, speed_percent (100 is just real time) and late_frames. It times the emulation alone, without a window or sound device. Equal screen_hash, audio_hash and t_states show that two hosts or builds did the same work. Refused while watches are set.",
                json!({"frames":{"type":"integer","minimum":1,"maximum":3600,"default":600}}),
                &[],
            ),
            Self::SaveState => (
                "Save the whole machine, disks included, to a .p88s file, or (PC88Air) keep it in this session under name. Reports the frame, mode and disks.",
                json!({
                    "path":{"type":"string","description":"Absolute path of the .p88s file."},
                    "name":{"type":"string","description":"PC88Air: keep the state in memory under this name instead, until the session ends."},
                }),
                &[],
            ),
            Self::LoadState => (
                "Restore a headless machine from a .p88s file, or (PC88Air) from a state kept under name. Refused if a D88 it used has changed on disk since. Watches stay.",
                json!({
                    "path":{"type":"string","description":"Absolute path of the .p88s file."},
                    "name":{"type":"string","description":"PC88Air: a name given to save_state."},
                }),
                &[],
            ),
            Self::SetVolume => (
                "Set the host playback volume in percent. Guest audio is unchanged.",
                json!({"volume":{"type":"integer","minimum":0,"maximum":100}}),
                &["volume"],
            ),
        }
    }
}
