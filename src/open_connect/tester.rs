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
const MAX_TIMELINE_ENTRIES: usize = 5000;
const MAX_LIGHT_HISTORY: usize = 1000;
const MAX_SHOTS: usize = 1000;
pub const MIN_DISTANCE: f32 = 0.1;
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// The club the tester starts on: the driver, with the code the tester
/// window's club list uses for it (`ui::tester_window::CLUBS`).
pub const DEFAULT_CLUB: &str = "DR";

/// The light's words for the timeline: ready and ball in one line.
fn light_label(ready: Option<bool>, ball: Option<bool>) -> String {
    let ready = match ready {
        Some(true) => "ready",
        Some(false) => "not ready",
        None => "unknown",
    };
    let ball = match ball {
        Some(true) => "ball yes",
        Some(false) => "ball no",
        None => "ball unknown",
    };
    format!("light: {ready}, {ball}")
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

/// The 200 the tester answers a status message with, when
/// [`State::reply_200_to_status`] is on. What GSPro really answers a status
/// message with is unknown; both settings are testable.
const STATUS_ACK: &str = r#"{"Code":200,"Message":"Message received"}"#;
/// The 202 GSPro sends a few seconds after a shot's 200 (the real capture:
/// 4-11 s), followed by a fresh 201.
const GSPRO_READY: &str = r#"{"Code":202,"Message":"GSPro ready"}"#;
/// The default delay of that 202 after the shot's 200.
pub const DEFAULT_READY_DELAY: Duration = Duration::from_secs(6);

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Status {
    #[default]
    Stopped,
    Listening,
    Connected(SocketAddr),
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Rx,
    Tx,
    Info,
}

/// What a timeline entry is: a received message's kind, a sent reply's code,
/// or a note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MsgKind {
    /// A received status/keepalive message.
    Status,
    /// A received shot (ball data).
    Shot,
    /// A received club-only packet.
    Club,
    /// A sent 201 player info.
    PlayerInfo,
    /// A sent 200 ack.
    Ack,
    /// A sent 202 "GSPro ready".
    Ready,
    /// A sent 5xx error.
    Error,
    /// A note: a light change, a drop, a status line.
    Info,
}

/// One line of the timeline: every received message and every reply the
/// tester sent, with the readiness they carried, and the light changes.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TimelineEntry {
    pub id: u64,
    /// Milliseconds since the tester started, for ordering and delays.
    pub ms: u128,
    /// HH:MM:SS.mmm, like the wire log.
    pub time: String,
    pub direction: Direction,
    pub kind: MsgKind,
    /// What the message said about readiness, once it said anything.
    pub ready: Option<bool>,
    pub ball: Option<bool>,
    pub shot_number: Option<i32>,
    /// The raw JSON for a received/sent message; the note for Info.
    pub text: String,
}

/// A reply to send for a received message.
#[derive(Debug, PartialEq)]
pub struct Reply {
    pub json: String,
    /// A shot the tester acknowledged: GSPro answers it with a 202 and a
    /// fresh 201 after [`State::gspro_ready_delay`].
    pub shot: bool,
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
    /// GSPro behaviour, each a toggle, all on by default: answer a status
    /// message with a 200, and after a shot's 200 send a 202 "GSPro ready"
    /// [`Self::gspro_ready_delay`] later followed by a fresh 201.
    pub reply_200_to_status: bool,
    /// `None`: the tester never sends the 202 (the no-202 scenario).
    pub gspro_ready_delay: Option<Duration>,
    /// GSPro sometimes concatenates its replies — "{200}{201}" in one read
    /// (protocol survey). When on, the shot's ack goes out with the player
    /// 201 in one write, and the ready pair with the fresh 201 in one write.
    pub concat_replies: bool,
    // Received traffic.
    pub shots: Vec<Shot>,
    pub log: Vec<LogEntry>,
    /// Every received message and every reply sent, with the readiness they
    /// carried: the timeline the window shows and the scenarios write out.
    pub timeline: Vec<TimelineEntry>,
    /// The light's `(ready, ball)` every time a received message changed it,
    /// with the millisecond it changed: `(None, None)` until a message says
    /// anything.
    pub light_history: Vec<(u128, Option<bool>, Option<bool>)>,
    pub shot_count: u64,
    pub heartbeat_count: u64,
    /// The readiness the last message carried (OpenAPI status): ready, and
    /// whether a ball was detected (`None`: the key was absent).
    pub last_ready: Option<bool>,
    pub last_ball_detected: Option<bool>,
    pub message_count: u64,
    pub next_id: u64,
    /// When the tester started: the timeline's millisecond clock.
    pub started: std::time::Instant,
}

