//! Both videos of a shot, from their announcements to the files in its folder,
//! against a unit that serves one client at a time like the real one.

use super::*;
use crate::launch_monitor::mlm2pro::bootstrap::serve_server_seed;
use crate::launch_monitor::mlm2pro::curvezmq::tests::{
    accept_curve_handshake, read_client_message, send_message, AcceptedCurve,
};
use crate::launch_monitor::mlm2pro::curvezmq::z85_encode;
use crate::launch_monitor::mlm2pro::file_transfer::{crc32, ZmqClipSource};
use crate::measurement::ShotRecord;
use crate::state::BackendCommand;
use crate::video::{ShotClipAnnouncement, ShotClipDownload, ShotClipSource};
use crypto_box::SecretKey;
use rand::rngs::OsRng;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use tokio::net::TcpListener;
use tokio::sync::mpsc::UnboundedReceiver;

const SWING: &str = "/userdata/riff/videos/RIFF_1.mp4";
const IMPACT: &str = "/userdata/riff/RIFF_1.zip";

/// Files requested so far, one entry per connection.
type Requests = Arc<Mutex<Vec<String>>>;

/// Serves `files`. The first `broken` connections get out of step after one
/// chunk, as if another client had restarted their transfer. Like the real unit,
/// it answers nobody else until a transfer was stopped, even a complete one.
async fn run_unit(
    listener: TcpListener,
    server_private: SecretKey,
    files: HashMap<String, Vec<u8>>,
    broken: usize,
    requests: Requests,
) {
    let mut held = false;
    loop {
        // The next client is only let in once this one is gone.
        let AcceptedCurve {
            mut stream,
            curve_box,
            ..
        } = accept_curve_handshake(&listener, &server_private).await;
        let mut nonce = 2;
        let mut file: Option<(&Vec<u8>, usize)> = None;
        let mut open = [0u8; 1];
        while stream.peek(&mut open).await.is_ok_and(|n| n > 0) {
            let plain = read_client_message(&mut stream, &curve_box).await;
            let message: Value = serde_json::from_slice(&plain[1..]).unwrap();
            if let Some(name) = message["filename"].as_str() {
                let size = message["chunk_size"].as_u64().unwrap() as usize;
                file = Some((&files[name], size));
                requests.lock().unwrap().push(name.to_string());
                continue;
            }
            if message["stop_transfer"] == true {
                held = false;
                continue;
            }
            if held {
                continue;
            }
            let (data, size) = file.expect("a file first");
            let mut index = message["chunk_index"].as_u64().unwrap() as usize;
            if requests.lock().unwrap().len() <= broken && index > 0 {
                index = 0;
            }
            let chunks: Vec<&[u8]> = data.chunks(size).collect();
            let info = json!({
                "chunk_index": index,
                "crc32_checksum": crc32(chunks[index]),
                "last_chunk": index + 1 == chunks.len()
            })
            .to_string();
            for (more, part) in [(1u8, info.as_bytes()), (0, chunks[index])] {
                let plain = [&[more], part].concat();
                send_message(&mut stream, &curve_box, nonce, &plain).await;
                nonce += 1;
            }
            held = index + 1 == chunks.len();
        }
    }
}

struct Unit {
    ports: TransferPorts,
    requests: Requests,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Unit {
    async fn start(files: &[(&str, &[u8])], broken: usize) -> Self {
        let server_private = SecretKey::generate(&mut OsRng);
        let server_z85 = z85_encode(server_private.public_key().as_bytes());
        let data = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let keys = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ports = TransferPorts {
            data: data.local_addr().unwrap().port(),
            seed: keys.local_addr().unwrap().port(),
        };
        let files = files
            .iter()
            .map(|(name, data)| (name.to_string(), data.to_vec()))
            .collect();
        let requests = Requests::default();
        let tasks = vec![
            tokio::spawn(run_unit(
                data,
                server_private,
                files,
                broken,
                requests.clone(),
            )),
            tokio::spawn(async move {
                loop {
                    serve_server_seed(&keys, &server_z85).await;
                }
            }),
        ];
        Self {
            ports,
            requests,
            tasks,
        }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|t| t.abort());
    }
}

fn test_ctx(tag: &str) -> (SharedContext, UnboundedReceiver<BackendCommand>, PathBuf) {
    let temp_guard = crate::testdirs::TempDirGuard::new(&format!("shot-video-{tag}"));
    let dir = temp_guard.path().to_path_buf();
    std::fs::create_dir_all(&dir).unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    (SharedContext::new_in_dir(dir.clone(), tx), rx, dir)
}

fn swing() -> Vec<u8> {
    (0..200_000u32).map(|i| (i % 251) as u8).collect()
}

