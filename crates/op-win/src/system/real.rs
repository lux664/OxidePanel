//! The live PC. Every call here is a read: no registry write, no service
//! start, no COM server that wakes a service. Windows Update comes from the
//! registry only.

use super::reg::{Key, from_wide, hklm_key_exists, wide};
use super::{
    CpuInfo, DeviceOverview, DeviceProblem, GpuInfo, MemoryInfo, OsInfo, SystemInfo, SystemRead,
    UpdateStatus, Volume, VolumeKind, parse_multi_sz, parse_processor_layout, vendor_name,
    windows_name,
};
use crate::Error;
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DEVNODE_STATUS_FLAGS, CM_Get_DevNode_PropertyW, CM_Get_DevNode_Status,
    CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_ListW, CM_LOCATE_DEVNODE_NORMAL,
    CM_Locate_DevNodeW, CM_PROB, CR_SUCCESS,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_Class, DEVPKEY_Device_DeviceDesc, DEVPKEY_Device_FriendlyName, DEVPKEY_NAME,
    DEVPROP_TYPE_STRING, DEVPROPTYPE,
};
use windows::Win32::Foundation::DEVPROPKEY;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetVolumeInformationW, GetVolumePathNamesForVolumeNameW,
};
use windows::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode};
use windows::Win32::System::SystemInformation::{
    ComputerNameDnsHostname, GetComputerNameExW, GetLogicalProcessorInformationEx,
    GetPhysicallyInstalledSystemMemory, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
    OSVERSIONINFOW, RelationAll, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows::core::{PCWSTR, PWSTR};

/// The real, read-only [`SystemRead`].
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemInfoSource;

const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
const CPU_KEY: &str = r"HARDWARE\DESCRIPTION\System\CentralProcessor\0";

fn computer_name() -> String {
    let mut size = 0u32;
    // SAFETY: a None buffer asks for the required size.
    let _ = unsafe { GetComputerNameExW(ComputerNameDnsHostname, None, &mut size) };
    let mut buf = vec![0u16; size as usize + 1];
    let mut size2 = buf.len() as u32;
    // SAFETY: `buf` has `size2` units.
    let _ = unsafe {
        GetComputerNameExW(
            ComputerNameDnsHostname,
            Some(PWSTR(buf.as_mut_ptr())),
            &mut size2,
        )
    };
    from_wide(&buf)
}

fn os_info() -> OsInfo {
    let mut vi = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: `vi` is a valid, correctly sized OSVERSIONINFOW.
    let _ = unsafe { RtlGetVersion(&mut vi) };
    let key = Key::hklm(CURRENT_VERSION);
    let (edition, product, display, ubr, installed) = match &key {
        Some(k) => (
            k.string("EditionID").unwrap_or_default(),
            k.string("ProductName").unwrap_or_default(),
            k.string("DisplayVersion"),
            k.dword("UBR"),
            k.dword("InstallDate").map(u64::from),
        ),
        None => (String::new(), String::new(), None, None, None),
    };
    OsInfo {
        name: windows_name(vi.dwBuildNumber, &edition, &product),
        display_version: display.filter(|s| !s.is_empty()),
        build: match ubr {
            Some(u) => format!("{}.{u}", vi.dwBuildNumber),
            None => vi.dwBuildNumber.to_string(),
        },
        installed_unix: installed,
    }
}

fn cpu_info() -> CpuInfo {
    let key = Key::hklm(CPU_KEY);
    let name = key
        .as_ref()
        .and_then(|k| k.string("ProcessorNameString"))
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_else(|| "Unknown processor".into());
    let base_mhz = key.as_ref().and_then(|k| k.dword("~MHz"));
    let mut len = 0u32;
    // SAFETY: a None buffer asks for the size (the call fails with
    // ERROR_INSUFFICIENT_BUFFER, which is expected).
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationAll, None, &mut len) };
    let mut buf = vec![0u8; len as usize];
    // SAFETY: `buf` has `len` bytes, as the first call asked for.
    let ok = unsafe {
        GetLogicalProcessorInformationEx(
            RelationAll,
            Some(buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX),
            &mut len,
        )
    };
    let layout = if ok.is_ok() {
        parse_processor_layout(&buf[..len as usize])
    } else {
        Default::default()
    };
    CpuInfo {
        name,
        base_mhz,
        cores: layout.cores,
        logical: layout.logical,
        hybrid: layout.efficiency_classes > 1,
    }
}

fn memory_info() -> MemoryInfo {
    let mut ms = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `ms` is a valid MEMORYSTATUSEX with dwLength set.
    let _ = unsafe { GlobalMemoryStatusEx(&mut ms) };
    let mut kb = 0u64;
    // SAFETY: `kb` is a valid out pointer.
    let installed = unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) }.is_ok() && kb > 0;
    MemoryInfo {
        installed: installed.then_some(kb * 1024),
        usable: ms.ullTotalPhys,
        used_percent: ms.dwMemoryLoad,
    }
}