impl Default for State {
    fn default() -> Self {
        Self {
            status: Status::Stopped,
            left_handed: false,
            // Starts on the driver, so a session that never touches the club
            // list is not a putting one.
            club: DEFAULT_CLUB,
            // GSPro-like: a 201 on connect carries a real hole distance.
            distance: 250.0,
            auto_send_player: true,
            ack_mode: AckMode::Ok,
            reply_200_to_status: true,
            gspro_ready_delay: Some(DEFAULT_READY_DELAY),
            concat_replies: false,
            shots: Vec::new(),
            log: Vec::new(),
            timeline: Vec::new(),
            light_history: vec![(0, None, None)],
            shot_count: 0,
            heartbeat_count: 0,
            last_ready: None,
            last_ball_detected: None,
            message_count: 0,
            next_id: 0,
            started: std::time::Instant::now(),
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

    fn elapsed_ms(&self) -> u128 {
        self.started.elapsed().as_millis()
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

    fn add_timeline(
        &mut self,
        direction: Direction,
        kind: MsgKind,
        ready: Option<bool>,
        ball: Option<bool>,
        shot_number: Option<i32>,
        text: impl Into<String>,
    ) {
        let entry = TimelineEntry {
            id: self.id(),
            ms: self.elapsed_ms(),
            time: now(),
            direction,
            kind,
            ready,
            ball,
            shot_number,
            text: text.into(),
        };
        self.timeline.push(entry);
        if self.timeline.len() > MAX_TIMELINE_ENTRIES {
            self.timeline.remove(0);
        }
    }

    /// The kind a sent reply is, from its code.
    fn reply_kind(json: &str) -> MsgKind {
        let code = serde_json::from_str::<serde_json::Value>(json)
            .ok()
            .and_then(|v| v.get("Code").and_then(serde_json::Value::as_i64));
        match code {
            Some(201) => MsgKind::PlayerInfo,
            Some(200) => MsgKind::Ack,
            Some(202) => MsgKind::Ready,
            Some(c) if c >= 500 => MsgKind::Error,
            _ => MsgKind::Info,
        }
    }

    /// Records a reply the tester is about to send on the timeline — one
    /// entry per object: a concatenated write ("{200}{201}") is two replies
    /// the app's framer splits, and the timeline shows both.
    fn add_timeline_tx(&mut self, json: &str) {
        let mut framer = JsonObjectFramer::default();
        let objects = framer.push(json.as_bytes());
        if objects.is_empty() {
            self.add_timeline(
                Direction::Tx,
                Self::reply_kind(json),
                None,
                None,
                None,
                json,
            );
            return;
        }
        for object in objects {
            self.add_timeline(
                Direction::Tx,
                Self::reply_kind(&object),
                None,
                None,
                None,
                object,
            );
        }
    }

    /// Records the light change a received message caused, once it has one.
    fn record_light_change(&mut self) {
        let light = (self.last_ready, self.last_ball_detected);
        if self
            .light_history
            .last()
            .is_some_and(|(_, r, b)| (*r, *b) == light)
        {
            return;
        }
        let ms = self.elapsed_ms();
        self.light_history.push((ms, light.0, light.1));
        if self.light_history.len() > MAX_LIGHT_HISTORY {
            self.light_history.remove(0);
        }
        self.add_timeline(
            Direction::Info,
            MsgKind::Info,
            light.0,
            light.1,
            None,
            light_label(light.0, light.1),
        );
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
    fn receive(&mut self, raw: String) -> Option<Reply> {
        self.message_count += 1;
        let message: OpenConnectApiMessage = match serde_json::from_str(&raw) {
            Ok(m) => m,
            Err(e) => {
                self.add_log(Direction::Rx, raw, false);
                self.info(format!("Invalid OpenConnect message: {e}"));
                return None;
            }
        };
        let kind = if !message.has_shot_data() {
            MsgKind::Status
        } else if message.is_club_only() {
            MsgKind::Club
        } else {
            MsgKind::Shot
        };
        if let Some(options) = &message.shot_data_options {
            self.last_ready = Some(options.launch_monitor_is_ready);
            self.last_ball_detected = options.launch_monitor_ball_detected;
        }
        self.add_timeline(
            Direction::Rx,
            kind,
            self.last_ready,
            self.last_ball_detected,
            Some(message.shot_number),
            raw.clone(),
        );
        self.record_light_change();
        if !message.has_shot_data() {
            self.heartbeat_count += 1;
            self.add_log(Direction::Rx, raw, true);
            // GSPro-like: answer a status message with a 200 when the toggle
            // is on (what GSPro really does is unknown; test both).
            return self.reply_200_to_status.then(|| Reply {
                json: STATUS_ACK.to_string(),
                shot: false,
            });
        }
        self.add_log(Direction::Rx, raw.clone(), false);
        if message.is_club_only() && self.merge_club_data(&message, &raw) {
            // The ball packet of this shot already scheduled the 202 pair.
            return self
                .ack_mode
                .response()
                .map(|json| Reply { json, shot: false });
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
        self.ack_mode
            .response()
            .map(|json| Reply { json, shot: true })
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
            let mut state = lock(shared);
            state.add_log(Direction::Tx, json.clone(), false);
            state.add_timeline_tx(&json);
            Ok(())
        }
        Ok(Err(e)) => Err(format!("Write error: {e}")),
        Err(_) => Err("Write timed out".to_string()),
    }
}

/// GSPro, a few seconds after a shot's 200: a 202 "GSPro ready", then a
/// fresh 201 (the real capture waits 4-11 s). The pair goes through the
/// connection's outbound queue like every other message; when the client is
/// gone the queue is dropped and the pair never goes. With `concat`, both
/// objects go in one write — GSPro concatenates replies sometimes.
fn schedule_gspro_ready(
    outbound: mpsc::UnboundedSender<String>,
    shared: Shared,
    delay: Duration,
    concat: bool,
    repaint: Repaint,
) {
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let player = lock(&shared).player_info();
        let chunk = if concat {
            format!("{GSPRO_READY}{player}")
        } else {
            GSPRO_READY.to_string()
        };
        if outbound.send(chunk).is_err() {
            return;
        }
        if !concat && outbound.send(player).is_err() {
            return;
        }
        repaint();
    });
}

async fn serve_client(
    stream: &mut TcpStream,
    shared: &Shared,
    outbound: &mut mpsc::UnboundedReceiver<String>,
    outbound_tx: &mpsc::UnboundedSender<String>,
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
                    if let Some(reply) = reply {
                        // Read the settings once: the guard must not live
                        // into a block that locks again.
                        let (delay, concat) = {
                            let state = lock(shared);
                            (state.gspro_ready_delay, state.concat_replies)
                        };
                        if reply.shot {
                            if let Some(delay) = delay {
                                schedule_gspro_ready(
                                    outbound_tx.clone(),
                                    shared.clone(),
                                    delay,
                                    concat,
                                    repaint.clone(),
                                );
                            }
                        }
                        if reply.shot && concat {
                            // GSPro concatenates: the ack and the player
                            // 201 in one write, split by the app's framer.
                            let player = lock(shared).player_info();
                            send(stream, shared, format!("{}{}", reply.json, player))
                                .await?;
                        } else {
                            send(stream, shared, reply.json).await?;
                        }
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
                    let outbound_tx = outbound.clone();
                    let (shared, repaint, closed) = (shared.clone(), repaint.clone(), closed_tx.clone());
                    let task = tokio::spawn(async move {
                        let result =
                            serve_client(&mut stream, &shared, &mut outbound_rx, &outbound_tx, &repaint)
                                .await;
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
        let mut state = State {
            reply_200_to_status: false,
            ..State::default()
        };
        assert_eq!(state.receive(HEARTBEAT.to_string()), None);
        assert!(state
            .receive(SHOT.to_string())
            .unwrap()
            .json
            .contains("200"));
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

    /// GSPro-like defaults: a 201 on connect carries a real hole distance,
    /// status messages get a 200, and a shot's 200 is followed by the 202
    /// pair after [`DEFAULT_READY_DELAY`].
    #[test]
    fn the_gspro_like_defaults() {
        let state = State::default();
        assert_eq!(state.distance, 250.0);
        assert!(state.auto_send_player);
        assert!(state.reply_200_to_status);
        assert_eq!(state.gspro_ready_delay, Some(DEFAULT_READY_DELAY));
        assert_eq!(
            state.light_history,
            vec![(0, None, None)],
            "the light starts unknown"
        );

        // A status message gets the 200 when the toggle is on, nothing when
        // it is off; a shot always gets its ack.
        let mut on = State::default();
        let reply = on.receive(HEARTBEAT.to_string()).expect("a 200 goes back");
        assert!(!reply.shot);
        assert!(reply.json.contains(r#""Code":200"#));
        let mut off = State {
            reply_200_to_status: false,
            ..State::default()
        };
        assert_eq!(off.receive(HEARTBEAT.to_string()), None);
        assert!(
            on.receive(SHOT.to_string()).unwrap().shot,
            "the shot is a shot"
        );
    }

    /// The timeline records every received message with what it said and
    /// every reply sent, and the light history every change.
    #[test]
    fn the_timeline_holds_messages_replies_and_light_changes() {
        let mut state = State {
            gspro_ready_delay: None,
            ..State::default()
        };
        // Not ready, no ball.
        let not_ready = HEARTBEAT.replace(
            r#""IsHeartBeat":true"#,
            r#""LaunchMonitorIsReady":false,"LaunchMonitorBallDetected":false,"IsHeartBeat":true"#,
        );
        state.receive(not_ready);
        // A shot: ready, ball.
        let ready_shot = SHOT.replace(
            r#""LaunchMonitorIsReady":true"#,
            r#""LaunchMonitorIsReady":true,"LaunchMonitorBallDetected":true"#,
        );
        state.receive(ready_shot.clone());
        let kinds: Vec<MsgKind> = state
            .timeline
            .iter()
            .filter(|e| e.direction == Direction::Rx)
            .map(|e| e.kind)
            .collect();
        assert_eq!(kinds, vec![MsgKind::Status, MsgKind::Shot]);
        // The reply the tester would send goes on the timeline as a Tx.
        let reply = state.receive(ready_shot.clone()).unwrap();
        assert!(reply.shot);
        state.add_timeline_tx(&reply.json);
        let tx = state
            .timeline
            .iter()
            .find(|e| e.direction == Direction::Tx)
            .unwrap();
        assert_eq!(tx.kind, MsgKind::Ack);
        assert_eq!(tx.ready, None, "the reply says nothing about readiness");
        assert_eq!(state.light_history.len(), 3, "unknown, grey, green");
        assert_eq!(state.light_history[0], (0, None, None));
        assert_eq!(
            (state.light_history[1].1, state.light_history[1].2),
            (Some(false), Some(false))
        );
        assert_eq!(
            (state.light_history[2].1, state.light_history[2].2),
            (Some(true), Some(true))
        );
    }

    const CLUB: &str = r#"{"DeviceID":"GSPRO-MLM2PRO","Units":"Yards","ShotNumber":1,"APIversion":"1","ClubData":{"Speed":90.5},"ShotDataOptions":{"ContainsBallData":false,"ContainsClubData":true,"LaunchMonitorIsReady":true,"IsHeartBeat":false}}"#;

    fn ball_packet() -> String {
        SHOT.replace(r#""ShotNumber":3"#, r#""ShotNumber":1"#)
    }

    #[test]
    fn split_packets_make_one_shot() {
        let mut state = State {
            reply_200_to_status: false,
            ..State::default()
        };
        for raw in [ball_packet(), CLUB.to_string()] {
            assert!(state.receive(raw).unwrap().json.contains(r#""Code":200"#));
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
        let mut state = State {
            reply_200_to_status: false,
            ..State::default()
        };
        state.receive(ball_packet());
        let other = CLUB.replace(r#""ShotNumber":1"#, r#""ShotNumber":2"#);
        assert!(state.receive(other).unwrap().json.contains(r#""Code":200"#));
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
        // The status message gets its own 200 first, then the shot's.
        assert_eq!(read_objects(&mut stream, 2).await[0]["Code"], 200);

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

    /// GSPro, after a shot's 200: a 202 "GSPro ready" `gspro_ready_delay`
    /// later, then a fresh 201.
    #[tokio::test]
    async fn a_shot_is_followed_by_the_gspro_ready_pair() {
        let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let tester = Tester::spawn(|| {});
        lock(&tester.shared).gspro_ready_delay = Some(Duration::from_millis(150));
        let ip = "127.0.0.1".to_string();
        tester.command(Command::Start { ip, port });
        while lock(&tester.shared).status != Status::Listening {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        assert_eq!(read_objects(&mut stream, 1).await[0]["Code"], 201);
        stream.write_all(SHOT.as_bytes()).await.unwrap();
        assert_eq!(read_objects(&mut stream, 1).await[0]["Code"], 200);
        let objects = read_objects(&mut stream, 2).await;
        assert_eq!(objects[0]["Code"], 202);
        assert_eq!(objects[0]["Message"], "GSPro ready");
        assert_eq!(objects[1]["Code"], 201);
        assert_eq!(
            objects[1]["Player"]["DistanceToTarget"].as_f64().unwrap(),
            250.0,
            "the fresh 201 carries the hole distance"
        );
        drop(tester);
    }

    /// With the delay off, a shot's 200 is the last word: no 202, no 201.
    #[tokio::test]
    async fn without_the_delay_the_shot_ack_is_the_last_word() {
        let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let tester = Tester::spawn(|| {});
        lock(&tester.shared).gspro_ready_delay = None;
        let ip = "127.0.0.1".to_string();
        tester.command(Command::Start { ip, port });
        while lock(&tester.shared).status != Status::Listening {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        assert_eq!(read_objects(&mut stream, 1).await[0]["Code"], 201);
        stream.write_all(SHOT.as_bytes()).await.unwrap();
        assert_eq!(read_objects(&mut stream, 1).await[0]["Code"], 200);
        let mut buf = [0u8; 8];
        let nothing = tokio::time::timeout(Duration::from_millis(600), stream.read(&mut buf)).await;
        assert!(nothing.is_err(), "no 202 or 201 follows: {nothing:?}");
        drop(tester);
    }
}
