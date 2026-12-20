use std::collections::BTreeMap;
use std::fs::File;
use std::io::{PipeReader, PipeWriter, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[cfg(windows)]
use super::RawFd;
use serde::Serialize;

use super::failure::{At, Failure};

#[cfg(windows)]
type OwnedHandoff = OwnedHandle;
#[cfg(unix)]
type OwnedHandoff = OwnedFd;

const DRIVER_PREFIXES: [&str; 5] = ["RADV_", "ACO_", "MESA_", "AMD_", "__GL_"];
const DRIVER_VARIABLES: [&str; 12] = [
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
    "VK_ADD_DRIVER_FILES",
    "VK_INSTANCE_LAYERS",
    "VK_LOADER_DRIVERS_SELECT",
    "VK_LOADER_DRIVERS_DISABLE",
    "VK_LOADER_LAYERS_ENABLE",
    "VK_LOADER_LAYERS_DISABLE",
    "MANGOHUD",
    "MANGOHUD_CONFIG",
    "MANGOHUD_CONFIGFILE",
    "DISABLE_MANGOHUD",
];

pub fn driver_variable(key: &str) -> bool {
    DRIVER_PREFIXES.iter().any(|prefix| key.starts_with(prefix)) || DRIVER_VARIABLES.contains(&key)
}

pub struct Unit {
    pub name: String,
    pub memory_mib: u64,
    pub swap: crate::settings::Memory,
    pub stop_within_s: Option<u32>,
}

pub struct Spec<H> {
    pub unit: Option<Unit>,
    pub exe: PathBuf,
    pub command: &'static str,
    pub env: BTreeMap<String, String>,
    pub handoff: H,
    pub channel: bool,
    pub inherit: Vec<RawFd>,
    pub tail: Vec<String>,
}

pub struct Prepared {
    pub command: Command,
    pub handoff: OwnedHandoff,
    pub channel: Option<(PipeReader, PipeWriter)>,
}

#[cfg(unix)]
fn memfd(bytes: &[u8]) -> Result<OwnedHandoff, Failure> {
    let fd = unsafe { libc::memfd_create(c"pengvin-handoff".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).at("memfd_create");
    }
    let mut file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    file.write_all(bytes).at("the handoff")?;
    Ok(file.into())
}

#[cfg(windows)]
fn set_inherit(handle: u64, inherit: bool) -> std::io::Result<()> {
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    unsafe extern "system" {
        fn SetHandleInformation(
            h_object: *mut std::ffi::c_void,
            dw_mask: u32,
            dw_flags: u32,
        ) -> i32;
    }
    let flags = if inherit { HANDLE_FLAG_INHERIT } else { 0 };
    if unsafe { SetHandleInformation(handle as usize as *mut std::ffi::c_void, HANDLE_FLAG_INHERIT, flags) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
fn memfd(bytes: &[u8]) -> Result<OwnedHandoff, Failure> {
    let mut file: File = tempfile::tempfile_in(pengvin_core::paths::temporary()).at("handoff tempfile")?;
    file.write_all(bytes).at("the handoff")?;
    Ok(file.into())
}

impl<H: Serialize> Spec<H> {
    pub fn prepare(&self) -> Result<Prepared, Failure> {
        let bytes = serde_json::to_vec(&self.handoff).map_err(|error| Failure::Tool(format!("the handoff: {error}")))?;
        let handoff = memfd(&bytes)?;
        let channel = if self.channel { Some(std::io::pipe().at("a pipe")?) } else { None };
        let mut command = match &self.unit {
            Some(unit) if cfg!(unix) => {
                let mut command = Command::new("systemd-run");
                command
                    .args(["--user", "--scope", "--collect", "--quiet", "--unit", &unit.name])
                    .args(["-p", &format!("MemoryMax={}M", unit.memory_mib)])
                    .args(["-p", &format!("MemorySwapMax={}M", unit.swap.mib())]);
                if let Some(seconds) = unit.stop_within_s {
                    command.args(["-p", &format!("TimeoutStopSec={seconds}")]);
                }
                command.arg("--").arg(&self.exe);
                command
            }
            _ => Command::new(&self.exe),
        };
        #[cfg(unix)]
        let handoff_id = handoff.as_raw_fd();
        #[cfg(windows)]
        let handoff_id = handoff.as_raw_handle() as usize as u64;
        command.arg(self.command).arg("--handoff-fd").arg(handoff_id.to_string());
        let mut inherited: Vec<RawFd> = vec![handoff_id];
        inherited.extend(&self.inherit);
        if let Some((reader, writer)) = &channel {
            #[cfg(unix)]
            let writer_id = writer.as_raw_fd();
            #[cfg(windows)]
            let writer_id = {
                let _ = set_inherit(reader.as_raw_handle() as usize as u64, false);
                writer.as_raw_handle() as usize as u64
            };
            #[cfg(unix)]
            let _ = reader;
            command.arg("--channel-fd").arg(writer_id.to_string());
            inherited.push(writer_id);
        }
        if !self.tail.is_empty() {
            command.arg("--").args(&self.tail);
        }
        for (key, _) in std::env::vars_os() {
            if key.to_str().is_some_and(driver_variable) {
                command.env_remove(key);
            }
        }
        command.envs(&self.env).stdin(Stdio::null());
        #[cfg(unix)]
        {
            command.process_group(0);
            unsafe {
                command.pre_exec(move || {
                    for fd in &inherited {
                        if libc::fcntl(*fd, libc::F_SETFD, 0) < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
        }
        #[cfg(windows)]
        {
            for handle in &inherited {
                set_inherit(*handle, true).at("inheritable handle")?;
            }
        }
        Ok(Prepared { command, handoff, channel })
    }
}

pub fn shown(command: &Command) -> String {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|part| part.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}