/// What the unit stores for Impact Vision.
fn impact_zip() -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for n in [2, 0, 3, 1u8] {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(64, 48, image::Rgb([n * 60, 100, 50]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let name = format!("RIFF_1/gscamOuts/frame_{n}_exp_8_gain_1.png");
        zip.start_file(name, options).unwrap();
        zip.write_all(png.get_ref()).unwrap();
    }
    zip.start_file("RIFF_1/algoResult.json", options).unwrap();
    zip.write_all(b"{}").unwrap();
    zip.finish().unwrap().into_inner()
}

async fn next_clip(rx: &mut UnboundedReceiver<BackendCommand>) -> ShotClipDownload {
    let wait = async {
        loop {
            if let BackendCommand::ShotClipReady(clip) = rx.recv().await.expect("open") {
                return clip;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .expect("a clip arrives")
}

/// Runs the real ffmpeg; skipped where it is missing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_videos_of_a_shot_arrive_although_the_unit_serves_one_client() {
    if crate::video::find_ffmpeg_for_host().is_none() {
        eprintln!("skipped: no ffmpeg");
        return;
    }
    let (swing, zip) = (swing(), impact_zip());
    // The very first connection breaks off as in the field.
    let unit = Unit::start(&[(SWING, &swing), (IMPACT, &zip)], 1).await;
    let (ctx, mut rx, dir) = test_ctx("both");
    ctx.record_shot(ShotRecord {
        shot_number: 1,
        result: "Good".into(),
        club: "7I".into(),
        smash_factor: 1.4,
        club_speed: 80.0,
        ball_speed: 112.0,
        spin_axis: 0.0,
        spin_rate: 6000.0,
        hla: 0.0,
        vla: 18.0,
        back_spin: 6000.0,
        side_spin: 0.0,
        attack_angle: None,
        club_path: None,
        ..Default::default()
    });
    let mut client = RdcZmqClient::new(ctx.clone());
    client.transfer_ports = unit.ports;

    let event =
        |id: u64, name: &str| json!({ "EventID": id, "Data": { "FileName": name, "Fps": 40 } });
    client.handle_file_ready(&event(9012, SWING), "127.0.0.1");
    while unit.requests().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    client.handle_riff_ready(&event(9002, IMPACT), "127.0.0.1");

    for (angle, slot) in [(1, "angle_1.mp4"), (2, "angle_2.mp4")] {
        let clip = next_clip(&mut rx).await;
        assert_eq!(clip.angle, Some(angle), "in the order they were announced");
        // As the backend does it.
        let attached = ctx.attach_shot_video(
            clip.shot_id.as_deref(),
            clip.fps,
            &clip.path,
            clip.angle,
            clip.impact_frame,
            crate::state::ClipExtras {
                overlay: clip.overlay.as_ref(),
                details: clip.details.as_deref(),
            },
        );
        let shot = ctx.snapshot().shot_store[0].clone();
        assert_eq!(attached.as_ref(), Some(&shot.id));
        assert_eq!(shot.video_count(), angle as usize);
        let path = crate::shot_store::shot_video_path(&ctx.shots_dir(), &shot, angle);
        let path = path.expect("in the folder of the shot");
        assert!(path.to_string_lossy().ends_with(slot), "{path:?}");
        if angle == 1 {
            assert_eq!(std::fs::read(path).unwrap(), swing);
        } else {
            assert!(std::fs::metadata(path).unwrap().len() > 0);
        }
        assert!(!clip.path.exists(), "the temporary file is gone");
    }
    // Started over once, and never two at a time: a waiting client would have
    // given up and come back.
    assert_eq!(unit.requests(), [SWING, SWING, IMPACT]);
    // The logger and the shot-store worker write asynchronously: flush and
    // drain before the folder goes.
    ctx.drain_shot_store();
    ctx.logger.flush_now();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transfer_that_keeps_failing_is_given_up_without_leftovers() {
    let unit = Unit::start(&[(SWING, &swing())], usize::MAX).await;
    let (shared, _rx, dir) = test_ctx("gives-up");
    let ctx = shared.clone();
    let folder = dir.join("clips");
    let clip = ShotClipAnnouncement {
        file_name: SWING.into(),
        fps: 40,
        shot_frame: 120,
    };
    let error = ZmqClipSource::new(shared, "127.0.0.1")
        .with_ports(unit.ports)
        .fetch_clip(clip, folder.join("clip.mp4"))
        .await
        .expect_err("never in step");
    let error = error.to_string();
    assert!(error.contains("expected 1, received 0"), "{error}");
    assert_eq!(
        unit.requests(),
        [SWING, SWING, SWING, SWING],
        "four attempts"
    );
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    // The logger and the shot-store worker write asynchronously: flush and
    // drain before the folder goes.
    ctx.drain_shot_store();
    ctx.logger.flush_now();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn downloads_wait_for_each_other() {
    let (shared, _rx, dir) = test_ctx("one");
    let ctx = shared.clone();
    let client = RdcZmqClient::new(shared);
    assert_eq!(client.file_transfer_sem.available_permits(), 1);
    // The logger and the shot-store worker write asynchronously: flush and
    // drain before the folder goes.
    ctx.drain_shot_store();
    ctx.logger.flush_now();
    let _ = std::fs::remove_dir_all(&dir);
}
