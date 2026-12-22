//! Sound: output and input devices, volume and mute, the default device, and
//! per-app volume.
//!
//! Volume, mute and per-app volume use documented Core Audio and are
//! per-user. Making a device the default has no documented API (see
//! `policy_config.rs`): [`AudioWrite::supports_set_default`] says whether it
//! is available, and the real backend turns it on only when the owner opts in
//! (see [`super::UNVERIFIED_ENV`]). Everything else here is documented.
//!
//! Volume crosses the API as integer **permille** (0 to 1000), because the
//! undo journal has no floats and the slider needs whole steps anyway.

use crate::Error;
use std::sync::Mutex;

/// Which way the audio flows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flow {
    /// Speakers, headphones: playback.
    Output,
    /// Microphones: recording.
    Input,
}

impl Flow {
    pub const fn id(self) -> &'static str {
        match self {
            Flow::Output => "out",
            Flow::Input => "in",
        }
    }

    pub fn from_id(s: &str) -> Option<Flow> {
        match s {
            "out" => Some(Flow::Output),
            "in" => Some(Flow::Input),
            _ => None,
        }
    }
}

/// The three independent default-device roles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// Games, system sounds and most apps.
    Console,
    /// Music and video.
    Multimedia,
    /// Calls.
    Communications,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Console, Role::Multimedia, Role::Communications];

    pub const fn id(self) -> &'static str {
        match self {
            Role::Console => "console",
            Role::Multimedia => "multimedia",
            Role::Communications => "communications",
        }
    }

    pub fn from_id(s: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.id() == s)
    }
}

/// Which roles a device is the default for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DefaultRoles {
    pub console: bool,
    pub multimedia: bool,
    pub communications: bool,
}

impl DefaultRoles {
    pub fn has(&self, r: Role) -> bool {
        match r {
            Role::Console => self.console,
            Role::Multimedia => self.multimedia,
            Role::Communications => self.communications,
        }
    }

    pub fn set(&mut self, r: Role, on: bool) {
        match r {
            Role::Console => self.console = on,
            Role::Multimedia => self.multimedia = on,
            Role::Communications => self.communications = on,
        }
    }

    /// What Windows calls "the default device": the one apps use unless
    /// they ask for a role.
    pub fn is_default(&self) -> bool {
        self.console || self.multimedia
    }

    /// The roles that are set.
    pub fn roles(&self) -> Vec<Role> {
        Role::ALL.into_iter().filter(|r| self.has(*r)).collect()
    }
}

/// An active audio endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    /// The endpoint id (changes only if the device is reinstalled).
    pub id: String,
    pub name: String,
    pub flow: Flow,
    /// 0 to 1000; `None` if the device has no volume control.
    pub volume: Option<u16>,
    pub muted: bool,
    pub defaults: DefaultRoles,
}

/// One app's audio session on the default output device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioSession {
    /// Windows' session instance identifier; valid while the session lives.
    pub id: String,
    pub name: String,
    pub pid: u32,
    pub system_sounds: bool,
    /// 0 to 1000.
    pub volume: u16,
    pub muted: bool,
    /// Whether the session is playing right now.
    pub active: bool,
}

/// 0.0..=1.0 to 0..=1000.
pub fn volume_to_permille(scalar: f32) -> u16 {
    (scalar.clamp(0.0, 1.0) * 1000.0).round() as u16
}

/// 0..=1000 to 0.0..=1.0 (values above 1000 clamp).
pub fn volume_from_permille(p: u16) -> f32 {
    f32::from(p.min(1000)) / 1000.0
}

/// Reads.
pub trait AudioRead: Send + Sync {
    /// Active outputs then inputs, each group with the default first.
    /// Blocking (about 15 ms per ten devices).
    fn devices(&self) -> Result<Vec<AudioDevice>, Error>;

    /// Sessions on the default output device, system sounds first.
    fn sessions(&self) -> Result<Vec<AudioSession>, Error>;
}

