use super::protocol::{JsonObjectFramer, MAX_JSON_FRAME_BYTES};
use crate::state::{BackendCommand, RelayStatus, SharedContext};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::{sleep, Duration};

const MAX_RELAY_CLIENTS: usize = 16;
const RELAY_CLIENT_QUEUE_CAPACITY: usize = 64;

struct RelayClient {
    tx: mpsc::Sender<Arc<[u8]>>,
    task_handles: Vec<AbortHandle>,
}

/// One listener task. It stays in `active_run` from the moment its bind is
/// requested until it is stopped or superseded, even if the bind failed.
struct RelayRun {
    port: u16,
    cancel_tx: watch::Sender<bool>,
    accept_handle: JoinHandle<()>,
}

#[derive(Clone)]
pub struct OpenConnectRelay {
    ctx: SharedContext,
    clients: Arc<Mutex<HashMap<u64, RelayClient>>>,
    last_message: Arc<Mutex<String>>,
    /// `true` only while a listener is actually bound.
    running: Arc<AtomicBool>,
    relay_gen: Arc<AtomicU64>,
    next_id: Arc<AtomicU64>,
    /// Also serializes every `running` / `relay_gen` transition, so a listener
    /// that binds while it is being stopped can never report itself as running.
    active_run: Arc<Mutex<Option<RelayRun>>>,
    stopping_accepts: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl OpenConnectRelay {
    pub fn new(ctx: SharedContext) -> Self {
        Self {
            ctx,
            clients: Arc::new(Mutex::new(HashMap::new())),
            last_message: Arc::new(Mutex::new(String::new())),
            running: Arc::new(AtomicBool::new(false)),
            relay_gen: Arc::new(AtomicU64::new(0)),
            next_id: Arc::new(AtomicU64::new(1)),
            active_run: Arc::new(Mutex::new(None)),
            stopping_accepts: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn set_last_message(&self, msg: String) {
        if let Ok(mut guard) = self.last_message.lock() {
            *guard = msg;
        }
    }

    pub fn broadcast(&self, msg: &str) {
        if !self.running.load(Ordering::SeqCst) || msg.is_empty() {
            return;
        }
        self.ctx.logger.debug("OpenConnectServer: Sending message");
        self.ctx.logger.debug(msg);
        let bytes: Arc<[u8]> = Arc::from(msg.as_bytes());
        let mut dropped_full = 0usize;
        if let Ok(mut guard) = self.clients.lock() {
            guard.retain(|_, client| match client.tx.try_send(Arc::clone(&bytes)) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    dropped_full += 1;
                    true
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    for handle in &client.task_handles {
                        handle.abort();
                    }
                    false
                }
            });
        }
        if dropped_full > 0 {
            self.ctx.logger.warn(format!(
                "OpenConnectServer: Dropped broadcast for {dropped_full} slow relay client(s) (queue full)."
            ));
        }
    }

    fn abort_and_clear_clients(&self) {
        let drained: Vec<RelayClient> = self
            .clients
            .lock()
            .map(|mut guard| guard.drain().map(|(_, c)| c).collect())
            .unwrap_or_default();
        for client in drained {
            for handle in client.task_handles {
                handle.abort();
            }
        }
    }

    fn lock_run(&self) -> std::sync::MutexGuard<'_, Option<RelayRun>> {
        self.active_run.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the relay is bound and accepting clients.
    #[cfg(test)]
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn stop(&self) {
        let prev_run = {
            let mut guard = self.lock_run();
            self.relay_gen.fetch_add(1, Ordering::SeqCst);
            self.running.store(false, Ordering::SeqCst);
            self.ctx.set_relay_status(RelayStatus::Stopped);
            guard.take()
        };
        if let Some(run) = prev_run {
            let _ = run.cancel_tx.send(true);
            run.accept_handle.abort();
            if let Ok(mut slot) = self.stopping_accepts.lock() {
                slot.push(run.accept_handle);
            }
            self.ctx.logger.info("OpenConnectServer: Relay stopped.");
        }
        self.abort_and_clear_clients();
    }

    /// Listen on `port`. Does nothing when a listener for that port is already
    /// bound or binding; a previously failed bind is retried.
    pub fn start(&self, port: u16) {
        let mut run_guard = self.lock_run();
        if run_guard
            .as_ref()
            .is_some_and(|run| run.port == port && !run.accept_handle.is_finished())
        {
            return;
        }

        let mut prev_accepts: Vec<JoinHandle<()>> = self
            .stopping_accepts
            .lock()
            .map(|mut slot| std::mem::take(&mut *slot))
            .unwrap_or_default();
        if let Some(prev_run) = run_guard.take() {
            let _ = prev_run.cancel_tx.send(true);
            prev_run.accept_handle.abort();
            prev_accepts.push(prev_run.accept_handle);
        }
        self.abort_and_clear_clients();

        let my_gen = self.relay_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.running.store(false, Ordering::SeqCst);
        self.ctx.set_relay_status(RelayStatus::Starting(port));

        let (cancel_tx, mut cancel_rx) = watch::channel(false);

        let ctx = self.ctx.clone();
        let clients = self.clients.clone();
        let last_message = self.last_message.clone();
        let running = self.running.clone();
        let relay_gen = self.relay_gen.clone();
        let active_run = self.active_run.clone();
        let next_id = self.next_id.clone();

        let accept_handle = tokio::spawn(async move {
            // Wait for any aborted previous listener task to drop its TcpListener
            // before rebinding, preventing transient EADDRINUSE on port restart.
            for prev in prev_accepts {
                let _ = prev.await;
            }

            if relay_gen.load(Ordering::SeqCst) != my_gen || *cancel_rx.borrow() {
                return;
            }

            let bind_addr = format!("0.0.0.0:{port}");
            let bound = TcpListener::bind(&bind_addr).await;
            {
                let _run = active_run.lock().unwrap_or_else(|e| e.into_inner());
                if relay_gen.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                running.store(bound.is_ok(), Ordering::SeqCst);
                // Port 0 lets the OS pick; report the port actually bound.
                ctx.set_relay_status(match &bound {
                    Ok(listener) => RelayStatus::Listening(
                        listener
                            .local_addr()
                            .map(|addr| addr.port())
                            .unwrap_or(port),
                    ),
                    Err(e) => RelayStatus::Failed(bind_error_text(port, e)),
                });
            }
            let listener = match bound {
                Ok(l) => l,
                Err(e) => {
                    ctx.logger.error(format!(
                        "OpenConnectServer: failed to bind {bind_addr}: {e}"
                    ));
                    ctx.show_snackbar(
                        format!("Connector relay not started: {}", bind_error_text(port, &e)),
                        6,
                    );
                    return;
                }
            };
            let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
            ctx.logger.info(format!(
                "OpenConnectServer: Starting server on port: {bound_port}"
            ));

            loop {
                if relay_gen.load(Ordering::SeqCst) != my_gen || *cancel_rx.borrow() {
                    break;
                }

                let accept = tokio::select! {
                    biased;
                    res = cancel_rx.changed() => {
                        if res.is_err() || *cancel_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                    res = listener.accept() => res,
                };
                let (stream, _) = match accept {
                    Ok(v) => v,
                    Err(e) => {
                        if relay_gen.load(Ordering::SeqCst) == my_gen {
                            ctx.logger
                                .error(format!("OpenConnectServer: accept error: {e}"));
                        }
                        continue;
                    }
                };

                let at_capacity = clients
                    .lock()
                    .map(|g| g.len() >= MAX_RELAY_CLIENTS)
                    .unwrap_or(false);
                if at_capacity {
                    ctx.logger.warn(format!(
                        "OpenConnectServer: Rejecting relay client; max capacity ({MAX_RELAY_CLIENTS}) reached."
                    ));
                    drop(stream);
                    continue;
                }

                let _ = stream.set_nodelay(true);
                let client_id = next_id.fetch_add(1, Ordering::SeqCst);
                ctx.logger.info(format!(
                    "OpenConnectServer: TCP session with Id {client_id} connected!"
                ));

                let (mut reader, mut writer) = stream.into_split();
                let (tx, mut rx) = mpsc::channel::<Arc<[u8]>>(RELAY_CLIENT_QUEUE_CAPACITY);
                let (client_cancel_tx, mut client_cancel_rx_w) = watch::channel(false);
                let mut client_cancel_rx_open = client_cancel_tx.subscribe();
                let mut client_cancel_rx_r = client_cancel_tx.subscribe();

                // Send opening message after 1s if available
                let last_msg_clone = last_message.clone();
                let ctx_open = ctx.clone();
                let tx_open = tx.clone();
                let mut cancel_rx_open = cancel_rx.clone();
                let open_handle = tokio::spawn(async move {
                    tokio::select! {
                        biased;
                        _ = cancel_rx_open.changed() => return,
                        _ = client_cancel_rx_open.changed() => return,
                        _ = sleep(Duration::from_secs(1)) => {}
                    }
                    if *cancel_rx_open.borrow() || *client_cancel_rx_open.borrow() {
                        return;
                    }
                    let msg = last_msg_clone.lock().map(|g| g.clone()).unwrap_or_default();
                    if !msg.is_empty() {
                        ctx_open.logger.debug("OpenConnectServer: Sending message");
                        ctx_open.logger.debug(&msg);
                        let _ = tx_open.try_send(Arc::from(msg.as_bytes()));
                    }
                });
                let open_abort = open_handle.abort_handle();

                let mut cancel_rx_w = cancel_rx.clone();
                let client_cancel_tx_w = client_cancel_tx.clone();
                let writer_handle = tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            biased;
                            res = cancel_rx_w.changed() => {
                                if res.is_err() || *cancel_rx_w.borrow() {
                                    break;
                                }
                            }
                            res = client_cancel_rx_w.changed() => {
                                if res.is_err() || *client_cancel_rx_w.borrow() {
                                    break;
                                }
                            }
                            maybe_bytes = rx.recv() => {
                                let Some(bytes) = maybe_bytes else {
                                    break;
                                };
                                if writer.write_all(&bytes).await.is_err() {
                                    let _ = client_cancel_tx_w.send(true);
                                    break;
                                }
                            }
                        }
                    }
                    let _ = writer.shutdown().await;
                });
                let writer_abort = writer_handle.abort_handle();

                let ctx_r = ctx.clone();
                let clients_r = clients.clone();
                let last_message_r = last_message.clone();
                let mut cancel_rx_r = cancel_rx.clone();
                let open_abort_r = open_abort.clone();
                let writer_abort_r = writer_abort.clone();
                let reader_handle = tokio::spawn(async move {
                    let mut framer = JsonObjectFramer::new();
                    let mut buf = vec![0u8; 4096];
                    loop {
                        let read_res = tokio::select! {
                            biased;
                            res = cancel_rx_r.changed() => {
                                if res.is_err() || *cancel_rx_r.borrow() {
                                    break;
                                }
                                continue;
                            }
                            res = client_cancel_rx_r.changed() => {
                                if res.is_err() || *client_cancel_rx_r.borrow() {
                                    break;
                                }
                                continue;
                            }
                            res = reader.read(&mut buf) => res,
                        };
                        match read_res {
                            Ok(0) => break,
                            Ok(n) => {
                                ctx_r
                                    .logger
                                    .debug(format!("OpenConnectServer: received {n} bytes"));
                                let messages = framer.push(&buf[..n]);
                                let dropped = framer.take_overflow_count();
                                if dropped > 0 {
                                    ctx_r.logger.warn(format!(
                                        "OpenConnectServer: Dropped {dropped} oversized/unterminated JSON frame(s) from client {client_id} (> {MAX_JSON_FRAME_BYTES} bytes)"
                                    ));
                                }
                                for msg in messages {
                                    if let Ok(mut last) = last_message_r.lock() {
                                        *last = msg.clone();
                                    }
                                    ctx_r.send(BackendCommand::SendRawOpenConnectJson(msg));
                                }
                            }
                            Err(e) => {
                                ctx_r
                                    .logger
                                    .error(format!("OpenConnectServer: socket error: {e}"));
                                break;
                            }
                        }
                    }
                    let _ = client_cancel_tx.send(true);
                    open_abort_r.abort();
                    writer_abort_r.abort();
                    if let Ok(mut guard) = clients_r.lock() {
                        guard.remove(&client_id);
                    }
                    ctx_r
                        .logger
                        .info(format!("OpenConnectServer: disconnected {client_id}"));
                });
                let reader_abort = reader_handle.abort_handle();

                let task_handles = vec![open_abort, writer_abort, reader_abort];
                let to_abort = if let Ok(mut guard) = clients.lock() {
                    if relay_gen.load(Ordering::SeqCst) != my_gen
                        || *cancel_rx.borrow()
                        || guard.len() >= MAX_RELAY_CLIENTS
                    {
                        Some(task_handles)
                    } else {
                        guard.insert(
                            client_id,
                            RelayClient {
                                tx: tx.clone(),
                                task_handles,
                            },
                        );
                        None
                    }
                } else {
                    Some(task_handles)
                };
                // A client that joins mid-session is told nothing: Pureplay's
                // written permission keeps the session out of the relay
                // clients entirely, and OpenConnect messages pass through as
                // they arrive.
                if let Some(handles) = to_abort {
                    for handle in handles {
                        handle.abort();
                    }
                    if relay_gen.load(Ordering::SeqCst) != my_gen || *cancel_rx.borrow() {
                        break;
                    }
                }
            }
        });

        *run_guard = Some(RelayRun {
            port,
            cancel_tx,
            accept_handle,
        });
    }
}

