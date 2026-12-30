//! Vanilla STATUS plus the currently extracted LOGIN/CONFIGURATION route.

use crate::{
    login,
    play::{PlayServer, PreparedPlayWorld},
    registry_sync::RegistryBundle,
};
use horizon_protocol::{
    buf::Reader,
    connection::Connection,
    frame,
    packets::{
        Empty, handshake,
        status::{self, Ping, StatusResponse},
    },
};
use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

const VERSION_NAME: &str = "26.3";

/// Local wall-clock `HH:MM:SS`, like vanilla/Paper log timestamps.
fn log_clock() -> String {
    #[cfg(unix)]
    unsafe {
        let mut now: libc::time_t = 0;
        libc::time(&mut now);
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&now, &mut tm).is_null() {
            return format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec);
        }
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!(
        "{:02}:{:02}:{:02}",
        (secs / 3600) % 24,
        (secs / 60) % 60,
        secs % 60
    )
}

/// Vanilla/Paper-format info line: `[HH:MM:SS INFO]: message`.
/// Hosts and hibernation wrappers (Pterodactyl eggs, msh) detect the
/// server as online by this exact prefix, notably on the `Done ...`
/// line; a bare `Done` or `[ServerMain/INFO]:` prefix is not
/// recognized and the panel keeps reporting the server as sleeping.
pub(crate) fn vanilla_info(message: impl std::fmt::Display) {
    println!("[{} INFO]: {message}", log_clock());
}

/// Process start, set at engine entry so the vanilla `Done (Xs)!`
/// line reports real boot time (world build included).
pub(crate) static PROCESS_START: std::sync::OnceLock<std::time::Instant> =
    std::sync::OnceLock::new();