/// Writes. Per-user; no elevation.
pub trait AudioWrite: Send + Sync {
    fn set_volume(&self, device_id: &str, permille: u16) -> Result<(), Error>;
    fn set_mute(&self, device_id: &str, muted: bool) -> Result<(), Error>;
    /// Fails if the session has ended.
    fn set_session_volume(&self, session_id: &str, permille: u16) -> Result<(), Error>;
    fn set_session_mute(&self, session_id: &str, muted: bool) -> Result<(), Error>;

    /// Whether [`AudioWrite::set_default`] works here. Undocumented
    /// interface: the real backend answers true only on opt-in.
    fn supports_set_default(&self) -> bool;

    /// Makes `device_id` the default for `roles` of `flow`.
    fn set_default(&self, device_id: &str, flow: Flow, roles: &[Role]) -> Result<(), Error>;
}

// --- Fake -----------------------------------------------------------------

/// A recorded write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioCall {
    Volume(String, u16),
    Mute(String, bool),
    SessionVolume(String, u16),
    SessionMute(String, bool),
    Default(String, Flow, Vec<Role>),
}

#[derive(Debug)]
struct FakeAudioState {
    devices: Vec<AudioDevice>,
    sessions: Vec<AudioSession>,
    calls: Vec<AudioCall>,
    supports_default: bool,
    fail: bool,
}

/// In-memory devices and sessions (invented names).
#[derive(Debug)]
pub struct FakeAudio {
    state: Mutex<FakeAudioState>,
}

impl FakeAudio {
    /// Two outputs (one default), two inputs, three sessions.
    pub fn with_fixture() -> FakeAudio {
        let dev = |id: &str, name: &str, flow, volume, muted, console| AudioDevice {
            id: id.into(),
            name: name.into(),
            flow,
            volume,
            muted,
            defaults: DefaultRoles {
                console,
                multimedia: console,
                communications: console,
            },
        };
        let sess = |id: &str, name: &str, pid, system, volume, active| AudioSession {
            id: id.into(),
            name: name.into(),
            pid,
            system_sounds: system,
            volume,
            muted: false,
            active,
        };
        FakeAudio {
            state: Mutex::new(FakeAudioState {
                devices: vec![
                    dev(
                        "out-speakers",
                        "Contoso Speakers",
                        Flow::Output,
                        Some(400),
                        false,
                        true,
                    ),
                    dev(
                        "out-headset",
                        "Fabrikam Headset",
                        Flow::Output,
                        Some(750),
                        true,
                        false,
                    ),
                    dev(
                        "in-mic",
                        "Contoso Microphone",
                        Flow::Input,
                        Some(900),
                        false,
                        true,
                    ),
                    dev(
                        "in-webcam",
                        "Northwind Webcam Mic",
                        Flow::Input,
                        None,
                        false,
                        false,
                    ),
                ],
                sessions: vec![
                    sess("s-system", "System sounds", 0, true, 500, false),
                    sess("s-player", "Wingtip Player", 4100, false, 800, true),
                    sess("s-browser", "Adventure Browser", 5200, false, 1000, false),
                ],
                calls: Vec::new(),
                supports_default: true,
                fail: false,
            }),
        }
    }

    /// No devices at all (the empty state).
    pub fn empty() -> FakeAudio {
        let f = FakeAudio::with_fixture();
        {
            let mut s = f.lock();
            s.devices.clear();
            s.sessions.clear();
        }
        f
    }

    pub fn set_supports_default(&self, on: bool) {
        self.lock().supports_default = on;
    }

    /// Makes every read and write fail.
    pub fn set_fail(&self, fail: bool) {
        self.lock().fail = fail;
    }

    pub fn calls(&self) -> Vec<AudioCall> {
        self.lock().calls.clone()
    }

    pub fn device(&self, id: &str) -> Option<AudioDevice> {
        self.lock().devices.iter().find(|d| d.id == id).cloned()
    }

