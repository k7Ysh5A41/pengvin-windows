use std::ffi::CStr;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

pub const HELPER: &str = "programs-helper";
pub const OFFLINE: &str = "offline";
pub const MOST_EXTRA: usize = 8;
pub const MOST_ARGUMENTS: usize = 64 << 10;

pub struct Started {
    pub pid: u32,
    pub output: std::fs::File,
    pub errors: std::fs::File,
    pub extra: Vec<std::fs::File>,
}

pub struct Helper {
    offline: bool,
}

impl Helper {
    pub fn start(_exe: &Path, offline: bool) -> io::Result<Self> {
        Ok(Self { offline })
    }

    pub fn run(
        &self,
        argv: &[&CStr],
        _input: Option<std::os::windows::io::BorrowedHandle<'_>>,
        _extra: usize,
        _network: bool,
    ) -> io::Result<Started> {
        if self.offline && argv.is_empty() {
            return Err(io::Error::from_raw_os_error(40));
        }
        let Some((prog, args)) = argv.split_first() else {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        };
        let mut cmd = Command::new(prog.to_string_lossy().as_ref());
        for a in args {
            cmd.arg(a.to_string_lossy().as_ref());
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        let pid = child.id();
        let output: std::os::windows::io::OwnedHandle = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?
            .into();
        let errors: std::os::windows::io::OwnedHandle = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?
            .into();
        Ok(Started {
            pid,
            output: output.into(),
            errors: errors.into(),
            extra: Vec::new(),
        })
    }
}

pub fn serve(_offline: bool) -> ! {
    std::process::exit(0);
}
