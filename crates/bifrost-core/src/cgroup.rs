use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DmemRegion {
    pub name: String,
    pub capacity_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CgroupStatus {
    pub kernel_has_dmem: bool,
    pub user_slice_has_dmem: bool,
    pub dmem_regions: Vec<DmemRegion>,
    pub user_slice_path: String,
    pub guest_slice_path: String,
    pub guest_slice_exists: bool,
}

pub fn inspect_cgroups(guest_slice_name: &str) -> CgroupStatus {
    let uid = unsafe { libc::getuid() };
    let root_controllers = fs::read_to_string("/sys/fs/cgroup/cgroup.controllers").unwrap_or_default();
    let kernel_has_dmem = root_controllers.split_whitespace().any(|c| c == "dmem");

    let user_slice = PathBuf::from(format!("/sys/fs/cgroup/user.slice/user-{uid}.slice"));
    let user_controllers = fs::read_to_string(user_slice.join("cgroup.controllers")).unwrap_or_default();
    let user_slice_has_dmem = user_controllers.split_whitespace().any(|c| c == "dmem");

    let guest_slice = user_slice
        .join(format!("user@{uid}.service"))
        .join(guest_slice_name);

    CgroupStatus {
        kernel_has_dmem,
        user_slice_has_dmem,
        dmem_regions: read_dmem_capacity(),
        user_slice_path: user_slice.display().to_string(),
        guest_slice_path: guest_slice.display().to_string(),
        guest_slice_exists: guest_slice.exists(),
    }
}

pub fn read_dmem_capacity() -> Vec<DmemRegion> {
    let Ok(text) = fs::read_to_string("/sys/fs/cgroup/dmem.capacity") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let Some(cap) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        out.push(DmemRegion {
            name: name.to_string(),
            capacity_bytes: cap,
        });
    }
    out.sort_by(|a, b| b.capacity_bytes.cmp(&a.capacity_bytes));
    out
}

pub fn write_dmem_limit(cgroup_dir: &Path, file: &str, region: &str, bytes: u64) -> Result<()> {
    let target = cgroup_dir.join(file);
    let payload = format!("{region} {bytes}\n");
    fs::write(&target, payload)
        .with_context(|| format!("write {} to {}", region, target.display()))
}

pub fn primary_vram_region() -> Option<DmemRegion> {
    read_dmem_capacity()
        .into_iter()
        .find(|r| r.name.ends_with("/vram") && r.capacity_bytes >= 2 * 1024 * 1024 * 1024)
        .or_else(|| read_dmem_capacity().into_iter().next())
}
