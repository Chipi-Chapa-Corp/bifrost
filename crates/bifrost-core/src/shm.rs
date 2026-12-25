use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const BIFROST_SHM_MAGIC: u32 = 0x4249_4652;
pub const BIFROST_SHM_VERSION: u32 = 1;
pub const BIFROST_SHM_SIZE: usize = 64;
pub const BIFROST_FLAG_LOW_PRIORITY: u32 = 1 << 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u32)]
pub enum GpuMode {
    Run = 0,
    Throttle = 1,
    Pause = 2,
}

impl GpuMode {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Throttle,
            2 => Self::Pause,
            _ => Self::Run,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Throttle => "throttle",
            Self::Pause => "pause",
        }
    }
}

#[repr(C)]
pub struct BifrostShmRaw {
    pub magic: u32,
    pub version: u32,
    pub mode: AtomicU32,
    pub seq: AtomicU32,
    pub throttle_delay_us: AtomicU32,
    pub flags: AtomicU32,
    pub updated_ns: AtomicU64,
    pub reserved: [u64; 4],
}

const _: () = assert!(std::mem::size_of::<BifrostShmRaw>() == BIFROST_SHM_SIZE);
const _: () = assert!(std::mem::offset_of!(BifrostShmRaw, magic) == 0);
const _: () = assert!(std::mem::offset_of!(BifrostShmRaw, version) == 4);
const _: () = assert!(std::mem::offset_of!(BifrostShmRaw, mode) == 8);
const _: () = assert!(std::mem::offset_of!(BifrostShmRaw, seq) == 12);
const _: () = assert!(std::mem::offset_of!(BifrostShmRaw, throttle_delay_us) == 16);
const _: () = assert!(std::mem::offset_of!(BifrostShmRaw, flags) == 20);
const _: () = assert!(std::mem::offset_of!(BifrostShmRaw, updated_ns) == 24);

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ShmSnapshot {
    pub mode: GpuMode,
    pub seq: u32,
    pub throttle_delay_us: u32,
    pub force_low_priority: bool,
    pub updated_ns: u64,
}

pub struct ShmWriter {
    ptr: *mut BifrostShmRaw,
}

unsafe impl Send for ShmWriter {}
unsafe impl Sync for ShmWriter {}

impl ShmWriter {
    pub fn open_or_create(path: &Path, force_low_priority: bool) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create shm parent dir {}", parent.display()))?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o755));
        }

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("open shm file {}", path.display()))?;

        file.set_len(BIFROST_SHM_SIZE as u64)
            .with_context(|| format!("resize shm file {}", path.display()))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644))
            .with_context(|| format!("chmod shm file {}", path.display()))?;

        let raw_ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                BIFROST_SHM_SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if raw_ptr == libc::MAP_FAILED {
            bail!("mmap failed for {}: {}", path.display(), std::io::Error::last_os_error());
        }

        let shm = raw_ptr as *mut BifrostShmRaw;
        let flags = if force_low_priority { BIFROST_FLAG_LOW_PRIORITY } else { 0 };
        unsafe {
            if (*shm).magic != BIFROST_SHM_MAGIC || (*shm).version != BIFROST_SHM_VERSION {
                ptr::write_bytes(raw_ptr, 0, BIFROST_SHM_SIZE);
                (*shm).magic = BIFROST_SHM_MAGIC;
                (*shm).version = BIFROST_SHM_VERSION;
                (*shm).mode.store(GpuMode::Run as u32, Ordering::Release);
                (*shm).seq.store(1, Ordering::Release);
                (*shm).throttle_delay_us.store(12_000, Ordering::Release);
                (*shm).flags.store(flags, Ordering::Release);
                (*shm).updated_ns.store(now_ns(), Ordering::Release);
            } else {
                (*shm).flags.store(flags, Ordering::Release);
            }
        }

        Ok(Self { ptr: shm })
    }

    pub fn set_state(&self, mode: GpuMode, throttle_delay_us: u32, force_low_priority: bool) -> ShmSnapshot {
        let shm = unsafe { &*self.ptr };
        let prev = GpuMode::from_u32(shm.mode.load(Ordering::Acquire));
        let flags = if force_low_priority { BIFROST_FLAG_LOW_PRIORITY } else { 0 };
        let ts = now_ns();

        shm.throttle_delay_us.store(throttle_delay_us, Ordering::Release);
        shm.flags.store(flags, Ordering::Release);
        shm.updated_ns.store(ts, Ordering::Release);
        shm.mode.store(mode as u32, Ordering::Release);
        let seq = shm.seq.fetch_add(1, Ordering::AcqRel) + 1;

        if prev == GpuMode::Pause && mode != GpuMode::Pause {
            unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    &shm.mode as *const AtomicU32 as *const u32,
                    libc::FUTEX_WAKE,
                    i32::MAX,
                    ptr::null::<libc::timespec>(),
                    ptr::null::<u32>(),
                    0u32,
                );
            }
        }

        ShmSnapshot {
            mode,
            seq,
            throttle_delay_us,
            force_low_priority,
            updated_ns: ts,
        }
    }

    pub fn snapshot(&self) -> ShmSnapshot {
        read_raw(unsafe { &*self.ptr })
    }
}

