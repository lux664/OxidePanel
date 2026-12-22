//! The real pipe server against the real client, unelevated.
//!
//! `harness = false`: this binary is its own runner. With no role in the
//! environment it runs every scenario below; scenarios that need a second
//! process re-run this same executable with `OXP_CHANNEL_ROLE` set, started
//! with `CREATE_NO_WINDOW` so nothing appears on screen. The server always
//! uses the fake backends and an in-memory journal: nothing here touches
//! real system state, and nothing is elevated.

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    imp::main()
}

#[cfg(windows)]
mod imp {
    use std::net::{IpAddr, Ipv4Addr};
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Child, Command, ExitCode, Stdio};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use op_helper::backend::fake::{self, FakeAdapter, FakeBinaries, FakeClock, SharedFake};
    use op_helper::handler::Handler;
    use op_helper::journal::MemJournal;
    use op_helper::server::{self, Exit, ServerConfig};
    use op_proto::client::{
        ConnectError, HelperProcess, HelperSession, SessionParams, connect, connect_with_version,
    };
    use op_proto::frame::write_frame;
    use op_proto::win::pipe::{Pipe, open_with_flags};
    use op_proto::{
        AdapterGuid, ClientHello, DnsConfig, DnsServer, Guid, IpFamily, MAX_FRAME_LEN, Nonce,
        PROTOCOL_VERSION, Reply, Request, RequestFrame,
    };
    use windows::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const ROLE: &str = "OXP_CHANNEL_ROLE";
    const ENV_PIPE: &str = "OXP_CHANNEL_PIPE";
    const ENV_NONCE: &str = "OXP_CHANNEL_NONCE";
    const ENV_SERVER: &str = "OXP_CHANNEL_SERVER_PID";
    const T: Duration = Duration::from_secs(10);
    const ADAPTER: AdapterGuid = AdapterGuid(Guid([7; 16]));

    type Outcome = Result<(), String>;
    type Scenario = (&'static str, fn() -> Outcome);

    pub fn main() -> ExitCode {
        if let Ok(role) = std::env::var(ROLE) {
            return child(&role);
        }
        let scenarios: &[Scenario] = &[
            ("happy path", happy_path),
            ("wrong nonce", wrong_nonce),
            ("version mismatch", version_mismatch),
            ("oversized frame", oversized_frame),
            ("replayed request id", replayed_id),
            ("second client while connected", second_client),
            ("other process connects first", other_process_first),
            ("wrong client image", wrong_image),
            ("client without identification-level SQOS", no_sqos),
            ("UI exits mid-session", ui_exits_mid_session),
            ("UI exits before connecting", ui_exits_before_connect),
            (
                "abandoned session keeps the process handle",
                abandon_keeps_process,
            ),
            (
                "abandoned while the helper works on a request",
                abandon_during_a_request,
            ),
            ("pipe security descriptor", descriptor),
        ];
        let mut failed = 0;
        for (name, f) in scenarios {
            match f() {
                Ok(()) => eprintln!("channel: {name} ... ok"),
                Err(e) => {
                    failed += 1;
                    eprintln!("channel: {name} ... FAILED: {e}");
                }
            }
        }
        eprintln!(
            "channel: {} passed, {failed} failed",
            scenarios.len() - failed
        );
        if failed == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }

    // ------------------------------------------------------------ setup

    fn machine() -> SharedFake {
        let mut s = fake::FakeSystem::default();
        s.adapters.insert(
            ADAPTER,
            FakeAdapter {
                dns_v4: DnsConfig {
                    servers: vec![DnsServer::plain(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)))],
                },
                ..FakeAdapter::default()
            },
        );
        Arc::new(Mutex::new(s))
    }

    fn setup(ui_pid: u32) -> (SessionParams, ServerConfig) {
        let mut params = SessionParams::generate().expect("own SID");
        params.ui_pid = ui_pid;
        let exe = std::env::current_exe().expect("current exe");
        let mut cfg = ServerConfig::new(
            params.pipe_name.clone(),
            ui_pid,
            params.ui_sid.clone(),
            params.nonce,
            exe,
        );
        cfg.connect_timeout = T;
        (params, cfg)
    }

    /// Runs the server (listen + serve) on a thread over fake backends.
    fn server(cfg: ServerConfig, sys: SharedFake) -> JoinHandle<Exit> {
        thread::spawn(move || {
            let mut h = Handler::new(
                fake::backends(&sys, FakeBinaries::default()),
                Box::new(MemJournal::default()),
                Box::new(FakeClock(1)),
            );
            server::run(&cfg, &mut h)
        })
    }

    fn join(srv: JoinHandle<Exit>) -> Result<Exit, String> {
        srv.join().map_err(|_| "server thread panicked".to_owned())
    }

    fn expect_exit(srv: JoinHandle<Exit>, want: &[Exit]) -> Outcome {
        let got = join(srv)?;
        if want.contains(&got) {
            Ok(())
        } else {
            Err(format!("server exited {got:?}, wanted one of {want:?}"))
        }
    }

    fn own_pid() -> u32 {
        std::process::id()
    }

    fn spawn_child(role: &str, params: &SessionParams, server_pid: u32) -> Result<Child, String> {
        Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .env(ROLE, role)
            .env(ENV_PIPE, &params.pipe_name)
            .env(ENV_NONCE, params.nonce.to_hex())
            .env(ENV_SERVER, server_pid.to_string())
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("spawn: {e}"))
    }

    fn set_dns(servers: Vec<IpAddr>, expected: Vec<IpAddr>) -> Request {
        Request::SetDnsServers {
            adapter: ADAPTER,
            family: IpFamily::V4,
            servers: servers.into_iter().map(DnsServer::plain).collect(),
            expected_current: DnsConfig {
                servers: expected.into_iter().map(DnsServer::plain).collect(),
            },
        }
    }

    fn ip(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    // ------------------------------------------------------------ child roles

    /// A second process acting as (or impersonating) the UI.
    fn child(role: &str) -> ExitCode {
        let code = match child_inner(role) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("channel child {role}: {e}");
                1
            }
        };
        ExitCode::from(code)
    }

    fn child_inner(role: &str) -> Outcome {
        let env = |k: &str| std::env::var(k).map_err(|_| format!("{k} missing"));
        let params = SessionParams {
            pipe_name: env(ENV_PIPE)?,
            nonce: Nonce::from_hex(&env(ENV_NONCE)?).ok_or("bad nonce")?,
            ui_pid: own_pid(),
            ui_sid: op_proto::win::current_user_sid().ok_or("no SID")?,
        };
        let server_pid: u32 = env(ENV_SERVER)?.parse().map_err(|_| "bad pid")?;
        match role {
            // Connect and expect to be refused (we are not the UI the
            // server was started for).
            // The server drops the pipe right after its PID check, so the
            // client may fail at any later step; the server's exit code is
            // the real assertion.
            "intruder" => match connect(&params, server_pid, None, T) {
                Err(_) => Ok(()),
                Ok(_) => Err("an intruder completed the handshake".into()),
            },
            // The genuine UI: one Ping, then vanish without Shutdown.
            "ping-then-exit" => {
                let mut c = connect(&params, server_pid, None, T).map_err(|e| format!("{e:?}"))?;
                match c.request(Request::Ping) {
                    Ok(Ok(Reply::Pong)) => {}
                    other => return Err(format!("ping: {other:?}")),
                }
                std::process::exit(0);
            }
            // The UI dies before it ever connects.
            "exit" => {
                thread::sleep(Duration::from_millis(300));
                Ok(())
            }
            other => Err(format!("unknown role {other}")),
        }
    }

    // ------------------------------------------------------------ scenarios

    fn happy_path() -> Outcome {
        let pid = own_pid();
        let (params, cfg) = setup(pid);
        let sys = machine();
        let srv = server(cfg, sys.clone());
        let mut c = connect(&params, pid, None, T).map_err(|e| format!("connect: {e:?}"))?;
        if c.helper_pid() != pid {
            return Err("wrong helper pid".into());
        }
        match c.request(Request::Ping) {
            Ok(Ok(Reply::Pong)) => {}
            other => return Err(format!("ping: {other:?}")),
        }
        let id = match c.request(set_dns(vec![ip(1, 1, 1, 1)], vec![ip(192, 168, 1, 1)])) {
            Ok(Ok(Reply::Applied { journal_id, .. })) => journal_id,
            other => return Err(format!("set dns: {other:?}")),
        };
        let now = sys.lock().unwrap().adapters[&ADAPTER].dns_v4.clone();
        if now.servers != vec![DnsServer::plain(ip(1, 1, 1, 1))] {
            return Err(format!("fake not changed: {now:?}"));
        }
        // A stale expectation is a per-request error; the session goes on.
        match c.request(set_dns(vec![ip(8, 8, 8, 8)], vec![ip(192, 168, 1, 1)])) {
            Ok(Err(op_proto::HelperError::Conflict { .. })) => {}
            other => return Err(format!("stale request: {other:?}")),
        }
        match c.request(Request::UndoMachineChange { journal_id: id }) {
            Ok(Ok(Reply::Undone { undoes, .. })) if undoes == id => {}
            other => return Err(format!("undo: {other:?}")),
        }
        let now = sys.lock().unwrap().adapters[&ADAPTER].dns_v4.clone();
        if now.servers != vec![DnsServer::plain(ip(192, 168, 1, 1))] {
            return Err(format!("undo did not restore: {now:?}"));
        }
        c.shutdown().map_err(|e| format!("shutdown: {e:?}"))?;
        expect_exit(srv, &[Exit::CleanShutdown])
    }

    fn wrong_nonce() -> Outcome {
        let pid = own_pid();
        let (mut params, cfg) = setup(pid);
        let srv = server(cfg, machine());
        params.nonce.0[0] ^= 0xFF;
        match connect(&params, pid, None, T) {
            Err(ConnectError::Handshake(_)) => {}
            other => return Err(format!("connect: {:?}", other.err())),
        }
        expect_exit(srv, &[Exit::NonceMismatch])
    }

    /// A newer client, a client of version 5 (before machine environment
    /// variables, the redirect and `Requested`), and one of version 4
    /// (before error replies carried their journal record) are all refused
    /// at the hello.
    fn version_mismatch() -> Outcome {
        assert_eq!(PROTOCOL_VERSION, 6);
        for client_version in [PROTOCOL_VERSION + 1, 5, 4] {
            let pid = own_pid();
            let (params, cfg) = setup(pid);
            let srv = server(cfg, machine());
            match connect_with_version(&params, pid, None, T, client_version) {
                Err(ConnectError::VersionMismatch { helper_version })
                    if helper_version == PROTOCOL_VERSION => {}
                other => {
                    return Err(format!("connect v{client_version}: {:?}", other.err()));
                }
            }
            expect_exit(srv, &[Exit::VersionMismatch])?;
        }
        Ok(())
    }

    fn oversized_frame() -> Outcome {
        let pid = own_pid();
        let (params, cfg) = setup(pid);
        let srv = server(cfg, machine());
        let mut c = connect(&params, pid, None, T).map_err(|e| format!("{e:?}"))?;
        let len = u32::try_from(MAX_FRAME_LEN + 1).unwrap_or(u32::MAX);
        c.send_raw_for_tests(&len.to_le_bytes())
            .map_err(|e| format!("{e:?}"))?;
        if !c.expect_closed_for_tests(T) {
            return Err("pipe not closed after an oversized frame".into());
        }
        expect_exit(srv, &[Exit::ProtocolViolation])
    }

    fn replayed_id() -> Outcome {
        let pid = own_pid();
        let (params, cfg) = setup(pid);
        let srv = server(cfg, machine());
        let mut c = connect(&params, pid, None, T).map_err(|e| format!("{e:?}"))?;
        match c.request(Request::Ping) {
            Ok(Ok(Reply::Pong)) => {}
            other => return Err(format!("ping: {other:?}")),
        }
        // Id 1 again.
        let body = op_proto::encode(&RequestFrame {
            id: 1,
            request: Request::Ping,
        })
        .map_err(|e| format!("{e:?}"))?;
        let mut raw = u32::try_from(body.len()).unwrap().to_le_bytes().to_vec();
        raw.extend_from_slice(&body);
        c.send_raw_for_tests(&raw).map_err(|e| format!("{e:?}"))?;
        if !c.expect_closed_for_tests(T) {
            return Err("pipe not closed after a replayed id".into());
        }
        expect_exit(srv, &[Exit::ProtocolViolation])
    }

    fn second_client() -> Outcome {
        let pid = own_pid();
        let (params, cfg) = setup(pid);
        let srv = server(cfg, machine());
        let mut c = connect(&params, pid, None, T).map_err(|e| format!("{e:?}"))?;
        match connect(&params, pid, None, Duration::from_millis(500)) {
            Err(ConnectError::Open { .. }) => {}
            other => return Err(format!("second client: {:?}", other.err())),
        }
        match c.request(Request::Ping) {
            Ok(Ok(Reply::Pong)) => {}
            other => return Err(format!("first client after second: {other:?}")),
        }
        c.shutdown().map_err(|e| format!("{e:?}"))?;
        expect_exit(srv, &[Exit::CleanShutdown])
    }

    fn other_process_first() -> Outcome {
        let pid = own_pid();
        let (params, cfg) = setup(pid);
        let srv = server(cfg, machine());
        let mut child = spawn_child("intruder", &params, pid)?;
        let status = child.wait().map_err(|e| e.to_string())?;
        expect_exit(srv, &[Exit::PeerPidMismatch])?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("intruder child: {status}"))
        }
    }

    fn wrong_image() -> Outcome {
        let pid = own_pid();
        let (params, mut cfg) = setup(pid);
        cfg.expected_ui_image = PathBuf::from(r"C:\Program Files\OxidePanel\oxidepanel.exe");
        let srv = server(cfg, machine());
        if connect(&params, pid, None, T).is_ok() {
            return Err("handshake completed with the wrong image".into());
        }
        expect_exit(srv, &[Exit::PeerImageMismatch])
    }

    fn no_sqos() -> Outcome {
        let pid = own_pid();
        let (params, cfg) = setup(pid);
        let srv = server(cfg, machine());
        // No SECURITY_SQOS_PRESENT: the server could impersonate us fully.
        let h = open_with_flags(&params.pipe_name, FILE_FLAG_OVERLAPPED, T)
            .map_err(|c| format!("open: {c}"))?;
        let mut pipe = Pipe::new(h, None).map_err(|c| format!("pipe: {c}"))?;
        let hello = ClientHello {
            protocol_version: PROTOCOL_VERSION,
            nonce: params.nonce.0,
        };
        write_frame(&mut pipe, &hello.encode(), Some(T)).map_err(|e| format!("{e:?}"))?;
        expect_exit(srv, &[Exit::PeerTokenMismatch])
    }

    fn ui_exits_mid_session() -> Outcome {
        // The child is the UI: the server is configured for its pid, with
        // the pipe name and nonce the child was given.
        let (params, _) = setup(own_pid());
        let mut child = spawn_child("ping-then-exit", &params, own_pid())?;
        let mut cfg = setup(child.id()).1;
        cfg.pipe_name = params.pipe_name.clone();
        cfg.nonce = params.nonce;
        let srv = server(cfg, machine());
        let status = child.wait().map_err(|e| e.to_string())?;
        expect_exit(srv, &[Exit::UiGonePipe, Exit::UiGoneProcess])?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("UI child: {status}"))
        }
    }

    fn ui_exits_before_connect() -> Outcome {
        let (params, _) = setup(own_pid());
        let mut child = spawn_child("exit", &params, own_pid())?;
        let mut cfg = setup(child.id()).1;
        cfg.pipe_name = params.pipe_name.clone();
        let srv = server(cfg, machine());
        let _ = child.wait();
        expect_exit(srv, &[Exit::UiGoneProcess])
    }

    /// The UI gives a session up (`HelperSession::abandon`): the pipe
    /// closes at once, so the server ends with "UI gone", and the caller
    /// keeps a handle that says when the process behind the session has
    /// exited, and with which code. A short-lived child (no window) stands
    /// in for the helper process; nothing is ended by force.
    fn abandon_keeps_process() -> Outcome {
        let pid = own_pid();
        let (params, cfg) = setup(pid);
        let srv = server(cfg, machine());
        let mut client = connect(&params, pid, None, T).map_err(|e| format!("connect: {e:?}"))?;
        match client.request(Request::Ping) {
            Ok(Ok(Reply::Pong)) => {}
            other => return Err(format!("ping: {other:?}")),
        }
        let mut child = spawn_child("exit", &params, pid)?;
        let process = HelperProcess::open_for_tests(child.id()).ok_or("open child")?;
        let kept = HelperSession { client, process }.abandon();
        expect_exit(srv, &[Exit::UiGonePipe])?;
        if kept.pid() != child.id() {
            return Err("kept handle names another process".into());
        }
        if !kept.wait_exit(T) {
            return Err("the kept handle never saw the process exit".into());
        }
        let _ = child.wait();
        match kept.exit_code() {
            Some(0) => Ok(()),
            other => Err(format!("exit code {other:?}")),
        }
    }

    /// The UI gives a session up while the helper is still working on a
    /// request it already read (the case one journal writer guards
    /// against): `abandon` returns at once without waiting for the helper,
    /// the helper finishes that request, then fails to send its answer and
    /// exits. The fake backend's lock, held here, keeps the request busy.
    fn abandon_during_a_request() -> Outcome {
        let pid = own_pid();
        let (params, cfg) = setup(pid);
        let sys = machine();
        let srv = server(cfg, sys.clone());
        let mut client = connect(&params, pid, None, T).map_err(|e| format!("connect: {e:?}"))?;
        let mut child = spawn_child("exit", &params, pid)?;
        let process = HelperProcess::open_for_tests(child.id()).ok_or("open child")?;

        let held = sys.lock().unwrap_or_else(|p| p.into_inner());
        let body = op_proto::encode(&RequestFrame {
            id: 1,
            request: set_dns(vec![ip(1, 1, 1, 1)], vec![ip(192, 168, 1, 1)]),
        })
        .map_err(|e| format!("{e:?}"))?;
        let mut raw = u32::try_from(body.len()).unwrap().to_le_bytes().to_vec();
        raw.extend_from_slice(&body);
        client
            .send_raw_for_tests(&raw)
            .map_err(|e| format!("send: {e:?}"))?;
        // Long enough for the helper to read the request and block on the
        // backend.
        thread::sleep(Duration::from_millis(300));

        let began = std::time::Instant::now();
        let kept = HelperSession { client, process }.abandon();
        if began.elapsed() > Duration::from_secs(1) {
            return Err("abandon waited on the helper".into());
        }
        if srv.is_finished() {
            return Err("the helper ended before its request finished".into());
        }
        drop(held);
        // Its answer has nowhere to go: the reply write fails (or, had it
        // finished before reading, it would find the pipe closed).
        expect_exit(srv, &[Exit::WriteFailed, Exit::UiGonePipe])?;
        let now = sys.lock().unwrap().adapters[&ADAPTER].dns_v4.clone();
        if now.servers != vec![DnsServer::plain(ip(1, 1, 1, 1))] {
            return Err(format!(
                "the request read before abandon did not finish: {now:?}"
            ));
        }
        if !kept.wait_exit(T) {
            return Err("the kept handle never saw the process exit".into());
        }
        let _ = child.wait();
        Ok(())
    }

    fn descriptor() -> Outcome {
        let (params, cfg) = setup(own_pid());
        let l = server::listen(&cfg).map_err(|e| format!("listen: {e:?}"))?;
        let sddl = op_helper::win::object_sddl(l.pipe_handle())
            .map_err(|c| format!("read descriptor: {c}"))?;
        eprintln!("channel: pipe descriptor {sddl}");
        let checks = [
            ("protected DACL", sddl.contains("D:P")),
            (
                "deny for network logons",
                sddl.contains(";;;NU)") && sddl.contains("(D;"),
            ),
            (
                "allow for the UI user",
                sddl.contains(&format!(";;;{})", params.ui_sid)),
            ),
            (
                "medium no-write-up label",
                sddl.contains("ML;") && sddl.contains(";;;ME)"),
            ),
            ("no Everyone ACE", !sddl.contains(";;;WD)")),
        ];
        for (what, ok) in checks {
            if !ok {
                return Err(format!("{what} missing from {sddl}"));
            }
        }
        // While this instance exists, nobody can create another with the
        // same name (FILE_FLAG_FIRST_PIPE_INSTANCE).
        if server::listen(&cfg).is_ok() {
            return Err("a second instance of the pipe was created".into());
        }
        Ok(())
    }
}
