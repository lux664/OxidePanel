//! Printers: the list with status, and the default printer.
//!
//! The list comes from `EnumPrintersW` level 4 (names and attributes, about
//! a millisecond) plus level 2 for local queues (status and job count, still
//! served from the spooler's cache, it does not contact the printer). The
//! default printer is read from the per-user `Device` registry value because
//! `GetDefaultPrinterW` takes 65 to 255 ms.
//!
//! Before any enumeration the real backend asks the service manager (query
//! only) whether the Print Spooler runs: enumerating with a stopped spooler
//! would start it, and a read must not change the machine.
//!
//! The one write is "make this my default printer": it sets
//! `LegacyDefaultPrinterMode` to 1 (otherwise Windows moves the default to
//! the printer used last) and calls `SetDefaultPrinterW`. Both are per-user.
//! Adding and removing printers is left to Windows.

use crate::Error;
use std::sync::Mutex;

/// What a printer is doing, in words a person uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrinterStatus {
    Ready,
    Printing,
    Paused,
    Offline,
    /// Paper jam, out of paper, out of toner, door open and the like.
    NeedsAttention,
    Error,
}

impl PrinterStatus {
    pub const fn label(self) -> &'static str {
        match self {
            PrinterStatus::Ready => "Ready",
            PrinterStatus::Printing => "Printing",
            PrinterStatus::Paused => "Paused",
            PrinterStatus::Offline => "Offline",
            PrinterStatus::NeedsAttention => "Needs attention",
            PrinterStatus::Error => "Error",
        }
    }
}

const ATTR_NETWORK: u32 = 0x10;
const ATTR_WORK_OFFLINE: u32 = 0x400;

const ST_PAUSED: u32 = 0x1;
const ST_ERROR: u32 = 0x2;
const ST_ATTENTION: u32 = 0x8 // paper jam
    | 0x10 // paper out
    | 0x40 // paper problem
    | 0x800 // output bin full
    | 0x40000 // no toner
    | 0x100000 // user intervention
    | 0x200000 // out of memory
    | 0x400000; // door open
const ST_OFFLINE: u32 = 0x80 | 0x1000 | 0x800000; // offline, not available, server unknown
const ST_PRINTING: u32 = 0x400 | 0x4000 | 0x200 | 0x100; // printing, processing, busy, I/O active