    /// Removes a session, as when an app closes.
    pub fn end_session(&self, id: &str) {
        self.lock().sessions.retain(|s| s.id != id);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeAudioState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn fail_check(s: &FakeAudioState) -> Result<(), Error> {
        if s.fail {
            Err(Error::new("use the audio devices", "injected failure"))
        } else {
            Ok(())
        }
    }
}

impl AudioRead for FakeAudio {
    fn devices(&self) -> Result<Vec<AudioDevice>, Error> {
        let s = self.lock();
        FakeAudio::fail_check(&s)?;
        let mut v = s.devices.clone();
        v.sort_by_key(|d| (d.flow == Flow::Input, !d.defaults.is_default()));
        Ok(v)
    }

    fn sessions(&self) -> Result<Vec<AudioSession>, Error> {
        let s = self.lock();
        FakeAudio::fail_check(&s)?;
        Ok(s.sessions.clone())
    }
}

impl AudioWrite for FakeAudio {
    fn set_volume(&self, id: &str, permille: u16) -> Result<(), Error> {
        let mut s = self.lock();
        FakeAudio::fail_check(&s)?;
        let d = s
            .devices
            .iter_mut()
            .find(|d| d.id == id)
            .ok_or_else(|| Error::new("set volume", "the device is gone"))?;
        if d.volume.is_none() {
            return Err(Error::new("set volume", "the device has no volume control"));
        }
        d.volume = Some(permille.min(1000));
        s.calls.push(AudioCall::Volume(id.into(), permille));
        Ok(())
    }

    fn set_mute(&self, id: &str, muted: bool) -> Result<(), Error> {
        let mut s = self.lock();
        FakeAudio::fail_check(&s)?;
        let d = s
            .devices
            .iter_mut()
            .find(|d| d.id == id)
            .ok_or_else(|| Error::new("mute", "the device is gone"))?;
        d.muted = muted;
        s.calls.push(AudioCall::Mute(id.into(), muted));
        Ok(())
    }

    fn set_session_volume(&self, id: &str, permille: u16) -> Result<(), Error> {
        let mut s = self.lock();
        FakeAudio::fail_check(&s)?;
        let x = s
            .sessions
            .iter_mut()
            .find(|x| x.id == id)
            .ok_or_else(|| Error::new("set app volume", "the app stopped playing audio"))?;
        x.volume = permille.min(1000);
        s.calls.push(AudioCall::SessionVolume(id.into(), permille));
        Ok(())
    }

    fn set_session_mute(&self, id: &str, muted: bool) -> Result<(), Error> {
        let mut s = self.lock();
        FakeAudio::fail_check(&s)?;
        let x = s
            .sessions
            .iter_mut()
            .find(|x| x.id == id)
            .ok_or_else(|| Error::new("mute an app", "the app stopped playing audio"))?;
        x.muted = muted;
        s.calls.push(AudioCall::SessionMute(id.into(), muted));
        Ok(())
    }

    fn supports_set_default(&self) -> bool {
        self.lock().supports_default
    }

    fn set_default(&self, id: &str, flow: Flow, roles: &[Role]) -> Result<(), Error> {
        let mut s = self.lock();
        FakeAudio::fail_check(&s)?;
        if !s.supports_default {
            return Err(Error::new("set the default device", "not available"));
        }
        if !s.devices.iter().any(|d| d.id == id && d.flow == flow) {
            return Err(Error::new("set the default device", "no such device"));
        }
        for d in s.devices.iter_mut().filter(|d| d.flow == flow) {
            let is_target = d.id == id;
            for r in roles {
                d.defaults.set(*r, is_target);
            }
        }
        s.calls
            .push(AudioCall::Default(id.into(), flow, roles.to_vec()));
        Ok(())
    }
}

// --- Real -----------------------------------------------------------------

/// The real Core Audio backend. Reads may run live; the write methods are
/// written for review and never run in development.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemAudio;

#[cfg(windows)]
mod real {
    use super::*;
    use crate::startup::reg::{ComGuard, from_wide, wide};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{
        AudioSessionStateActive, DEVICE_STATE_ACTIVE, EDataFlow, ERole, IAudioSessionControl2,
        IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume,
        MMDeviceEnumerator, eCapture, eCommunications, eConsole, eMultimedia, eRender,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::core::{GUID, Interface, PCWSTR, PWSTR};

    /// Marks our own writes so a change callback can ignore its echo.
    const CONTEXT: GUID = GUID::from_u128(0x4f58_1d0e_6a43_4c19_9d1b_0c5b_a7e3_5201);

    fn enumerator() -> Result<IMMDeviceEnumerator, Error> {
        // SAFETY: standard in-proc COM creation on a thread initialised by
        // the caller's `ComGuard`.
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| Error::win("open the audio device list", e))
    }