/// Boot phase timing for `BORIZON_BOOT_DEBUG=1`: elapsed since process
/// start at each named phase, so a slow boot can be split into
/// resources / world build / spawn chunks without guessing.
pub(crate) fn boot_phase(phase: &str) {
    if std::env::var_os("BORIZON_BOOT_DEBUG").is_some()
        && let Some(start) = PROCESS_START.get()
    {
        eprintln!(
            "boot phase {phase}: {:.3}s since start",
            start.elapsed().as_secs_f64()
        );
    }
}
const PROTOCOL_VERSION: i32 = 777;
const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(unix)]
static SIGNAL_SHUTDOWN: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn shutdown_signal_handler(_: libc::c_int) {
    // Signal context must not allocate, log, or perform I/O. The accept loop
    // observes this atomic and carries out ordinary coordinated shutdown.
    SIGNAL_SHUTDOWN.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_shutdown_signal_handlers() -> io::Result<()> {
    SIGNAL_SHUTDOWN.store(false, Ordering::SeqCst);
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let previous = unsafe {
            libc::signal(
                signal,
                shutdown_signal_handler as *const () as libc::sighandler_t,
            )
        };
        if previous == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn install_shutdown_signal_handlers() -> io::Result<()> {
    Ok(())
}

fn operating_system_shutdown_requested() -> bool {
    #[cfg(unix)]
    {
        SIGNAL_SHUTDOWN.load(Ordering::SeqCst)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Accept vanilla status pings indefinitely. Without a PLAY server, only
/// status is enabled and the response reports zero connected players.
pub(crate) fn listen(address: impl ToSocketAddrs) -> io::Result<()> {
    listen_inner(address, None, None, None, None)
}

/// Serve STATUS and offline LOGIN/CONFIGURATION. Connections close after
/// configuration until a PLAY runtime owns player sessions.
pub(crate) fn listen_with_login(
    address: impl ToSocketAddrs,
    registries: Arc<RegistryBundle>,
) -> io::Result<()> {
    listen_inner(address, Some(registries), None, None, None)
}

/// Serve STATUS and initialize a basic Overworld PLAY session. The simulation
/// remains incomplete; the prepared region is shared by all connecting clients.
pub(crate) fn listen_with_play_and_motd(
    address: impl ToSocketAddrs,
    registries: Arc<RegistryBundle>,
    world: Arc<PreparedPlayWorld>,
    motd: String,
    online: Option<Arc<login::OnlineAuthenticator>>,
) -> io::Result<()> {
    listen_inner(
        address,
        Some(registries),
        Some(Arc::new(PlayServer::new(world))),
        Some(motd),
        online,
    )
}

fn listen_inner(
    address: impl ToSocketAddrs,
    registries: Option<Arc<RegistryBundle>>,
    play_server: Option<Arc<PlayServer>>,
    motd: Option<String>,
    online: Option<Arc<login::OnlineAuthenticator>>,
) -> io::Result<()> {
    install_shutdown_signal_handlers()?;
    let started = *PROCESS_START.get_or_init(std::time::Instant::now);
    // Vanilla-format boot lines: panels/hosts (Pterodactyl eggs, msh
    // wrappers) recognize these to flip status to online.
    vanilla_info(format!("Starting minecraft server version {VERSION_NAME}"));
    let shutdown = Arc::new(AtomicBool::new(false));

    // Console stdin (panel/Pterodactyl): `stop` plus server commands.
    start_console_reader(Arc::clone(&shutdown), play_server.clone());

    let listener = bind_with_retry(address, &shutdown)?;

    let mut world_tick_loop = play_server
        .as_ref()
        .map(|server| server.start_world_tick_loop())
        .transpose()?;
    vanilla_info(format!(
        "Starting Minecraft server on {}",
        listener.local_addr()?
    ));
    vanilla_info(format!(
        "Done ({:.3}s)! For help, type \"help\"",
        started.elapsed().as_secs_f64()
    ));
    println!(
        "BorizonServer pronto, escutando na porta {} — pode entrar.",
        listener.local_addr()?.port()
    );

    let listener_result =
        listen_accept_loop(listener, shutdown, registries, play_server, motd, online);
    let world_save_result = match world_tick_loop.as_mut() {
        Some(tick_loop) => tick_loop.stop_and_join(),
        None => Ok(()),
    };
    finish_listener_shutdown(listener_result, world_save_result)
}

/// Bind, retrying only `AddrInUse` for a bounded window. Panels with a
/// hibernation proxy (and restarts racing the previous process) can hold
/// the port for a few seconds after startup is requested; vanilla dies
/// instantly there, but a server that never comes up is worse. A port
/// genuinely owned by another server still fails, just after the window,
/// with the reason logged while waiting. `stop`/signal ends the wait.
fn bind_with_retry(address: impl ToSocketAddrs, shutdown: &AtomicBool) -> io::Result<TcpListener> {
    bind_with_retry_window(address, shutdown, Duration::from_secs(60))
}

fn bind_with_retry_window(
    address: impl ToSocketAddrs,
    shutdown: &AtomicBool,
    window: Duration,
) -> io::Result<TcpListener> {
    let addrs: Vec<std::net::SocketAddr> = address.to_socket_addrs()?.collect();
    let deadline = std::time::Instant::now() + window;
    let mut announced = false;
    loop {
        match TcpListener::bind(addrs.as_slice()) {
            Ok(listener) => return Ok(listener),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                if shutdown.load(Ordering::SeqCst) || operating_system_shutdown_requested() {
                    return Err(error);
                }
                if std::time::Instant::now() >= deadline {
                    eprintln!(
                        "Horizon: porta {} continua ocupada após {}s; desistindo. \
                         Outro servidor está usando essa porta?",
                        addrs.first().map(|a| a.port()).unwrap_or(0),
                        window.as_secs()
                    );
                    return Err(error);
                }
                if !announced {
                    println!(
                        "Horizon: porta {} ocupada (proxy de hibernação ou processo anterior?); \
                         aguardando liberar por até {}s...",
                        addrs.first().map(|a| a.port()).unwrap_or(0),
                        window.as_secs()
                    );
                    announced = true;
                }
                thread::sleep(Duration::from_millis(500));
            }
            Err(error) => return Err(error),
        }
    }
}

fn listen_accept_loop(
    listener: TcpListener,
    shutdown: Arc<AtomicBool>,
    registries: Option<Arc<RegistryBundle>>,
    play_server: Option<Arc<PlayServer>>,
    motd: Option<String>,
    online: Option<Arc<login::OnlineAuthenticator>>,
) -> io::Result<()> {
    // A nonblocking accept loop lets the console reader's stop flag be polled.
    listener.set_nonblocking(true)?;

    let mut connection_workers: Vec<thread::JoinHandle<()>> = Vec::new();
    let listener_result = 'accept: loop {
        if shutdown.load(Ordering::SeqCst) || operating_system_shutdown_requested() {
            println!("Horizon: stop command received; stopping listener.");
            break 'accept Ok(());
        }
        let mut worker_index = 0;
        while worker_index < connection_workers.len() {
            if connection_workers[worker_index].is_finished() {
                let worker = connection_workers.swap_remove(worker_index);
                if worker.join().is_err() {
                    eprintln!("Horizon: protocol connection worker panicked.");
                }
            } else {
                worker_index += 1;
            }
        }
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut =>
            {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(error) => break 'accept Err(error),
        };
        // Incoming sockets must be blocking for the protocol codec.
        if let Err(error) = stream.set_nonblocking(false) {
            break 'accept Err(error);
        }
        let registries = registries.clone();
        let play_server = play_server.clone();
        let motd = motd.clone();
        let online = online.clone();
        let worker = match thread::Builder::new()
            .name("horizon-protocol-client".into())
            .spawn(move || {
                if let Err(error) = handle(stream, registries, play_server, motd, online) {
                    // Cliente fechando a conexão (ping, scan, sair do jogo)
                    // não é erro do servidor; não poluir o log com isso.
                    // PLAY errors arrive stringified (kind lost), so
                    // also match the disconnect wording: a duplicate
                    // login kicking the old session surfaces as a
                    // broken pipe on its bootstrap send, which is a
                    // normal disconnect, not a server error.
                    let text = error.to_string();
                    let normal_disconnect = matches!(
                        error.kind(),
                        io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::BrokenPipe
                            | io::ErrorKind::ConnectionAborted
                    ) || text.contains("Broken pipe")
                        || text.contains("Connection reset")
                        || text.contains("Connection closed");
                    if !normal_disconnect {
                        eprintln!("Horizon protocol connection: {error}");
                    }
                }
            }) {
            Ok(worker) => worker,
            Err(error) => break 'accept Err(error),
        };
        connection_workers.push(worker);
    };

    if let Some(server) = &play_server {
        server.request_shutdown();
    }
    for worker in connection_workers {
        if worker.join().is_err() {
            eprintln!("Horizon: protocol connection worker panicked during shutdown.");
        }
    }
    listener_result
}

fn finish_listener_shutdown(
    listener_result: io::Result<()>,
    world_save_result: Result<(), String>,
) -> io::Result<()> {
    match (listener_result, world_save_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(listener_error), Ok(())) => Err(listener_error),
        (Ok(()), Err(save_error)) => Err(io::Error::new(
            io::ErrorKind::Other,
            format!("final PLAY world save failed: {save_error}"),
        )),
        (Err(listener_error), Err(save_error)) => Err(io::Error::new(
            io::ErrorKind::Other,
            format!(
                "listener failed: {listener_error}; final PLAY world save also failed: {save_error}"
            ),
        )),
    }
}

/// Console reader: panel stdin reaches the engine like vanilla.
/// `stop` shuts down; other lines run as server commands (op/give/
/// gamemode/list/help/say) against the live world, answer on stdout.
/// Unknown commands are logged, never silently ignored.
fn start_console_reader(
    flag: Arc<std::sync::atomic::AtomicBool>,
    play_server: Option<Arc<PlayServer>>,
) {
    thread::Builder::new()
        .name("borizon-console".into())
        .spawn(move || {
            use std::io::BufRead;
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { continue };
                let line = line.trim().trim_start_matches('/');
                if line.is_empty() {
                    continue;
                }
                if line == "stop" {
                    vanilla_info("Stopping the server");
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    return;
                }
                match &play_server {
                    Some(server) => println!("[Server] {}", server.console_command(line)),
                    None => println!("[Server] Unknown command: {line}"),
                }
            }
        })
        .ok();
}