impl SystemRead for SystemInfoSource {
    fn info(&self) -> Result<SystemInfo, Error> {
        Ok(SystemInfo {
            computer_name: computer_name(),
            os: os_info(),
            cpu: cpu_info(),
            memory: memory_info(),
            // SAFETY: no arguments, no side effects.
            uptime_secs: unsafe { GetTickCount64() } / 1000,
        })
    }

    fn gpus(&self) -> Result<Vec<GpuInfo>, Error> {
        // SAFETY: standard DXGI enumeration; every returned COM object is
        // released when dropped.
        let factory: IDXGIFactory1 =
            unsafe { CreateDXGIFactory1() }.map_err(|e| Error::win("read graphics adapters", e))?;
        let mut out = Vec::new();
        let mut i = 0;
        // SAFETY: EnumAdapters1 fails when the index runs out.
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
            i += 1;
            // SAFETY: `adapter` is a live COM object.
            let Ok(d) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            // Skip "Microsoft Basic Render Driver" and other software adapters.
            if d.Flags & 2 != 0 {
                continue;
            }
            out.push(GpuInfo {
                name: from_wide(&d.Description),
                vendor: vendor_name(d.VendorId),
                dedicated: d.DedicatedVideoMemory as u64,
            });
        }
        Ok(out)
    }

    fn volumes(&self) -> Result<Vec<Volume>, Error> {
        // Never show "There is no disk in the drive" for an empty card reader.
        // SAFETY: sets this thread's error mode only.
        let _ = unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, None) };
        let mut names = Vec::new();
        let mut buf = [0u16; 260];
        // SAFETY: `buf` is a valid buffer for the volume name.
        if let Ok(h) = unsafe { FindFirstVolumeW(&mut buf) } {
            loop {
                names.push(from_wide(&buf));
                // SAFETY: `h` is the handle returned by FindFirstVolumeW.
                if unsafe { FindNextVolumeW(h, &mut buf) }.is_err() {
                    break;
                }
            }
            // SAFETY: `h` is closed once.
            let _ = unsafe { FindVolumeClose(h) };
        }
        Ok(names.iter().map(|n| describe_volume(n)).collect())
    }

    fn devices(&self) -> Result<DeviceOverview, Error> {
        const PRESENT: u32 = 0x100; // CM_GETIDLIST_FILTER_PRESENT
        let mut len = 0u32;
        // SAFETY: size query with a null filter.
        let r = unsafe { CM_Get_Device_ID_List_SizeW(&mut len, PCWSTR::null(), PRESENT) };
        if r != CR_SUCCESS {
            return Err(Error::new("list devices", format!("CONFIGRET {}", r.0)));
        }
        let mut buf = vec![0u16; len as usize];
        // SAFETY: `buf` has `len` units, as asked for.
        let r = unsafe { CM_Get_Device_ID_ListW(PCWSTR::null(), &mut buf, PRESENT) };
        if r != CR_SUCCESS {
            return Err(Error::new("list devices", format!("CONFIGRET {}", r.0)));
        }
        let ids = parse_multi_sz(&buf);
        let mut overview = DeviceOverview {
            present: 0,
            problems: Vec::new(),
        };
        for id in &ids {
            let w = wide(id);
            let mut devinst = 0u32;
            // SAFETY: `w` is NUL-terminated; `devinst` is a valid out pointer.
            if unsafe {
                CM_Locate_DevNodeW(&mut devinst, PCWSTR(w.as_ptr()), CM_LOCATE_DEVNODE_NORMAL)
            } != CR_SUCCESS
            {
                continue;
            }
            let mut status = CM_DEVNODE_STATUS_FLAGS(0);
            let mut problem = CM_PROB(0);
            // SAFETY: valid out pointers and a located devnode.
            if unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, devinst, 0) } != CR_SUCCESS
            {
                continue;
            }
            overview.present += 1;
            if problem.0 != 0 {
                // Names only for the few devices that need them: reading the
                // name of every device costs hundreds of milliseconds.
                let name = prop_string(devinst, &DEVPKEY_NAME)
                    .or_else(|| prop_string(devinst, &DEVPKEY_Device_FriendlyName))
                    .or_else(|| prop_string(devinst, &DEVPKEY_Device_DeviceDesc))
                    .unwrap_or_else(|| "Unknown device".into());
                overview.problems.push(DeviceProblem {
                    name,
                    class: prop_string(devinst, &DEVPKEY_Device_Class),
                    code: problem.0,
                });
            }
        }
        Ok(overview)
    }

    fn updates(&self) -> Result<UpdateStatus, Error> {
        let paused = Key::hklm(r"SOFTWARE\Microsoft\WindowsUpdate\UpdatePolicy\Settings")
            .map(|k| {
                k.dword("PausedFeatureStatus").unwrap_or(0) != 0
                    || k.dword("PausedQualityStatus").unwrap_or(0) != 0
            })
            .unwrap_or(false);
        let reboot_pending = hklm_key_exists(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired",
        ) || hklm_key_exists(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending",
        );
        let managed_by_policy = Key::hklm(r"SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU")
            .map(|k| k.exists("NoAutoUpdate") || k.exists("AUOptions"))
            .unwrap_or(false);
        Ok(UpdateStatus {
            paused,
            reboot_pending,
            managed_by_policy,
        })
    }
}

