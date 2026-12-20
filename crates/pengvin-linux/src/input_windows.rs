//! Native Windows XInput controller backend (zero-allocation polling for up to 4 pads).

use std::sync::OnceLock;

use crate::winapi;

/// A normalized host snapshot, independent of the title's ABI. Y is up-positive.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ControllerState {
    pub buttons: u32,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
}

// Face buttons are positions: A bottom, B right, X left, Y top.
pub const MENU: u32 = 0x1;
pub const VIEW: u32 = 0x2;
pub const A: u32 = 0x4;
pub const B: u32 = 0x8;
pub const X: u32 = 0x10;
pub const Y: u32 = 0x20;
pub const UP: u32 = 0x40;
pub const DOWN: u32 = 0x80;
pub const LEFT: u32 = 0x100;
pub const RIGHT: u32 = 0x200;
pub const LEFT_SHOULDER: u32 = 0x400;
pub const RIGHT_SHOULDER: u32 = 0x800;
pub const LEFT_STICK: u32 = 0x1000;
pub const RIGHT_STICK: u32 = 0x2000;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct XInputGamepad {
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumb_lx: i16,
    thumb_ly: i16,
    thumb_rx: i16,
    thumb_ry: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct XInputState {
    packet_number: u32,
    gamepad: XInputGamepad,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct XInputVibration {
    left_motor_speed: u16,
    right_motor_speed: u16,
}

type FnGetState = unsafe extern "system" fn(u32, *mut XInputState) -> u32;
type FnSetState = unsafe extern "system" fn(u32, *mut XInputVibration) -> u32;

struct XInputLib {
    get_state: FnGetState,
    set_state: Option<FnSetState>,
}

fn load_xinput() -> Option<&'static XInputLib> {
    static LIB: OnceLock<Option<XInputLib>> = OnceLock::new();
    LIB.get_or_init(|| {
        for name in ["xinput1_4.dll", "xinput1_3.dll", "xinput9_1_0.dll"] {
            let wide = winapi::to_wide(name);
            // SAFETY: loads standard Windows XInput DLL.
            let h = unsafe { winapi::LoadLibraryW(wide.as_ptr()) };
            if h.is_null() {
                continue;
            }
            // Prefer ordinal #100 (XInputGetStateEx) for Guide button support, fall back to XInputGetState.
            // SAFETY: NUL-terminated symbol name / integer ordinal.
            let get_ptr = unsafe {
                let ex = winapi::GetProcAddress(h, 100usize as *const u8);
                if !ex.is_null() {
                    ex
                } else {
                    winapi::GetProcAddress(h, b"XInputGetState\0".as_ptr())
                }
            };
            if get_ptr.is_null() {
                continue;
            }
            // SAFETY: NUL-terminated symbol name.
            let set_ptr = unsafe { winapi::GetProcAddress(h, b"XInputSetState\0".as_ptr()) };
            return Some(XInputLib {
                // SAFETY: exact XInput ABI signatures.
                get_state: unsafe { std::mem::transmute::<*mut _, FnGetState>(get_ptr) },
                set_state: if set_ptr.is_null() {
                    None
                } else {
                    Some(unsafe { std::mem::transmute::<*mut _, FnSetState>(set_ptr) })
                },
            });
        }
        None
    })
    .as_ref()
}

fn norm_axis(v: i16) -> f32 {
    if v >= 0 {
        f32::from(v) / 32767.0
    } else {
        f32::from(v) / 32768.0
    }
}

fn map_state(gp: &XInputGamepad) -> ControllerState {
    let mut b = 0u32;
    let raw = gp.buttons;
    if raw & 0x0001 != 0 { b |= UP; }
    if raw & 0x0002 != 0 { b |= DOWN; }
    if raw & 0x0004 != 0 { b |= LEFT; }
    if raw & 0x0008 != 0 { b |= RIGHT; }
    if raw & 0x0010 != 0 { b |= MENU; }
    if raw & 0x0020 != 0 { b |= VIEW; }
    if raw & 0x0040 != 0 { b |= LEFT_STICK; }
    if raw & 0x0080 != 0 { b |= RIGHT_STICK; }
    if raw & 0x0100 != 0 { b |= LEFT_SHOULDER; }
    if raw & 0x0200 != 0 { b |= RIGHT_SHOULDER; }
    if raw & 0x1000 != 0 { b |= A; }
    if raw & 0x2000 != 0 { b |= B; }
    if raw & 0x4000 != 0 { b |= X; }
    if raw & 0x8000 != 0 { b |= Y; }
    ControllerState {
        buttons: b,
        left_trigger: f32::from(gp.left_trigger) / 255.0,
        right_trigger: f32::from(gp.right_trigger) / 255.0,
        left_x: norm_axis(gp.thumb_lx),
        left_y: norm_axis(gp.thumb_ly),
        right_x: norm_axis(gp.thumb_rx),
        right_y: norm_axis(gp.thumb_ry),
    }
}

pub struct Controllers {
    states: [Option<ControllerState>; 4],
}

impl Default for Controllers {
    fn default() -> Self {
        Self::new()
    }
}

impl Controllers {
    pub fn new() -> Self {
        Self { states: [None; 4] }
    }

    pub fn open() -> Self {
        Self::new()
    }

    pub fn poll(&mut self) -> Option<ControllerState> {
        let lib = load_xinput()?;
        let mut first = None;
        for i in 0..4u32 {
            let mut st = XInputState::default();
            // SAFETY: valid writable XInputState.
            if unsafe { (lib.get_state)(i, &mut st) } == 0 {
                let mapped = map_state(&st.gamepad);
                self.states[i as usize] = Some(mapped);
                if first.is_none() {
                    first = Some(mapped);
                }
            } else {
                self.states[i as usize] = None;
            }
        }
        first
    }

    pub fn state(&self) -> Option<ControllerState> {
        self.states.iter().copied().find_map(|s| s)
    }

    pub fn slot(&self, index: usize) -> Option<ControllerState> {
        self.states.get(index).copied().flatten()
    }

    pub fn set_rumble(&mut self, low: f32, high: f32) {
        self.set_rumble_slot(0, low, high);
    }

    pub fn set_rumble_slot(&mut self, slot: usize, low: f32, high: f32) {
        let Some(lib) = load_xinput() else { return };
        let Some(set) = lib.set_state else { return };
        let mut vib = XInputVibration {
            left_motor_speed: (low.clamp(0.0, 1.0) * 65535.0) as u16,
            right_motor_speed: (high.clamp(0.0, 1.0) * 65535.0) as u16,
        };
        // SAFETY: valid XInputVibration pointer.
        unsafe { set(slot as u32, &mut vib) };
    }

    pub fn any_connected(&self) -> bool {
        self.states.iter().any(|s| s.is_some())
    }

    pub fn read(&mut self) -> Option<ControllerState> {
        self.poll()
    }

    pub fn name(&self) -> Option<&str> {
        self.any_connected().then_some("XInput Controller")
    }

    pub fn connected(&mut self, focused: bool) -> Vec<(u64, ControllerState)> {
        self.poll();
        let mut out = Vec::new();
        for (idx, slot) in self.states.iter().enumerate() {
            if let Some(state) = *slot {
                let effective = if focused {
                    state
                } else {
                    ControllerState::default()
                };
                out.push((idx as u64 + 1, effective));
            }
        }
        out
    }

    pub fn rumble(&mut self, id: u64, low: u16, high: u16) {
        let Some(lib) = load_xinput() else { return };
        let Some(set) = lib.set_state else { return };
        let Some(slot) = id.checked_sub(1).filter(|&s| s < 4) else {
            return;
        };
        let mut vib = XInputVibration {
            left_motor_speed: low,
            right_motor_speed: high,
        };
        // SAFETY: valid XInputVibration pointer and slot index in 0..4.
        unsafe { set(slot as u32, &mut vib) };
    }

    pub fn is_sony(&self, _id: u64) -> bool {
        false
    }

    pub fn is_nintendo(&self, _id: u64) -> bool {
        false
    }

    pub fn create_pressed(&self, _slots: &[Option<u64>]) -> [bool; 4] {
        [false; 4]
    }
}

pub mod pad {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Kind {
        DualSense,
        DualSenseEdge,
        DualShock4,
        SteamController2015,
        SteamController2026,
        Ultimate2,
        Other,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Found {
        pub kind: Kind,
        pub name: String,
        pub usb: bool,
        pub path: std::path::PathBuf,
        pub event: std::path::PathBuf,
        pub bus: u16,
        pub rumble: bool,
        pub keyboard_joystick: bool,
        pub hidraw: Option<std::path::PathBuf>,
    }

    impl Found {
        pub fn is_usb(&self) -> bool {
            self.usb
        }
        pub fn has_hid_rumble(&self) -> bool {
            false
        }
    }

    pub struct Pad;

    impl Pad {
        pub fn open(_found: Found) -> std::io::Result<Self> {
            Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
        }
        pub fn has_outputs(&self) -> bool {
            false
        }
        pub fn set_outputs(&mut self, _out: &super::report::Output) -> std::io::Result<()> {
            Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
        }
        pub fn write(&mut self, _bytes: &[u8]) -> std::io::Result<()> {
            Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
        }
    }

    pub fn scan(_dev: &std::path::Path, _sys: &std::path::Path) -> Vec<Found> {
        Vec::new()
    }

    pub fn access_problem(_found: &Found) -> Option<String> {
        None
    }

    pub fn find() -> Vec<Found> {
        Vec::new()
    }

    pub fn find_all() -> Vec<Found> {
        Vec::new()
    }

    pub fn stop_active_hid_rumble() {
        if let Some(lib) = super::load_xinput()
            && let Some(set) = lib.set_state
        {
            let mut zero = super::XInputVibration::default();
            for slot in 0..4u32 {
                // SAFETY: clears vibration on shutdown.
                unsafe { set(slot, &mut zero) };
            }
        }
    }
}

pub mod report {
    pub const LIGHT_BAR_DEFAULT: [u8; 3] = [0, 64, 255];

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
    pub enum Trigger {
        #[default]
        Off,
        Feedback {
            position: u8,
            strength: u8,
        },
        Weapon {
            start: u8,
            end: u8,
            strength: u8,
        },
        Vibration {
            position: u8,
            amplitude: u8,
            frequency: u8,
        },
        MultiFeedback([u8; 10]),
        MultiVibration {
            frequency: u8,
            amplitudes: [u8; 10],
        },
        Slope {
            start: u8,
            end: u8,
            start_strength: u8,
            end_strength: u8,
        },
    }

    impl Trigger {
        pub fn in_range(&self) -> bool {
            match *self {
                Trigger::Off => true,
                Trigger::Feedback { position, strength } => position <= 9 && strength <= 8,
                Trigger::Weapon {
                    start,
                    end,
                    strength,
                } => (2..=7).contains(&start) && end > start && end <= 8 && strength <= 8,
                Trigger::Vibration {
                    position,
                    amplitude,
                    ..
                } => position <= 9 && amplitude <= 8,
                Trigger::MultiFeedback(zones) => zones.iter().all(|&s| s <= 8),
                Trigger::Slope {
                    start,
                    end,
                    start_strength,
                    end_strength,
                } => {
                    start <= 8
                        && end > start
                        && end <= 9
                        && (1..=8).contains(&start_strength)
                        && (1..=8).contains(&end_strength)
                }
                Trigger::MultiVibration { amplitudes, .. } => amplitudes.iter().all(|&a| a <= 8),
            }
        }
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Output {
        pub triggers: [Option<Trigger>; 2],
        pub light_bar: Option<[u8; 3]>,
        pub player_indicator: Option<(u8, u8)>,
    }
}

pub mod audio {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Backend {
        None,
    }

    impl Backend {
        pub fn load() -> std::io::Result<Self> {
            Ok(Self::None)
        }
    }

    pub struct Player;

    impl Player {
        pub fn open(
            _backend: &Backend,
            _card: u32,
            _rate: u32,
        ) -> std::io::Result<Option<Self>> {
            Ok(None)
        }
        pub fn play<F: FnOnce(&mut [[f32; 4]])>(
            &mut self,
            _buffer: &mut [[f32; 4]],
            _fill: F,
        ) -> std::io::Result<usize> {
            Ok(0)
        }
        pub fn write(&mut self, _samples: &[f32]) {}
    }

    pub fn usb_card(_sys: &std::path::Path, _pad: &super::pad::Found) -> Option<u32> {
        None
    }
}

pub mod steam {}