fn handle(
    mut stream: TcpStream,
    registries: Option<Arc<RegistryBundle>>,
    play_server: Option<Arc<PlayServer>>,
    motd: Option<String>,
    online: Option<Arc<login::OnlineAuthenticator>>,
) -> io::Result<()> {
    stream.set_read_timeout(Some(CONNECTION_TIMEOUT))?;
    stream.set_write_timeout(Some(CONNECTION_TIMEOUT))?;
    let frame = read_frame(&mut stream)?;
    let (id, payload) = packet_parts(&frame)?;
    let intention = handshake::decode_intention(id, payload, handshake::PROXY_HOST_LIMIT)
        .map_err(protocol_error)?;
    if intention.intent == handshake::LOGIN {
        let Some(registries) = registries else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "LOGIN is disabled on the status-only listener",
            ));
        };
        let remote_ip = stream.peer_addr().ok().map(|address| address.ip());
        let connection = Connection::from_stream(stream).map_err(protocol_error)?;
        let configured = login::login_after_intention(
            connection,
            intention,
            &registries,
            online.as_deref(),
            remote_ip,
        )
        .map_err(protocol_error)?;
        if let Some(server) = play_server {
            return server.initialize(configured).map_err(protocol_error);
        }
        println!(
            "Horizon: LOGIN/CONFIGURATION completed for {}; PLAY is not implemented yet",
            configured.profile.name
        );
        return Ok(());
    }
    if intention.intent != handshake::STATUS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported handshake intent {}", intention.intent),
        ));
    }

    match read_status_packet(&mut stream)? {
        status::Serverbound::StatusRequest(Empty) => {
            let online = play_server
                .as_ref()
                .map_or(0, |server| server.online_players());
            let max_players = play_server
                .as_ref()
                .map_or(20, |server| server.max_players());
            let json = serde_json::json!({
                "version": {"name": VERSION_NAME, "protocol": PROTOCOL_VERSION},
                "players": {"max": max_players, "online": online, "sample": []},
                "description": {"text": motd.as_deref().unwrap_or("Borizon Server")},
                "enforcesSecureChat": false,
            })
            .to_string();
            write_packet(
                &mut stream,
                &status::Clientbound::StatusResponse(StatusResponse { json }),
            )?;
        }
        packet => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected status request, got {}", packet.name()),
            ));
        }
    }

    if let status::Serverbound::PingRequest(ping) = read_status_packet(&mut stream)? {
        write_packet(
            &mut stream,
            &status::Clientbound::PongResponse(Ping { time: ping.time }),
        )?;
    }
    Ok(())
}

