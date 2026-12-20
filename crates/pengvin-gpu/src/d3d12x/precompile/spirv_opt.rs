//! Validate and rework the original SPIR-V for isolated AMD compute jobs.
//! The helper feeds SPIRV-Tools over pipes. No game data is saved or uploaded.
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

#[cfg(windows)]
pub(super) fn path() -> std::path::PathBuf {
    pengvin_core::paths::home().join("deps/spirv-tools/spirv-opt.exe")
}

pub(super) fn optimize(tool: &Path, input: &[u8], compact_shadow: bool) -> io::Result<Vec<u32>> {
    let mut cmd = Command::new(tool);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    // No relaxed math, loop unrolling or binding changes. Validate the
    // input and each pass. A rejected module never goes to the driver.
    cmd.args([
        "--target-env=vulkan1.4",
        "--scalar-block-layout",
        "--preserve-bindings",
        "--preserve-spec-constants",
    ]);
    // The compact shadow translation already promotes registers across
    // basic blocks. Rewriting SSA again grew the old module by 128417
    // words. Only renumber IDs here, preserving its control flow.
    if !compact_shadow {
        cmd.args([
            "--eliminate-dead-branches",
            "--merge-blocks",
            "--eliminate-local-single-block",
            "--eliminate-local-single-store",
            "--ssa-rewrite",
            "--eliminate-dead-code-aggressive",
            "--cfg-cleanup",
        ]);
    }
    let mut child = cmd
        .args(["--compact-ids", "--validate-after-all", "-o", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let (out, write) = std::thread::scope(|scope| {
        let sent = scope.spawn(move || stdin.write_all(input));
        (child.wait_with_output(), sent.join().unwrap())
    });
    let out = out?;
    if !out.status.success() {
        let message = String::from_utf8_lossy(&out.stderr)
            .split_whitespace()
            .take(80)
            .collect::<Vec<_>>()
            .join(" ");
        let kind = if out.status.code() == Some(1) && message.contains("error:") {
            io::ErrorKind::InvalidData
        } else {
            io::ErrorKind::Other
        };
        return Err(io::Error::new(
            kind,
            format!("spirv-opt {}: {message}", out.status),
        ));
    }
    write?;
    let (chunks, tail) = out.stdout.as_chunks::<4>();
    if !tail.is_empty() || chunks.len() < 5 || chunks[0] != 0x07230203u32.to_le_bytes() {
        return Err(io::Error::other("invalid SPIRV-Tools output"));
    }
    Ok(chunks.iter().copied().map(u32::from_le_bytes).collect())
}

// A minimal Vulkan compute shader with a noncompact ID range. Include
// newline and EOF bytes so that Windows text-mode pipes cannot pass.
pub(super) fn check(tool: &Path) -> io::Result<()> {
    let words = [
        0x07230203u32,
        0x00010600,
        0,
        27,
        0,
        0x20011,
        1, // Shader
        0x3000e,
        0,
        1, // Logical GLSL450
        0x5000f,
        5,
        10,
        0x6e69616d,
        0, // GLCompute main
        0x60010,
        10,
        17,
        1,
        1,
        1,
        0x20013,
        1,
        0x30021,
        2,
        1,
        0x50036,
        1,
        10,
        0,
        2,
        0x200f8,
        26,
        0x100fd,
        0x10038,
    ];
    let input: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    for shadow in [false, true] {
        let result = optimize(tool, &input, shadow)?;
        if result[3] >= words[3] || (shadow && result.len() != words.len()) {
            return Err(io::Error::other("unexpected SPIRV-Tools compaction"));
        }
        if !matches!(optimize(tool, &input[..input.len()-4], shadow), Err(e) if e.kind() == io::ErrorKind::InvalidData)
        {
            return Err(io::Error::other(
                "incomplete SPIR-V did not produce a validation error",
            ));
        }
    }
    Ok(())
}

#[cfg(all(test, not(windows)))]
#[test]
fn checks_and_compacts_compute_spirv_over_binary_pipes() {
    check(Path::new("spirv-opt")).unwrap();
}
