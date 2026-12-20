use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default)]
pub struct AmdgpuDeviceInfo {
    pub device_id: u32,
    pub family: u32,
    pub external_rev: u32,
    pub chip_rev: u32,
    pub pci_revision_id: u32,
    pub num_shader_engines: u32,
    pub num_cu_per_sh: u32,
    pub virtual_address_offset: u64,
    pub virtual_address_max: u64,
}

pub fn amdgpu_device_info_at_pci(_pci_slot: &str) -> Option<AmdgpuDeviceInfo> {
    // Not applicable on Windows / NVIDIA GPUs.
    None
}

#[derive(Clone, Debug, Default)]
pub struct ConnectorInfo {
    pub name: String,
    pub display_name: Option<String>,
    pub width_mm: u32,
    pub height_mm: u32,
    pub refresh_hz: Option<u32>,
    pub vrr_capable: Option<bool>,
}

pub fn parse_edid_monitor_name(_edid: &[u8]) -> Option<String> {
    None
}

pub fn connector_display_names() -> HashMap<String, String> {
    HashMap::new()
}

pub fn connected_connectors() -> Vec<ConnectorInfo> {
    Vec::new()
}