fn read_status_packet(stream: &mut TcpStream) -> io::Result<status::Serverbound> {
    let frame = read_frame(stream)?;
    let (id, payload) = packet_parts(&frame)?;
    status::Serverbound::decode(id, payload).map_err(protocol_error)
}

fn packet_parts(body: &[u8]) -> io::Result<(i32, &[u8])> {
    let mut reader = Reader::new(body);
    let id = reader.varint().map_err(protocol_error)?;
    Ok((id, &body[reader.position()..]))
}

fn read_frame(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut prefix = Vec::with_capacity(3);
    let length = loop {
        if prefix.len() == 3 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "packet frame length exceeds VarInt21",
            ));
        }
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        prefix.push(byte[0]);
        if let Some((prefix_len, length)) = frame::header(&prefix).map_err(protocol_error)? {
            if prefix_len != prefix.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid packet frame prefix",
                ));
            }
            break length;
        }
    };
    if length > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("packet frame exceeds {MAX_FRAME_BYTES} bytes"),
        ));
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body)?;
    Ok(body)
}

fn write_packet(stream: &mut TcpStream, packet: &status::Clientbound) -> io::Result<()> {
    let body = packet.encode();
    let framed = frame::encode(&body, None).map_err(protocol_error)?;
    stream.write_all(&framed)
}

