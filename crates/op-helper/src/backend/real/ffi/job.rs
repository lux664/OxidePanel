//! LOCAL SHIM (`Win32_System_JobObjects`): a job object that kills its
//! processes when its last handle closes. See the module above.

use std::ffi::c_void;
use windows::Win32::Foundation::HANDLE;
use windows::core::{BOOL, PCWSTR};

/// `JOBOBJECTINFOCLASS::JobObjectExtendedLimitInformation`.
pub const JobObjectExtendedLimitInformation: i32 = 9;
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
pub const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct JOBOBJECT_BASIC_LIMIT_INFORMATION {
    pub PerProcessUserTimeLimit: i64,
    pub PerJobUserTimeLimit: i64,
    pub LimitFlags: u32,
    pub MinimumWorkingSetSize: usize,
    pub MaximumWorkingSetSize: usize,
    pub ActiveProcessLimit: u32,
    pub Affinity: usize,
    pub PriorityClass: u32,
    pub SchedulingClass: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct IO_COUNTERS {
    pub ReadOperationCount: u64,
    pub WriteOperationCount: u64,
    pub OtherOperationCount: u64,
    pub ReadTransferCount: u64,
    pub WriteTransferCount: u64,
    pub OtherTransferCount: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
    pub BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION,
    pub IoInfo: IO_COUNTERS,
    pub ProcessMemoryLimit: usize,
    pub JobMemoryLimit: usize,
    pub PeakProcessMemoryUsed: usize,
    pub PeakJobMemoryUsed: usize,
}

windows::core::link!("kernel32.dll" "system" fn CreateJobObjectW(lpjobattributes : *const c_void, lpname : PCWSTR) -> HANDLE);
windows::core::link!("kernel32.dll" "system" fn SetInformationJobObject(hjob : HANDLE, jobobjectinformationclass : i32, lpjobobjectinformation : *const c_void, cbjobobjectinformationlength : u32) -> BOOL);
windows::core::link!("kernel32.dll" "system" fn AssignProcessToJobObject(hjob : HANDLE, hprocess : HANDLE) -> BOOL);

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn layout_matches_the_sdk() {
        assert_eq!(size_of::<JOBOBJECT_BASIC_LIMIT_INFORMATION>(), 64);
        assert_eq!(
            std::mem::offset_of!(JOBOBJECT_BASIC_LIMIT_INFORMATION, LimitFlags),
            16
        );
        assert_eq!(size_of::<IO_COUNTERS>(), 48);
        assert_eq!(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>(), 144);
    }

    /// Live, harmless: a job object of this process's own, with no process
    /// in it, accepts the kill-on-close limit in this layout, then closes.
    #[test]
    fn a_kill_on_close_job_can_be_made() {
        // SAFETY: no attributes, no name.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), PCWSTR::null()) };
        assert!(!job.is_invalid() && !job.0.is_null());
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: a valid job handle and a structure of the stated size.
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        assert!(ok.as_bool());
        // SAFETY: closes the handle made above, once.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(job);
        }
    }
}