/// User-facing reason a relay port could not be opened.
fn bind_error_text(port: u16, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::AddrInUse => {
            format!("port {port} is already in use by another program")
        }
        std::io::ErrorKind::PermissionDenied => format!(
            "no permission to open port {port} (this system may reserve ports below 1024; \
             try a higher port)"
        ),
        _ => format!("port {port} could not be opened ({e})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    fn test_relay() -> (
        crate::testdirs::TempDirGuard,
        OpenConnectRelay,
        mpsc::UnboundedReceiver<BackendCommand>,
    ) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        // The guard is returned first so callers bind it first: it drops
        // last, after the context that uses the folder.
        let guard = crate::testdirs::TempDirGuard::new("relay-test");
        let relay = OpenConnectRelay::new(SharedContext::new_in_dir(
            guard.path().to_path_buf(),
            cmd_tx,
        ));
        (guard, relay, cmd_rx)
    }

    async fn wait_status(relay: &OpenConnectRelay, want: impl Fn(&RelayStatus) -> bool) {
        for _ in 0..200 {
            if want(&relay.ctx.snapshot().relay_status) {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("relay stuck at {:?}", relay.ctx.snapshot().relay_status);
    }

    /// A port that cannot be bound must be reported, never shown as running,
    /// and must work once it is free and the relay is started again.
    #[tokio::test]
    async fn relay_runs_only_after_a_successful_bind() {
        let blocker = TcpListener::bind("0.0.0.0:0").await.unwrap();
        let port = blocker.local_addr().unwrap().port();
        let (_guard, relay, _rx) = test_relay();

        relay.start(port);
        assert!(!relay.is_running(), "not running before the bind");
        wait_status(&relay, |s| matches!(s, RelayStatus::Failed(_))).await;
        assert!(!relay.is_running());
        let snackbar = relay
            .ctx
            .snapshot()
            .snackbar
            .expect("bind error is shown")
            .0;
        assert!(snackbar.contains(&port.to_string()), "{snackbar}");

        drop(blocker);
        relay.start(port);
        wait_status(&relay, |s| *s == RelayStatus::Listening(port)).await;
        assert!(relay.is_running());
        let _client = connect_with_retry(port).await;

        relay.stop();
        assert!(!relay.is_running());
        assert_eq!(relay.ctx.snapshot().relay_status, RelayStatus::Stopped);
    }

    /// Stopping before the listener task has run must leave it stopped.
    #[tokio::test]
    async fn stop_wins_over_a_pending_bind() {
        let (_guard, relay, _rx) = test_relay();
        relay.start(0);
        relay.stop();
        sleep(Duration::from_millis(100)).await;
        assert!(!relay.is_running());
        assert_eq!(relay.ctx.snapshot().relay_status, RelayStatus::Stopped);
    }

    async fn connect_with_retry(port: u16) -> TcpStream {
        let addr = format!("127.0.0.1:{port}");
        for _ in 0..40 {
            if let Ok(s) = TcpStream::connect(&addr).await {
                return s;
            }
            sleep(Duration::from_millis(25)).await;
        }
        panic!("relay failed to accept on {addr}");
    }

    #[tokio::test]
    async fn relay_frames_split_and_coalesced_json_and_restarts_cleanly() {
        let probe = TcpListener::bind("0.0.0.0:0").await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let (_guard, relay, mut cmd_rx) = test_relay();

        relay.start(port);
        let mut client = connect_with_retry(port).await;
        client
            .write_all(br#"{"Code":201,"Player":{"Club":"7I"}"#)
            .await
            .unwrap();
        sleep(Duration::from_millis(30)).await;
        client.write_all(br#"}{"Code":200}"#).await.unwrap();

        let mut received = Vec::new();
        for _ in 0..2 {
            let cmd = tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
                .await
                .unwrap()
                .unwrap();
            match cmd {
                BackendCommand::SendRawOpenConnectJson(s) => received.push(s),
                other => panic!("unexpected command: {other:?}"),
            }
        }
        assert_eq!(
            received,
            vec![r#"{"Code":201,"Player":{"Club":"7I"}}"#, r#"{"Code":200}"#]
        );

        // Stop and immediately restart on the same port without EADDRINUSE.
        relay.stop();
        relay.start(port);
        let _client2 = connect_with_retry(port).await;
        relay.stop();
    }
}