fn protocol_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry_sync::{RegistryBundle, SYNCHRONIZED_REGISTRIES};
    use horizon_protocol::{
        connection::Connection,
        packets::{
            Empty, configuration,
            handshake::{self, Intention},
            login,
            status::{Clientbound, Ping},
        },
    };
    use horizon_world::nbt::Tag;

    #[test]
    fn vanilla_log_prefix_matches_paper_pattern() {
        // Paper 26.3: `[19:55:06 INFO]: Done (36.395s)! For help, type "help"`
        // Hosts/msh flip to online on this pattern; bare Done does not.
        let clock = log_clock();
        let line = format!("[{clock} INFO]: Done (1.234s)! For help, type \"help\"");
        let bytes = line.as_bytes();
        assert_eq!(bytes[0], b'[');
        assert!(bytes[1..3].iter().all(u8::is_ascii_digit));
        assert_eq!(bytes[3], b':');
        assert!(bytes[4..6].iter().all(u8::is_ascii_digit));
        assert_eq!(bytes[6], b':');
        assert!(bytes[7..9].iter().all(u8::is_ascii_digit));
        assert!(line[9..].starts_with(" INFO]: Done ("));
        assert!(line.ends_with("s)! For help, type \"help\""));
    }

    #[test]
    fn status_packet_uses_the_pinned_26_3_protocol() {
        let packet = Clientbound::StatusResponse(StatusResponse {
            json: format!(
                "{{\"version\":{{\"name\":\"{VERSION_NAME}\",\"protocol\":{PROTOCOL_VERSION}}}}}"
            ),
        });
        assert_eq!(
            packet.id(),
            horizon_protocol::ids::status::clientbound::STATUS_RESPONSE
        );
        let pong = Clientbound::PongResponse(Ping { time: 123 });
        assert_eq!(
            pong.id(),
            horizon_protocol::ids::status::clientbound::PONG_RESPONSE
        );
    }

    #[test]
    fn listener_exit_surfaces_final_world_save_failure() {
        let error = finish_listener_shutdown(Ok(()), Err("injected final-save failure".into()))
            .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(error.to_string().contains("injected final-save failure"));
    }

    #[test]
    fn listener_and_final_save_errors_are_both_reported() {
        let listener_error = io::Error::new(io::ErrorKind::AddrInUse, "accept failed");
        let error = finish_listener_shutdown(
            Err(listener_error),
            Err("injected final-save failure".into()),
        )
        .unwrap_err();

        assert!(error.to_string().contains("accept failed"));
        assert!(error.to_string().contains("injected final-save failure"));
    }

    #[cfg(unix)]
    #[test]
    fn sigint_and_sigterm_only_request_coordinated_shutdown() {
        install_shutdown_signal_handlers().unwrap();
        assert!(!operating_system_shutdown_requested());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = std::thread::spawn(move || {
            listen_accept_loop(
                listener,
                Arc::new(AtomicBool::new(false)),
                None,
                None,
                None,
                None,
            )
        });
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
        assert!(operating_system_shutdown_requested());
        server.join().unwrap().unwrap();
        SIGNAL_SHUTDOWN.store(false, Ordering::SeqCst);
        assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
        assert!(operating_system_shutdown_requested());
        SIGNAL_SHUTDOWN.store(false, Ordering::SeqCst);
    }

    #[test]
    fn listener_shutdown_joins_active_connection_workers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = Arc::clone(&shutdown);
        let server = std::thread::spawn(move || {
            listen_accept_loop(listener, server_shutdown, None, None, None, None)
        });

        let mut client = TcpStream::connect(address).unwrap();
        // A one-byte body remains incomplete until the server-side read timeout,
        // so the worker is still active after the accept loop sees shutdown.
        client.write_all(&[1]).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        let started = *PROCESS_START.get_or_init(std::time::Instant::now);
        shutdown.store(true, Ordering::SeqCst);
        server.join().unwrap().unwrap();
        assert!(started.elapsed() >= Duration::from_secs(4));
        assert!(started.elapsed() < Duration::from_secs(7));
    }

    #[test]
    fn tcp_listener_routes_login_and_completes_configuration() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let registries = Arc::new(RegistryBundle::from_test_parts(
            SYNCHRONIZED_REGISTRIES
                .iter()
                .map(|registry| configuration::RegistryData {
                    registry: (*registry).into(),
                    entries: vec![configuration::RegistryEntry {
                        id: "minecraft:test".into(),
                        data: Some(Tag::compound([("fixture", Tag::Byte(1))])),
                    }],
                })
                .collect(),
            Vec::new(),
        ));
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle(stream, Some(registries), None, None, None).unwrap();
        });

        let stream = TcpStream::connect(address).unwrap();
        let mut client = Connection::from_stream(stream).unwrap();
        client
            .send(
                &handshake::Serverbound::Intention(Intention {
                    protocol: PROTOCOL_VERSION,
                    host: "localhost".into(),
                    port: address.port(),
                    intent: handshake::LOGIN,
                })
                .encode(),
            )
            .unwrap();
        client
            .send(
                &login::Serverbound::Hello(login::ServerHello {
                    name: "TcpPlayer".into(),
                    uuid: 0,
                })
                .encode(),
            )
            .unwrap();
        let (id, payload) = client.recv().unwrap();
        assert!(matches!(
            login::Clientbound::decode(id, &payload).unwrap(),
            login::Clientbound::LoginFinished(_)
        ));
        client
            .send(&login::Serverbound::LoginAcknowledged(Empty).encode())
            .unwrap();

        for expected in ["features", "known packs"] {
            let (id, payload) = client.recv().unwrap();
            let packet = configuration::Clientbound::decode(id, &payload).unwrap();
            match (expected, packet) {
                ("features", configuration::Clientbound::UpdateEnabledFeatures(_))
                | ("known packs", configuration::Clientbound::SelectKnownPacks(_)) => {}
                (_, packet) => panic!("expected configuration {expected}, got {packet:?}"),
            }
        }
        client
            .send(
                &configuration::Serverbound::SelectKnownPacks(configuration::SelectKnownPacks {
                    packs: Vec::new(),
                })
                .encode(),
            )
            .unwrap();

        let mut seen_registries = Vec::new();
        loop {
            let (id, payload) = client.recv().unwrap();
            match configuration::Clientbound::decode(id, &payload).unwrap() {
                configuration::Clientbound::RegistryData(registry) => {
                    seen_registries.push(registry.registry);
                }
                configuration::Clientbound::UpdateTags(_) => {}
                configuration::Clientbound::FinishConfiguration(_) => break,
                packet => panic!("unexpected configuration packet {packet:?}"),
            }
        }
        assert_eq!(seen_registries, SYNCHRONIZED_REGISTRIES);
        client
            .send(&configuration::Serverbound::FinishConfiguration(Empty).encode())
            .unwrap();
        server.join().unwrap();
    }

    #[test]
    fn bind_waits_for_a_port_that_frees_up() {
        // Hibernation proxy / previous process holding the port briefly.
        let held = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = held.local_addr().unwrap();
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(1200));
            drop(held);
        });
        let shutdown = AtomicBool::new(false);
        let listener = bind_with_retry_window(addr, &shutdown, Duration::from_secs(10)).unwrap();
        assert_eq!(listener.local_addr().unwrap(), addr);
        releaser.join().unwrap();
    }

    #[test]
    fn bind_gives_up_on_a_port_that_stays_taken() {
        let held = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = held.local_addr().unwrap();
        let shutdown = AtomicBool::new(false);
        let error =
            bind_with_retry_window(addr, &shutdown, Duration::from_millis(600)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
        drop(held);
    }
}