impl Drop for ShmWriter {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, BIFROST_SHM_SIZE);
        }
    }
}

pub struct ShmReader {
    ptr: *const BifrostShmRaw,
}

unsafe impl Send for ShmReader {}
unsafe impl Sync for ShmReader {}

impl ShmReader {
    pub fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .open(path)
            .with_context(|| format!("open shm file {}", path.display()))?;
        let raw_ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                BIFROST_SHM_SIZE,
                libc::PROT_READ,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if raw_ptr == libc::MAP_FAILED {
            bail!("mmap ro failed for {}: {}", path.display(), std::io::Error::last_os_error());
        }
        let shm = raw_ptr as *const BifrostShmRaw;
        unsafe {
            if (*shm).magic != BIFROST_SHM_MAGIC || (*shm).version != BIFROST_SHM_VERSION {
                libc::munmap(raw_ptr, BIFROST_SHM_SIZE);
                bail!("invalid shm magic/version at {}", path.display());
            }
        }
        Ok(Self { ptr: shm })
    }

    pub fn snapshot(&self) -> ShmSnapshot {
        read_raw(unsafe { &*self.ptr })
    }
}

impl Drop for ShmReader {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, BIFROST_SHM_SIZE);
        }
    }
}

fn read_raw(shm: &BifrostShmRaw) -> ShmSnapshot {
    ShmSnapshot {
        mode: GpuMode::from_u32(shm.mode.load(Ordering::Acquire)),
        seq: shm.seq.load(Ordering::Acquire),
        throttle_delay_us: shm.throttle_delay_us.load(Ordering::Acquire),
        force_low_priority: (shm.flags.load(Ordering::Acquire) & BIFROST_FLAG_LOW_PRIORITY) != 0,
        updated_ns: shm.updated_ns.load(Ordering::Acquire),
    }
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn shm_roundtrip_and_transitions() {
        let path = PathBuf::from(format!("/tmp/bifrost-shm-test-{}.shm", uuid::Uuid::new_v4()));
        let writer = ShmWriter::open_or_create(&path, true).unwrap();
        let reader = ShmReader::open(&path).unwrap();

        assert_eq!(reader.snapshot().mode, GpuMode::Run);
        assert!(reader.snapshot().force_low_priority);

        writer.set_state(GpuMode::Pause, 15_000, true);
        let snap = reader.snapshot();
        assert_eq!(snap.mode, GpuMode::Pause);
        assert_eq!(snap.throttle_delay_us, 15_000);

        writer.set_state(GpuMode::Throttle, 25_000, false);
        let snap = reader.snapshot();
        assert_eq!(snap.mode, GpuMode::Throttle);
        assert_eq!(snap.throttle_delay_us, 25_000);
        assert!(!snap.force_low_priority);

        let _ = fs::remove_file(&path);
    }
}