/// Maps the spooler's status bits and the printer's attributes. Order
/// matters: the most limiting state wins.
pub fn status_from_flags(status: u32, attributes: u32) -> PrinterStatus {
    if status & ST_OFFLINE != 0 || attributes & ATTR_WORK_OFFLINE != 0 {
        PrinterStatus::Offline
    } else if status & ST_ERROR != 0 {
        PrinterStatus::Error
    } else if status & ST_ATTENTION != 0 {
        PrinterStatus::NeedsAttention
    } else if status & ST_PAUSED != 0 {
        PrinterStatus::Paused
    } else if status & ST_PRINTING != 0 {
        PrinterStatus::Printing
    } else {
        PrinterStatus::Ready
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Printer {
    pub name: String,
    /// Reached over the network (a shared or connected printer).
    pub network: bool,
    pub status: PrinterStatus,
    /// Jobs waiting in its queue.
    pub jobs: u32,
}

/// The Print Spooler service, as far as a query-only look can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spooler {
    Running,
    /// Stopped or starting: the list is not read so that nothing starts it.
    NotRunning,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintersState {
    pub spooler: Spooler,
    pub printers: Vec<Printer>,
    pub default: Option<String>,
    /// "Let Windows manage my default printer" is on: Windows moves the
    /// default to the last printer used.
    pub windows_managed: bool,
}

pub trait PrinterRead: Send + Sync {
    fn state(&self) -> Result<PrintersState, Error>;
}

pub trait PrinterWrite: Send + Sync {
    /// Makes `name` the default printer and turns "let Windows manage my
    /// default" off so that the choice stays.
    fn set_default(&self, name: &str) -> Result<(), Error>;
    /// Undo: puts the previous default back (`None` leaves none set) and
    /// restores the previous "let Windows manage" mode.
    fn restore(&self, default: Option<&str>, windows_managed: bool) -> Result<(), Error>;
}

/// The journal's text for a default-printer state: `1:name` or `0:name`
/// (`managed:name`, the name empty when there is none).
pub fn encode_default(default: Option<&str>, windows_managed: bool) -> String {
    format!("{}:{}", u8::from(windows_managed), default.unwrap_or(""))
}

pub fn decode_default(s: &str) -> Option<(Option<String>, bool)> {
    let (m, name) = s.split_once(':')?;
    let managed = match m {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    Some(((!name.is_empty()).then(|| name.to_string()), managed))
}

// --- Fake ------------------------------------------------------------------

struct FakeInner {
    state: PrintersState,
    fail_reads: bool,
    fail_writes: bool,
    writes: Vec<String>,
}

/// An in-memory set of invented printers.
pub struct FakePrinters {
    inner: Mutex<FakeInner>,
}

impl FakePrinters {
    /// Three printers: a local laser (the default), a network printer that is
    /// offline, and a PDF printer. "Let Windows manage my default" is on.
    pub fn with_fixture() -> FakePrinters {
        let p = |name: &str, network, status, jobs| Printer {
            name: name.into(),
            network,
            status,
            jobs,
        };
        FakePrinters {
            inner: Mutex::new(FakeInner {
                state: PrintersState {
                    spooler: Spooler::Running,
                    printers: vec![
                        p("Contoso LaserJet 400", false, PrinterStatus::Ready, 0),
                        p("Fabrikam Office Printer", true, PrinterStatus::Offline, 2),
                        p("Print to PDF", false, PrinterStatus::Ready, 0),
                    ],
                    default: Some("Contoso LaserJet 400".into()),
                    windows_managed: true,
                },
                fail_reads: false,
                fail_writes: false,
                writes: Vec::new(),
            }),
        }
    }

    pub fn empty() -> FakePrinters {
        let f = FakePrinters::with_fixture();
        {
            let mut i = f.inner.lock().unwrap();
            i.state.printers.clear();
            i.state.default = None;
        }
        f
    }

    pub fn set_spooler(&self, s: Spooler) {
        self.inner.lock().unwrap().state.spooler = s;
    }

    pub fn set_fail_reads(&self, fail: bool) {
        self.inner.lock().unwrap().fail_reads = fail;
    }

    pub fn set_fail_writes(&self, fail: bool) {
        self.inner.lock().unwrap().fail_writes = fail;
    }

    /// Every write, in order: `default:<name>` or `restore:<managed>:<name>`.
    pub fn writes(&self) -> Vec<String> {
        self.inner.lock().unwrap().writes.clone()
    }

    pub fn snapshot(&self) -> PrintersState {
        self.inner.lock().unwrap().state.clone()
    }
}

impl PrinterRead for FakePrinters {
    fn state(&self) -> Result<PrintersState, Error> {
        let i = self.inner.lock().unwrap();
        if i.fail_reads {
            return Err(Error::new("read printers", "the spooler did not answer"));
        }
        Ok(i.state.clone())
    }
}

impl PrinterWrite for FakePrinters {
    fn set_default(&self, name: &str) -> Result<(), Error> {
        let mut i = self.inner.lock().unwrap();
        if i.fail_writes {
            return Err(Error::new("set the default printer", "refused"));
        }
        if !i.state.printers.iter().any(|p| p.name == name) {
            return Err(Error::new("set the default printer", "no such printer"));
        }
        i.writes.push(format!("default:{name}"));
        i.state.default = Some(name.to_string());
        i.state.windows_managed = false;
        Ok(())
    }

    fn restore(&self, default: Option<&str>, windows_managed: bool) -> Result<(), Error> {
        let mut i = self.inner.lock().unwrap();
        if i.fail_writes {
            return Err(Error::new("restore the default printer", "refused"));
        }
        if let Some(n) = default
            && !i.state.printers.iter().any(|p| p.name == n)
        {
            return Err(Error::new("restore the default printer", "no such printer"));
        }
        i.writes.push(format!(
            "restore:{}:{}",
            u8::from(windows_managed),
            default.unwrap_or("")
        ));
        i.state.default = default.map(str::to_string);
        i.state.windows_managed = windows_managed;
        Ok(())
    }
}

// --- Real ------------------------------------------------------------------

/// The real printers. Reads are safe to run live; the write is for review and
/// is never run in development.
#[cfg(windows)]
pub struct SystemPrinters;

/// Parses `Device` (`"<name>,winspool,Ne00:"`): the name is before the first
/// comma.
pub fn parse_device_value(v: &str) -> Option<String> {
    let name = v.split(',').next()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(windows)]
mod real {
    use super::*;
    use crate::startup::reg::{Key, from_wide, wide};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::Graphics::Printing::{
        EnumPrintersW, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_INFO_2W,
        PRINTER_INFO_4W, SetDefaultPrinterW,
    };
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_DWORD, RegSetKeyValueW};
    use windows::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_MANAGER_CONNECT,
        SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
    };
    use windows::core::{PCWSTR, PWSTR};

    const WINDOWS_KEY: &str = r"Software\Microsoft\Windows NT\CurrentVersion\Windows";

    fn spooler() -> Spooler {
        // SAFETY: query-only service manager calls on handles that are closed
        // below; the status struct is a valid out pointer.
        unsafe {
            let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
                return Spooler::NotRunning;
            };
            let name = wide("Spooler");
            let mut running = false;
            if let Ok(svc) = OpenServiceW(scm, PCWSTR(name.as_ptr()), SERVICE_QUERY_STATUS) {
                let mut st = SERVICE_STATUS::default();
                if QueryServiceStatus(svc, &mut st).is_ok() {
                    running = st.dwCurrentState == SERVICE_RUNNING;
                }
                let _ = CloseServiceHandle(svc);
            }
            let _ = CloseServiceHandle(scm);
            if running {
                Spooler::Running
            } else {
                Spooler::NotRunning
            }
        }
    }

    /// Two-call `EnumPrintersW`. The buffer is 8-byte aligned because the
    /// info structs hold pointers.
    fn enumerate(flags: u32, level: u32) -> Result<(Vec<u64>, u32), Error> {
        let mut needed = 0u32;
        let mut returned = 0u32;
        // SAFETY: the first call only asks for the size; null buffer.
        let _ = unsafe {
            EnumPrintersW(
                flags,
                PCWSTR::null(),
                level,
                None,
                &mut needed,
                &mut returned,
            )
        };
        if needed == 0 {
            return Ok((Vec::new(), 0));
        }
        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        // SAFETY: `buf` is at least `needed` bytes; the slice length is given
        // in bytes of that same allocation.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), needed as usize)
        };
        // SAFETY: valid buffer and out pointers.
        unsafe {
            EnumPrintersW(
                flags,
                PCWSTR::null(),
                level,
                Some(bytes),
                &mut needed,
                &mut returned,
            )
        }
        .map_err(|e| Error::win("list printers", e))?;
        Ok((buf, returned))
    }

    fn pwstr(p: PWSTR) -> String {
        if p.is_null() {
            return String::new();
        }
        // SAFETY: the spooler fills NUL-terminated strings inside `buf`.
        from_wide(unsafe { p.as_wide() })
    }

    fn default_name() -> Option<String> {
        let k = Key::open(HKEY_CURRENT_USER, WINDOWS_KEY, 0).ok()?;
        parse_device_value(&k.get_string("Device")?)
    }

    fn windows_managed() -> bool {
        // Absent means Windows manages it (the default since Windows 10).
        Key::open(HKEY_CURRENT_USER, WINDOWS_KEY, 0)
            .ok()
            .and_then(|k| k.get_dword("LegacyDefaultPrinterMode"))
            != Some(1)
    }

    fn set_mode(legacy: bool) -> Result<(), Error> {
        let sub = wide(WINDOWS_KEY);
        let val = wide("LegacyDefaultPrinterMode");
        let data = u32::from(legacy).to_le_bytes();
        // SAFETY: NUL-terminated names and a 4-byte DWORD that live through
        // the call.
        let r = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                PCWSTR(val.as_ptr()),
                REG_DWORD.0,
                Some(data.as_ptr().cast()),
                4,
            )
        };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(Error::new(
                "set the default printer mode",
                format!("error {}", r.0),
            ))
        }
    }

    impl PrinterRead for SystemPrinters {
        fn state(&self) -> Result<PrintersState, Error> {
            let default = default_name();
            let windows_managed = windows_managed();
            if spooler() != Spooler::Running {
                return Ok(PrintersState {
                    spooler: Spooler::NotRunning,
                    printers: Vec::new(),
                    default,
                    windows_managed,
                });
            }
            let (buf4, n4) = enumerate(PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS, 4)?;
            // SAFETY: the spooler wrote `n4` PRINTER_INFO_4W records at the
            // start of the 8-byte aligned buffer.
            let infos4 = unsafe {
                std::slice::from_raw_parts(buf4.as_ptr().cast::<PRINTER_INFO_4W>(), n4 as usize)
            };
            // Status and queue length for local queues.
            let (buf2, n2) = enumerate(PRINTER_ENUM_LOCAL, 2).unwrap_or((Vec::new(), 0));
            // SAFETY: as above, for PRINTER_INFO_2W.
            let infos2 = unsafe {
                std::slice::from_raw_parts(buf2.as_ptr().cast::<PRINTER_INFO_2W>(), n2 as usize)
            };
            let mut printers: Vec<Printer> = infos4
                .iter()
                .map(|i| {
                    let name = pwstr(i.pPrinterName);
                    let (status, jobs) = infos2
                        .iter()
                        .find(|j| pwstr(j.pPrinterName) == name)
                        .map(|j| (j.Status, j.cJobs))
                        .unwrap_or((0, 0));
                    Printer {
                        network: i.Attributes & ATTR_NETWORK != 0,
                        status: status_from_flags(status, i.Attributes),
                        jobs,
                        name,
                    }
                })
                .collect();
            printers.sort_by_key(|p| p.name.to_lowercase());
            Ok(PrintersState {
                spooler: Spooler::Running,
                printers,
                default,
                windows_managed,
            })
        }
    }

    impl PrinterWrite for SystemPrinters {
        fn set_default(&self, name: &str) -> Result<(), Error> {
            set_mode(true)?;
            let n = wide(name);
            // SAFETY: NUL-terminated name that outlives the call.
            let ok = unsafe { SetDefaultPrinterW(PCWSTR(n.as_ptr())) };
            if ok.as_bool() {
                Ok(())
            } else {
                Err(Error::new(
                    "set the default printer",
                    windows::core::Error::from_thread().message(),
                ))
            }
        }

        fn restore(&self, default: Option<&str>, windows_managed: bool) -> Result<(), Error> {
            if let Some(name) = default {
                // Pin the previous default first, whatever mode follows.
                self.set_default(name)?;
            }
            set_mode(!windows_managed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_flags_map_to_the_most_limiting_state() {
        assert_eq!(status_from_flags(0, 0), PrinterStatus::Ready);
        assert_eq!(status_from_flags(0x1, 0), PrinterStatus::Paused);
        assert_eq!(status_from_flags(0x400, 0), PrinterStatus::Printing);
        assert_eq!(status_from_flags(0x10, 0), PrinterStatus::NeedsAttention);
        assert_eq!(status_from_flags(0x2, 0), PrinterStatus::Error);
        assert_eq!(status_from_flags(0, 0x400), PrinterStatus::Offline);
        // Offline beats paused and printing.
        assert_eq!(
            status_from_flags(0x80 | 0x1 | 0x400, 0),
            PrinterStatus::Offline
        );
    }

    #[test]
    fn the_device_value_gives_the_default_name() {
        assert_eq!(
            parse_device_value("Contoso LaserJet 400,winspool,Ne00:").as_deref(),
            Some("Contoso LaserJet 400")
        );
        assert_eq!(parse_device_value(""), None);
        assert_eq!(parse_device_value(",winspool"), None);
    }

    #[test]
    fn journal_text_round_trips() {
        for (d, m) in [(Some("A, B"), true), (None, false), (Some("X"), false)] {
            let s = encode_default(d, m);
            assert_eq!(decode_default(&s), Some((d.map(str::to_string), m)));
        }
        assert_eq!(decode_default("2:x"), None);
        assert_eq!(decode_default("nonsense"), None);
    }

    #[test]
    fn the_fake_turns_off_windows_management_when_a_default_is_chosen() {
        let f = FakePrinters::with_fixture();
        assert!(f.state().unwrap().windows_managed);
        f.set_default("Print to PDF").unwrap();
        let s = f.state().unwrap();
        assert_eq!(s.default.as_deref(), Some("Print to PDF"));
        assert!(!s.windows_managed);
        f.restore(Some("Contoso LaserJet 400"), true).unwrap();
        let s = f.state().unwrap();
        assert_eq!(s.default.as_deref(), Some("Contoso LaserJet 400"));
        assert!(s.windows_managed);
    }

    #[test]
    fn the_fake_refuses_unknown_printers_and_failed_writes() {
        let f = FakePrinters::with_fixture();
        assert!(f.set_default("Nope").is_err());
        f.set_fail_writes(true);
        assert!(f.set_default("Print to PDF").is_err());
        assert!(f.writes().is_empty());
    }
}
