//! On Windows x64, structured exception handling (SEH) and C++ unwinding run natively
//! inside the Windows kernel/`ntdll.dll` once `.pdata` is registered with `RtlAddFunctionTable`.
//! We only install our VEH `Order::Instructions` handler (for Intel CPUs missing Zen 2
//! instructions like `CLZERO`/`MONITORX`/`MWAITX`/`SSE4a`) and crash reporter here.

use anyhow::Result;

pub fn install_signal_handlers() -> Result<()> {
    super::stacks::register();
    crate::console_insn::install()?;
    Ok(())
}

pub(crate) fn signal_write(msg: &[u8]) {
    pengvin_linux::winapi::write_stderr_raw(msg);
}

pub(crate) unsafe extern "C" fn dispatch_fault(_record: usize, _context: usize) {}