    fn take_string(p: PWSTR) -> String {
        if p.is_null() {
            return String::new();
        }
        // SAFETY: `p` is a NUL-terminated string allocated by COM for us.
        let s = unsafe { p.to_string() }.unwrap_or_default();
        // SAFETY: COM allocated `p` with CoTaskMemAlloc and we own it.
        unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
        s
    }

    fn friendly_name(d: &IMMDevice) -> String {
        // SAFETY: plain property-store reads on a live device; the returned
        // string is freed by `take_string`.
        unsafe {
            let Ok(store) = d.OpenPropertyStore(STGM_READ) else {
                return String::new();
            };
            let Ok(v) = store.GetValue(&PKEY_Device_FriendlyName) else {
                return String::new();
            };
            PropVariantToStringAlloc(&v as *const _)
                .map(take_string)
                .unwrap_or_default()
        }
    }

    fn device_id(d: &IMMDevice) -> String {
        // SAFETY: GetId returns a CoTaskMem string we free in `take_string`.
        unsafe { d.GetId() }.map(take_string).unwrap_or_default()
    }

    fn volume_of(d: &IMMDevice) -> (Option<u16>, bool) {
        // SAFETY: activating and reading an endpoint volume interface.
        unsafe {
            match d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                Ok(v) => (
                    v.GetMasterVolumeLevelScalar().ok().map(volume_to_permille),
                    v.GetMute().map(|b| b.as_bool()).unwrap_or(false),
                ),
                Err(_) => (None, false),
            }
        }
    }

    fn by_id(e: &IMMDeviceEnumerator, id: &str) -> Result<IMMDevice, Error> {
        let w = wide(id);
        // SAFETY: `w` is NUL-terminated and outlives the call.
        unsafe { e.GetDevice(PCWSTR(w.as_ptr())) }
            .map_err(|e| Error::win("find the audio device", e))
    }

    fn default_id(e: &IMMDeviceEnumerator, flow: EDataFlow, role: ERole) -> Option<String> {
        // SAFETY: plain query on a live enumerator.
        unsafe { e.GetDefaultAudioEndpoint(flow, role) }
            .ok()
            .map(|d| device_id(&d))
    }

    fn list(e: &IMMDeviceEnumerator, flow: Flow) -> Result<Vec<AudioDevice>, Error> {
        let (ed, f) = match flow {
            Flow::Output => (eRender, Flow::Output),
            Flow::Input => (eCapture, Flow::Input),
        };
        let defaults = [
            default_id(e, ed, eConsole),
            default_id(e, ed, eMultimedia),
            default_id(e, ed, eCommunications),
        ];
        // SAFETY: enumeration of active endpoints; every returned interface
        // is released when dropped at the end of its iteration.
        let coll = unsafe { e.EnumAudioEndpoints(ed, DEVICE_STATE_ACTIVE) }
            .map_err(|e| Error::win("list audio devices", e))?;
        // SAFETY: as above.
        let n = unsafe { coll.GetCount() }.unwrap_or(0);
        let mut out = Vec::new();
        for i in 0..n {
            // SAFETY: `i < GetCount()`.
            let Ok(d) = (unsafe { coll.Item(i) }) else {
                continue;
            };
            let id = device_id(&d);
            let (volume, muted) = volume_of(&d);
            let is = |ix: usize| defaults[ix].as_deref() == Some(id.as_str());
            out.push(AudioDevice {
                name: friendly_name(&d),
                flow: f,
                volume,
                muted,
                defaults: DefaultRoles {
                    console: is(0),
                    multimedia: is(1),
                    communications: is(2),
                },
                id,
            });
        }
        out.sort_by_key(|d| !d.defaults.is_default());
        Ok(out)
    }