fn describe_volume(name: &str) -> Volume {
    let vw = wide(name);
    let vol = PCWSTR(vw.as_ptr());
    let mut pn = vec![0u16; 1024];
    let mut rl = 0u32;
    // SAFETY: `vol` is NUL-terminated; `pn` has 1024 units.
    let _ = unsafe { GetVolumePathNamesForVolumeNameW(vol, Some(&mut pn), &mut rl) };
    let mounts = parse_multi_sz(&pn);
    // SAFETY: `vol` is NUL-terminated.
    let kind = match unsafe { GetDriveTypeW(vol) } {
        2 => VolumeKind::Removable,
        3 => VolumeKind::Fixed,
        4 => VolumeKind::Network,
        5 => VolumeKind::Optical,
        _ => VolumeKind::Other,
    };
    let mut label = vec![0u16; 261];
    let mut fs = vec![0u16; 261];
    // SAFETY: both buffers are valid and sized as given.
    let info =
        unsafe { GetVolumeInformationW(vol, Some(&mut label), None, None, None, Some(&mut fs)) };
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: valid out pointers.
    let space =
        unsafe { GetDiskFreeSpaceExW(vol, Some(&mut avail), Some(&mut total), Some(&mut free)) };
    let removable = matches!(kind, VolumeKind::Removable | VolumeKind::Optical);
    Volume {
        mounts,
        label: from_wide(&label),
        file_system: from_wide(&fs),
        kind,
        total: if space.is_ok() { total } else { 0 },
        // The quota-aware figure, as Explorer shows.
        free: if space.is_ok() { avail } else { 0 },
        no_media: removable && (info.is_err() || space.is_err()),
    }
}

fn prop_string(devinst: u32, key: &DEVPROPKEY) -> Option<String> {
    let mut ty = DEVPROPTYPE(0);
    let mut size = 0u32;
    // SAFETY: size query with no buffer.
    let _ = unsafe { CM_Get_DevNode_PropertyW(devinst, key, &mut ty, None, &mut size, 0) };
    if size == 0 || ty != DEVPROP_TYPE_STRING {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: `buf` has `size` bytes.
    let r = unsafe {
        CM_Get_DevNode_PropertyW(devinst, key, &mut ty, Some(buf.as_mut_ptr()), &mut size, 0)
    };
    if r != CR_SUCCESS {
        return None;
    }
    let w: Vec<u16> = buf
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let s = from_wide(&w);
    (!s.is_empty()).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    // These read the live PC (read-only) and assert shape only: no value from
    // this machine is compared with or printed.

    #[test]
    fn info_has_the_basics() {
        let i = SystemInfoSource.info().unwrap();
        assert!(!i.computer_name.is_empty());
        assert!(i.os.name.starts_with("Windows"));
        assert!(i.os.build.contains(|c: char| c.is_ascii_digit()));
        assert!(i.cpu.logical >= i.cpu.cores && i.cpu.cores >= 1);
        assert!(i.memory.usable > 0);
        assert!(i.uptime_secs < 10 * 365 * 86_400);
    }

    #[test]
    fn volumes_report_space_for_lettered_drives() {
        let v = SystemInfoSource.volumes().unwrap();
        assert!(v.iter().any(|v| !v.mounts.is_empty() && v.total > 0));
        assert!(v.iter().all(|v| v.free <= v.total || v.total == 0));
    }

    #[test]
    fn gpus_skip_the_software_adapter() {
        let g = SystemInfoSource.gpus().unwrap();
        assert!(g.iter().all(|g| g.vendor != "Microsoft"));
    }

    #[test]
    fn devices_and_updates_read_without_error() {
        let d = SystemInfoSource.devices().unwrap();
        assert!(d.present > 0);
        assert!(d.problems.len() <= d.present);
        SystemInfoSource.updates().unwrap();
    }
}
