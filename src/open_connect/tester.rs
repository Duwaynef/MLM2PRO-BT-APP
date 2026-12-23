//! Mock GSPro / Infinite Tees OpenConnect v1 server, for testing putting and
//! full shots without a simulator. Its window is `crate::ui::tester_window`.
//!
//! It is a simulator like any other to the rest of the app: the two only talk
//! over TCP.

use super::protocol::{JsonObjectFramer, OpenConnectApiMessage};
use chrono::Local;
use serde::Serialize;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const MAX_LOG_ENTRIES: usize = 2000;
const MAX_SHOTS: usize = 1000;
pub const MIN_DISTANCE: f32 = 0.1;
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// The club the tester starts on: the driver, with the code the tester
/// window's club list uses for it (`ui::tester_window::CLUBS`).
pub const DEFAULT_CLUB: &str = "DR";

/// Data flags win over `IsHeartBeat`: the "pretend SGO" payload sends
/// real shots with `IsHeartBeat: true`.
fn is_shot(message: &OpenConnectApiMessage) -> bool {
    match &message.shot_data_options {
        Some(o) => o.contains_ball_data || o.contains_club_data,
        None => message.ball_data.is_some() || message.club_data.is_some(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Player<'a> {
    handed: &'a str,
    club: &'a str,
    distance_to_target: f32,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Response<'a> {
    code: i32,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    player: Option<Player<'a>>,
}

impl Response<'_> {
    fn to_json(&self) -> String {
        serde_json::to_string(self).expect("plain struct serializes")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckMode {
    Ok,
    Error,
    None,
}

impl AckMode {
    fn response(self) -> Option<String> {
        let (code, message) = match self {
            Self::Ok => (200, "Shot received successfully"),
            Self::Error => (501, "Mock shot error"),
            Self::None => return None,
        };
        let response = Response {
            code,
            message,
            player: None,
        };
        Some(response.to_json())
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Status {
    #[default]
    Stopped,
    Listening,
    Connected(SocketAddr),
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Rx,
    Tx,
    Info,
}

pub struct LogEntry {
    pub id: u64,
    pub time: String,
    pub direction: Direction,
    pub text: String,
    pub heartbeat: bool,
}

pub struct Shot {
    pub id: u64,
    pub time: String,
    pub message: OpenConnectApiMessage,
    pub club: String,
    pub left_handed: bool,
    pub raw: String,
    /// The club data arrived in a second packet with the same shot number.
    pub split: bool,
    /// That second packet, if `split`.
    pub club_raw: Option<String>,
}

pub struct State {
    pub status: Status,
    // Simulator settings, edited by the UI and read by the server.
    pub left_handed: bool,
    pub club: &'static str,
    pub distance: f32,
    pub auto_send_player: bool,
    pub ack_mode: AckMode,
    // Received traffic.
    pub shots: Vec<Shot>,
    pub log: Vec<LogEntry>,
    pub shot_count: u64,
    pub heartbeat_count: u64,
    /// The readiness the last message carried (OpenAPI status): ready, and
    /// whether a ball was detected (`None`: the key was absent).
    pub last_ready: Option<bool>,
    pub last_ball_detected: Option<bool>,
    pub message_count: u64,
    pub next_id: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            status: Status::Stopped,
            left_handed: false,
            // Starts on the driver, so a session that never touches the club
            // list is not a putting one.
            club: DEFAULT_CLUB,
            distance: 15.0,
            auto_send_player: true,
            ack_mode: AckMode::Ok,
            shots: Vec::new(),
            log: Vec::new(),
            shot_count: 0,
            heartbeat_count: 0,
            last_ready: None,
            last_ball_detected: None,
            message_count: 0,
            next_id: 0,
        }
    }
}

fn now() -> String {
    Local::now().format("%H:%M:%S%.3f").to_string()
}

impl State {
    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn add_log(&mut self, direction: Direction, text: impl Into<String>, heartbeat: bool) {
        let entry = LogEntry {
            id: self.id(),
            time: now(),
            direction,
            text: text.into(),
            heartbeat,
        };
        self.log.push(entry);
        if self.log.len() > MAX_LOG_ENTRIES {
            self.log.remove(0);
        }
    }

    fn info(&mut self, text: impl Into<String>) {
        self.add_log(Direction::Info, text, false);
    }

    fn player_info(&self) -> String {
        Response {
            code: 201,
            message: "Player Information",
            player: Some(Player {
                handed: if self.left_handed { "LH" } else { "RH" },
                club: self.club,
                // The connector ignores a 201 with a zero distance.
                distance_to_target: self.distance.max(MIN_DISTANCE),
            }),
        }
        .to_json()
    }

    /// Records one received object and returns the reply to send, if any.
    fn receive(&mut self, raw: String) -> Option<String> {
        self.message_count += 1;
        let message: OpenConnectApiMessage = match serde_json::from_str(&raw) {
            Ok(m) => m,
            Err(e) => {
                self.add_log(Direction::Rx, raw, false);
                self.info(format!("Invalid OpenConnect message: {e}"));
                return None;
            }
        };
        if let Some(options) = &message.shot_data_options {
            self.last_ready = Some(options.launch_monitor_is_ready);
            self.last_ball_detected = options.launch_monitor_ball_detected;
        }
        if !is_shot(&message) {
            self.heartbeat_count += 1;
            self.add_log(Direction::Rx, raw, true);
            return None;
        }
        self.add_log(Direction::Rx, raw.clone(), false);
        if message.is_club_only() && self.merge_club_data(&message, &raw) {
            return self.ack_mode.response();
        }
        self.shot_count += 1;
        let shot = Shot {
            id: self.id(),
            time: now(),
            message,
            club: self.club.to_string(),
            left_handed: self.left_handed,
            raw,
            split: false,
            club_raw: None,
        };
        self.shots.push(shot);
        if self.shots.len() > MAX_SHOTS {
            self.shots.remove(0);
        }
        self.ack_mode.response()
    }

    /// Adds the second packet of a split shot to the last shot. Returns `false`
    /// if that one is not waiting for it.
    fn merge_club_data(&mut self, message: &OpenConnectApiMessage, raw: &str) -> bool {
        let Some(shot) = self.shots.last_mut().filter(|s| {
            s.message.shot_number == message.shot_number
                && s.message.ball_data.is_some()
                && s.message.club_data.is_none()
        }) else {
            return false;
        };
        shot.message.club_data = message.club_data.clone();
        if let Some(options) = &mut shot.message.shot_data_options {
            options.contains_club_data = true;
        }
        shot.split = true;
        shot.club_raw = Some(raw.to_string());
        let note = format!(
            "Club-only follow-up merged into Shot #{}",
            message.shot_number
        );
        self.add_log(Direction::Rx, note, false);
        true
    }
}

pub type Shared = Arc<Mutex<State>>;

pub fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

pub enum Command {
    Start { ip: String, port: u16 },
    Stop,
    Disconnect,
    SendPlayer,
}

type Repaint = Arc<dyn Fn() + Send + Sync>;

struct Client {
    id: u64,
    outbound: mpsc::UnboundedSender<String>,
    task: JoinHandle<()>,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn send(stream: &mut TcpStream, shared: &Shared, json: String) -> Result<(), String> {
    match tokio::time::timeout(WRITE_TIMEOUT, stream.write_all(json.as_bytes())).await {
        Ok(Ok(())) => {
            lock(shared).add_log(Direction::Tx, json, false);
            Ok(())
        }
        Ok(Err(e)) => Err(format!("Write error: {e}")),
        Err(_) => Err("Write timed out".to_string()),
    }
}

async fn serve_client(
    stream: &mut TcpStream,
    shared: &Shared,
    outbound: &mut mpsc::UnboundedReceiver<String>,
    repaint: &Repaint,
) -> Result<(), String> {
    let greeting = {
        let state = lock(shared);
        state.auto_send_player.then(|| state.player_info())
    };
    if let Some(json) = greeting {
        send(stream, shared, json).await?;
        repaint();
    }
    let mut framer = JsonObjectFramer::default();
    let mut buf = [0u8; 4096];
    loop {
        tokio::select! {
            json = outbound.recv() => {
                let Some(json) = json else { return Ok(()) };
                send(stream, shared, json).await?;
            }
            read = stream.read(&mut buf) => {
                let n = read.map_err(|e| format!("Read error: {e}"))?;
                if n == 0 {
                    return Ok(());
                }
                for raw in framer.push(&buf[..n]) {
                    let reply = lock(shared).receive(raw);
                    if let Some(json) = reply {
                        send(stream, shared, json).await?;
                    }
                }
                let dropped = framer.take_overflow_count();
                if dropped > 0 {
                    lock(shared).info(format!("Dropped {dropped} frame(s) over 64 KiB"));
                }
            }
        }
        repaint();
    }
}

async fn bind(ip: &str, port: u16) -> Result<TcpListener, String> {
    TcpListener::bind((ip.trim(), port)).await.map_err(|e| {
        let mut text = format!("Cannot listen on {ip}:{port}: {e}");
        if e.kind() == ErrorKind::PermissionDenied && port < 1024 {
            text.push_str(
                ". Use port 9210, which the app finds by itself, or any other above 1023.",
            );
        }
        text
    })
}

async fn accept(listener: &Option<TcpListener>) -> std::io::Result<(TcpStream, SocketAddr)> {
    match listener {
        Some(l) => l.accept().await,
        None => std::future::pending().await,
    }
}

async fn run_server(
    shared: Shared,
    mut commands: mpsc::UnboundedReceiver<Command>,
    repaint: Repaint,
) {
    let mut listener: Option<TcpListener> = None;
    let mut client: Option<Client> = None;
    let mut next_client = 0u64;
    let (closed_tx, mut closed_rx) = mpsc::unbounded_channel::<(u64, Result<(), String>)>();
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                None => break,
                Some(Command::Start { ip, port }) => {
                    client = None;
                    drop(listener.take());
                    let bound = bind(&ip, port).await;
                    let mut state = lock(&shared);
                    match bound {
                        Ok(l) => {
                            listener = Some(l);
                            state.status = Status::Listening;
                            state.info(format!("Listening on {ip}:{port}"));
                            // The search finds and labels the tester by its port.
                            crate::open_connect::discovery::note_tester_port(port);
                        }
                        Err(e) => {
                            state.info(e.clone());
                            state.status = Status::Error(e);
                            crate::open_connect::discovery::note_tester_port(0);
                        }
                    }
                }
                Some(Command::Stop) => {
                    client = None;
                    listener = None;
                    let mut state = lock(&shared);
                    state.status = Status::Stopped;
                    state.info("Server stopped");
                    crate::open_connect::discovery::note_tester_port(0);
                }
                Some(Command::Disconnect) => {
                    if client.take().is_some() {
                        let mut state = lock(&shared);
                        state.status = Status::Listening;
                        state.info("Client disconnected by user");
                    }
                }
                Some(Command::SendPlayer) => {
                    let json = lock(&shared).player_info();
                    match &client {
                        Some(c) => drop(c.outbound.send(json)),
                        None => lock(&shared).info("No client connected; player info not sent"),
                    }
                }
            },
            accepted = accept(&listener) => match accepted {
                Ok((mut stream, peer)) => {
                    next_client += 1;
                    let id = next_client;
                    {
                        let mut state = lock(&shared);
                        state.status = Status::Connected(peer);
                        state.info(format!("Client connected: {peer}"));
                        if let Err(e) = stream.set_nodelay(true) {
                            state.info(format!("Failed to set TCP_NODELAY: {e}"));
                        }
                    }
                    let (outbound, mut outbound_rx) = mpsc::unbounded_channel();
                    let (shared, repaint, closed) = (shared.clone(), repaint.clone(), closed_tx.clone());
                    let task = tokio::spawn(async move {
                        let result = serve_client(&mut stream, &shared, &mut outbound_rx, &repaint).await;
                        let _ = closed.send((id, result));
                    });
                    // A newer connection replaces the previous one.
                    client = Some(Client { id, outbound, task });
                }
                Err(e) => {
                    lock(&shared).info(format!("Accept error: {e}"));
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            },
            Some((id, result)) = closed_rx.recv() => {
                if client.as_ref().is_some_and(|c| c.id == id) {
                    client = None;
                    let mut state = lock(&shared);
                    state.status = Status::Listening;
                    state.info(match result {
                        Ok(()) => "Client disconnected".to_string(),
                        Err(e) => format!("Client disconnected: {e}"),
                    });
                }
            }
        }
        repaint();
    }
}

/// The server on its own thread. Dropping it stops the server.
pub struct Tester {
    pub shared: Shared,
    commands: mpsc::UnboundedSender<Command>,
}

impl Drop for Tester {
    fn drop(&mut self) {
        // The listener is gone with the thread: the search must not look for
        // the tester on that port any more.
        crate::open_connect::discovery::note_tester_port(0);
    }
}

impl Tester {
    /// `repaint` is called whenever the state changes.
    pub fn spawn(repaint: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = Shared::default();
        let (commands, commands_rx) = mpsc::unbounded_channel();
        let server_shared = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("open-connect-tester".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match runtime {
                    Ok(rt) => {
                        rt.block_on(run_server(server_shared, commands_rx, Arc::new(repaint)));
                    }
                    Err(e) => {
                        lock(&server_shared).status = Status::Error(format!("No runtime: {e}"));
                    }
                }
            });
        if let Err(e) = spawned {
            lock(&shared).status = Status::Error(format!("No thread: {e}"));
        }
        Self { shared, commands }
    }

    pub fn command(&self, command: Command) {
        let _ = self.commands.send(command);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const SHOT: &str = r#"{"DeviceID":"GSPRO-MLM2PRO","Units":"Yards","ShotNumber":3,"APIversion":"1","BallData":{"Speed":6.5,"SpinAxis":0.0,"TotalSpin":0.0,"BackSpin":0.0,"SideSpin":0.0,"Hla":-1.2,"Vla":0.0},"ClubData":null,"ShotDataOptions":{"ContainsBallData":true,"ContainsClubData":false,"LaunchMonitorIsReady":true,"IsHeartBeat":false}}"#;
    const HEARTBEAT: &str = r#"{"DeviceID":"x","ShotDataOptions":{"ContainsBallData":false,"ContainsClubData":false,"IsHeartBeat":true}}"#;

    #[test]
    fn code_200_serialization() {
        let v: Value = serde_json::from_str(&AckMode::Ok.response().unwrap()).unwrap();
        assert_eq!(
            v,
            json!({"Code": 200, "Message": "Shot received successfully"})
        );
        assert!(AckMode::Error.response().unwrap().contains(r#""Code":501"#));
        assert_eq!(AckMode::None.response(), None);
    }

    #[test]
    fn code_201_serialization() {
        let mut state = State {
            distance: 0.0,
            ..State::default()
        };
        let v: Value = serde_json::from_str(&state.player_info()).unwrap();
        assert_eq!(v["Code"], 201);
        assert_eq!(v["Player"]["Handed"], "RH");
        // The tester starts on the driver — the code the window's club list
        // uses for it — not on the putter.
        assert_eq!(DEFAULT_CLUB, "DR");
        assert_eq!(v["Player"]["Club"], DEFAULT_CLUB);
        assert!(v["Player"]["DistanceToTarget"].as_f64().unwrap() > 0.0);
        state.left_handed = true;
        state.distance = 15.0;
        let v: Value = serde_json::from_str(&state.player_info()).unwrap();
        assert_eq!(v["Player"]["Handed"], "LH");
        assert_eq!(v["Player"]["DistanceToTarget"], 15.0);
    }

    #[test]
    fn shots_and_heartbeats_are_told_apart() {
        let mut state = State::default();
        assert_eq!(state.receive(HEARTBEAT.to_string()), None);
        assert!(state.receive(SHOT.to_string()).unwrap().contains("200"));
        // "Pretend SGO" shots carry IsHeartBeat: true and HLA/VLA keys.
        let square = SHOT
            .replace(r#""IsHeartBeat":false"#, r#""IsHeartBeat":true"#)
            .replace("Hla", "HLA");
        assert!(state.receive(square).is_some());
        assert_eq!((state.shot_count, state.heartbeat_count), (2, 1));
        let shot = &state.shots[1].message;
        assert_eq!(shot.device_id, "GSPRO-MLM2PRO");
        assert_eq!(shot.ball_data.as_ref().unwrap().hla, -1.2);
    }

    const CLUB: &str = r#"{"DeviceID":"GSPRO-MLM2PRO","Units":"Yards","ShotNumber":1,"APIversion":"1","ClubData":{"Speed":90.5},"ShotDataOptions":{"ContainsBallData":false,"ContainsClubData":true,"LaunchMonitorIsReady":true,"IsHeartBeat":false}}"#;

    fn ball_packet() -> String {
        SHOT.replace(r#""ShotNumber":3"#, r#""ShotNumber":1"#)
    }

    #[test]
    fn split_packets_make_one_shot() {
        let mut state = State::default();
        for raw in [ball_packet(), CLUB.to_string()] {
            assert!(state.receive(raw).unwrap().contains(r#""Code":200"#));
        }
        assert_eq!((state.shot_count, state.shots.len()), (1, 1));
        assert_eq!(state.message_count, 2);
        let shot = &state.shots[0];
        assert!(shot.split);
        assert!(shot.message.ball_data.is_some());
        assert_eq!(shot.message.club_data.as_ref().unwrap().speed, 90.5);
        let options = shot.message.shot_data_options.as_ref().unwrap();
        assert!(options.contains_ball_data && options.contains_club_data);
        assert_eq!(shot.raw, ball_packet());
        assert_eq!(shot.club_raw.as_deref(), Some(CLUB));
        let note = state.log.last().unwrap();
        assert_eq!(note.direction, Direction::Rx);
        assert_eq!(note.text, "Club-only follow-up merged into Shot #1");

        // Club data that is already there is not overwritten.
        state.receive(CLUB.to_string());
        assert_eq!((state.shot_count, state.shots.len()), (2, 2));
    }

    #[test]
    fn unmatched_club_packet_is_its_own_shot() {
        let mut state = State::default();
        state.receive(ball_packet());
        let other = CLUB.replace(r#""ShotNumber":1"#, r#""ShotNumber":2"#);
        assert!(state.receive(other).unwrap().contains(r#""Code":200"#));
        assert_eq!((state.shot_count, state.shots.len()), (2, 2));
        assert!(state.shots[0].message.club_data.is_none());
        assert!(state.shots[1].message.ball_data.is_none());
        assert!(state.shots.iter().all(|s| !s.split));
    }

    /// Reads until `count` objects arrived.
    async fn read_objects(stream: &mut TcpStream, count: usize) -> Vec<Value> {
        let mut framer = JsonObjectFramer::default();
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        while out.len() < count {
            let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
                .await
                .expect("reply in time")
                .unwrap();
            assert!(n > 0, "closed early");
            let objects = framer.push(&buf[..n]);
            out.extend(objects.iter().map(|o| serde_json::from_str(o).unwrap()));
        }
        out
    }

    #[tokio::test]
    async fn server_greets_and_acknowledges() {
        let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let tester = Tester::spawn(|| {});
        let ip = "127.0.0.1".to_string();
        tester.command(Command::Start { ip, port });
        while lock(&tester.shared).status != Status::Listening {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        assert_eq!(read_objects(&mut stream, 1).await[0]["Code"], 201);
        let both = format!("{HEARTBEAT}{SHOT}");
        stream.write_all(both.as_bytes()).await.unwrap();
        assert_eq!(read_objects(&mut stream, 1).await[0]["Code"], 200);

        tester.command(Command::Disconnect);
        let mut buf = [0u8; 8];
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf));
        assert_eq!(read.await.expect("closed in time").unwrap(), 0);

        // Closing the window frees the port.
        drop(tester);
        for _ in 0..500 {
            if TcpListener::bind(("127.0.0.1", port)).await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("still listening");
    }
}