    fn process_name(pid: u32) -> Option<String> {
        // SAFETY: opens a limited-query handle, reads the image path into a
        // local buffer, and always closes the handle.
        unsafe {
            let h: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 520];
            let mut len = buf.len() as u32;
            let r = QueryFullProcessImageNameW(
                h,
                PROCESS_NAME_FORMAT(0),
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            );
            let _ = CloseHandle(h);
            r.ok()?;
            let path = from_wide(&buf[..len as usize]);
            let file = path.rsplit(['\\', '/']).next()?.to_string();
            Some(
                file.strip_suffix(".exe")
                    .or_else(|| file.strip_suffix(".EXE"))
                    .unwrap_or(&file)
                    .to_string(),
            )
        }
    }

    struct SessionHandle {
        control: IAudioSessionControl2,
        volume: ISimpleAudioVolume,
    }

    /// Every session on the default output device.
    fn session_handles(e: &IMMDeviceEnumerator) -> Result<Vec<SessionHandle>, Error> {
        // SAFETY: documented session enumeration on the default endpoint.
        unsafe {
            let dev = e
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| Error::win("find the default output", e))?;
            let mgr = dev
                .Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
                .map_err(|e| Error::win("open the audio sessions", e))?;
            let en = mgr
                .GetSessionEnumerator()
                .map_err(|e| Error::win("list audio sessions", e))?;
            let n = en.GetCount().unwrap_or(0);
            let mut out = Vec::new();
            for i in 0..n {
                let Ok(c) = en.GetSession(i) else { continue };
                let (Ok(control), Ok(volume)) = (
                    c.cast::<IAudioSessionControl2>(),
                    c.cast::<ISimpleAudioVolume>(),
                ) else {
                    continue;
                };
                out.push(SessionHandle { control, volume });
            }
            Ok(out)
        }
    }

    fn session_id(h: &SessionHandle) -> String {
        // SAFETY: returns a CoTaskMem string freed by `take_string`.
        unsafe { h.control.GetSessionInstanceIdentifier() }
            .map(take_string)
            .unwrap_or_default()
    }

    impl AudioRead for SystemAudio {
        fn devices(&self) -> Result<Vec<AudioDevice>, Error> {
            let _com = ComGuard::new();
            let e = enumerator()?;
            let mut all = list(&e, Flow::Output)?;
            all.extend(list(&e, Flow::Input)?);
            Ok(all)
        }

        fn sessions(&self) -> Result<Vec<AudioSession>, Error> {
            let _com = ComGuard::new();
            let e = enumerator()?;
            let mut out = Vec::new();
            for h in session_handles(&e)? {
                // SAFETY: reads on live session interfaces.
                let (pid, system, state, display, vol, muted) = unsafe {
                    (
                        h.control.GetProcessId().unwrap_or(0),
                        h.control.IsSystemSoundsSession().is_ok()
                            && h.control.IsSystemSoundsSession().0 == 0,
                        h.control.GetState().ok(),
                        h.control
                            .GetDisplayName()
                            .map(take_string)
                            .unwrap_or_default(),
                        h.volume.GetMasterVolume().unwrap_or(1.0),
                        h.volume.GetMute().map(|b| b.as_bool()).unwrap_or(false),
                    )
                };
                let name = if system {
                    "System sounds".to_string()
                } else if !display.is_empty() && !display.starts_with('@') {
                    display
                } else {
                    process_name(pid).unwrap_or_else(|| format!("Process {pid}"))
                };
                out.push(AudioSession {
                    id: session_id(&h),
                    name,
                    pid,
                    system_sounds: system,
                    volume: volume_to_permille(vol),
                    muted,
                    active: state == Some(AudioSessionStateActive),
                });
            }
            out.sort_by_key(|s| (!s.system_sounds, s.name.to_lowercase()));
            Ok(out)
        }
    }

    impl AudioWrite for SystemAudio {
        fn set_volume(&self, device_id: &str, permille: u16) -> Result<(), Error> {
            let _com = ComGuard::new();
            let e = enumerator()?;
            let d = by_id(&e, device_id)?;
            // SAFETY: documented endpoint-volume write with our own event
            // context GUID, which outlives the call.
            unsafe {
                let v = d
                    .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
                    .map_err(|e| Error::win("open the volume control", e))?;
                v.SetMasterVolumeLevelScalar(volume_from_permille(permille), &CONTEXT)
            }
            .map_err(|e| Error::win("set the volume", e))
        }

        fn set_mute(&self, device_id: &str, muted: bool) -> Result<(), Error> {
            let _com = ComGuard::new();
            let e = enumerator()?;
            let d = by_id(&e, device_id)?;
            // SAFETY: as in `set_volume`.
            unsafe {
                let v = d
                    .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
                    .map_err(|e| Error::win("open the volume control", e))?;
                v.SetMute(muted, &CONTEXT)
            }
            .map_err(|e| Error::win("mute", e))
        }

        fn set_session_volume(&self, session_id_: &str, permille: u16) -> Result<(), Error> {
            let _com = ComGuard::new();
            let e = enumerator()?;
            let h = session_handles(&e)?
                .into_iter()
                .find(|h| session_id(h) == session_id_)
                .ok_or_else(|| Error::new("set app volume", "the app stopped playing audio"))?;
            // SAFETY: documented session-volume write with our context GUID.
            unsafe {
                h.volume
                    .SetMasterVolume(volume_from_permille(permille), &CONTEXT)
            }
            .map_err(|e| Error::win("set app volume", e))
        }

        fn set_session_mute(&self, session_id_: &str, muted: bool) -> Result<(), Error> {
            let _com = ComGuard::new();
            let e = enumerator()?;
            let h = session_handles(&e)?
                .into_iter()
                .find(|h| session_id(h) == session_id_)
                .ok_or_else(|| Error::new("mute an app", "the app stopped playing audio"))?;
            // SAFETY: as in `set_session_volume`.
            unsafe { h.volume.SetMute(muted, &CONTEXT) }.map_err(|e| Error::win("mute an app", e))
        }

        fn supports_set_default(&self) -> bool {
            super::super::Unverified::AudioDefault.enabled()
        }

        fn set_default(&self, device_id: &str, flow: Flow, roles: &[Role]) -> Result<(), Error> {
            if !self.supports_set_default() {
                return Err(Error::new(
                    "set the default device",
                    "not enabled on this PC",
                ));
            }
            let _com = ComGuard::new();
            let e = enumerator()?;
            // Re-check the target exists and has the right direction before
            // handing its id to the undocumented call.
            let ed = match flow {
                Flow::Output => eRender,
                Flow::Input => eCapture,
            };
            if !list(&e, flow)?.iter().any(|d| d.id == device_id) {
                return Err(Error::new("set the default device", "no such device"));
            }
            let _ = ed;
            let roles: Vec<ERole> = roles
                .iter()
                .map(|r| match r {
                    Role::Console => eConsole,
                    Role::Multimedia => eMultimedia,
                    Role::Communications => eCommunications,
                })
                .collect();
            super::super::policy_config::set_default_endpoint(device_id, &roles)?;
            // Windows can silently refuse: read it back.
            let now = list(&e, flow)?;
            let ok = now.iter().any(|d| {
                d.id == device_id
                    && roles.iter().all(|r| {
                        d.defaults.has(match *r {
                            x if x == eConsole => Role::Console,
                            x if x == eMultimedia => Role::Multimedia,
                            _ => Role::Communications,
                        })
                    })
            });
            if ok {
                Ok(())
            } else {
                Err(Error::new(
                    "set the default device",
                    "Windows did not accept the change",
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permille_round_trip_and_clamping() {
        assert_eq!(volume_to_permille(0.0), 0);
        assert_eq!(volume_to_permille(1.0), 1000);
        assert_eq!(volume_to_permille(0.4), 400);
        assert_eq!(volume_to_permille(0.3333), 333);
        assert_eq!(volume_to_permille(1.7), 1000);
        assert_eq!(volume_to_permille(-0.2), 0);
        assert_eq!(volume_from_permille(250), 0.25);
        assert_eq!(volume_from_permille(5000), 1.0);
        for p in 0..=1000u16 {
            assert_eq!(volume_to_permille(volume_from_permille(p)), p);
        }
    }

    #[test]
    fn ids_round_trip() {
        for r in Role::ALL {
            assert_eq!(Role::from_id(r.id()), Some(r));
        }
        for f in [Flow::Output, Flow::Input] {
            assert_eq!(Flow::from_id(f.id()), Some(f));
        }
        assert_eq!(Role::from_id("x"), None);
    }

    #[test]
    fn default_roles_helpers() {
        let mut d = DefaultRoles::default();
        assert!(!d.is_default());
        d.set(Role::Communications, true);
        assert!(!d.is_default(), "communications alone is not the default");
        d.set(Role::Console, true);
        assert!(d.is_default());
        assert_eq!(d.roles(), [Role::Console, Role::Communications]);
    }

    #[test]
    fn fake_lists_defaults_first_and_outputs_before_inputs() {
        let f = FakeAudio::with_fixture();
        let d = f.devices().unwrap();
        assert_eq!(d.len(), 4);
        assert!(d[0].defaults.is_default() && d[0].flow == Flow::Output);
        assert_eq!(d[2].flow, Flow::Input);
        assert!(d[2].defaults.is_default());
        assert!(d[3].volume.is_none());
    }

    #[test]
    fn fake_volume_mute_and_session_writes() {
        let f = FakeAudio::with_fixture();
        f.set_volume("out-speakers", 650).unwrap();
        f.set_mute("out-speakers", true).unwrap();
        let d = f.device("out-speakers").unwrap();
        assert_eq!((d.volume, d.muted), (Some(650), true));
        assert!(f.set_volume("in-webcam", 10).is_err(), "no volume control");
        assert!(f.set_volume("nope", 10).is_err());
        f.set_session_volume("s-player", 300).unwrap();
        assert_eq!(
            f.sessions()
                .unwrap()
                .iter()
                .find(|s| s.id == "s-player")
                .unwrap()
                .volume,
            300
        );
        f.end_session("s-player");
        assert!(f.set_session_volume("s-player", 1).is_err());
        assert_eq!(f.calls().len(), 3);
    }

    #[test]
    fn fake_default_moves_only_the_named_roles_of_that_flow() {
        let f = FakeAudio::with_fixture();
        f.set_default(
            "out-headset",
            Flow::Output,
            &[Role::Console, Role::Multimedia],
        )
        .unwrap();
        let hs = f.device("out-headset").unwrap();
        let sp = f.device("out-speakers").unwrap();
        assert!(hs.defaults.is_default() && !hs.defaults.communications);
        assert!(!sp.defaults.console && sp.defaults.communications);
        // Inputs untouched.
        assert!(f.device("in-mic").unwrap().defaults.console);
        // The wrong direction is refused.
        assert!(
            f.set_default("in-mic", Flow::Output, &[Role::Console])
                .is_err()
        );
        f.set_supports_default(false);
        assert!(!f.supports_set_default());
        assert!(
            f.set_default("out-speakers", Flow::Output, &[Role::Console])
                .is_err()
        );
    }

    #[test]
    fn failures_surface_as_errors() {
        let f = FakeAudio::with_fixture();
        f.set_fail(true);
        assert!(f.devices().is_err());
        assert!(f.sessions().is_err());
        assert!(f.set_mute("out-speakers", true).is_err());
        assert!(f.calls().is_empty());
    }
}
