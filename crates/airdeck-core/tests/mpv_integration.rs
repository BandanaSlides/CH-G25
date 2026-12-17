use airdeck_core::{
    AirDeckCore, AirStatus, CoreCommand, MpvOutputMode, ScheduleStore, SegmentKind,
};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn generate_test_mp4(dest: &Path, duration_secs: f32, freq_hz: u32) -> bool {
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("color=c=0x112233:s=320x180:d={duration_secs}"),
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency={freq_hz}:duration={duration_secs}"),
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(dest)
        .status();
    matches!(status, Ok(s) if s.success())
}

#[test]
fn real_libmpv_playback_indexing_breaks_and_rebind() {
    let tmp = TempDir::new().unwrap();
    let media_root = tmp.path().join("media");
    let shows_dir = media_root.join("shows");
    let ads_dir = media_root.join("commercials");
    let cfg_dir = tmp.path().join("config");
    fs::create_dir_all(&shows_dir).unwrap();
    fs::create_dir_all(&ads_dir).unwrap();

    let show1 = shows_dir.join("ep01_pilot.mp4");
    let show2 = shows_dir.join("ep02_finale.mp4");
    let ad1 = ads_dir.join("retro_spot.mp4");

    if !generate_test_mp4(&show1, 2.0, 440)
        || !generate_test_mp4(&show2, 2.0, 523)
        || !generate_test_mp4(&ad1, 1.5, 660)
    {
        // Skip only if ffmpeg is unavailable in some minimal CI environment
        eprintln!("ffmpeg not available; skipping real libmpv media generation test");
        return;
    }

    let store = ScheduleStore::with_dir(cfg_dir.clone());
    let core = AirDeckCore::start_with_mpv(MpvOutputMode::HeadlessNull, store.clone()).unwrap();

    // 1. Index local media folder (zero-cloud)
    core.dispatch(CoreCommand::AddIndexedFolder(media_root.clone()))
        .unwrap();
    let snap = core.snapshot();
    assert_eq!(snap.library_items.len(), 3);
    assert_eq!(snap.rundown.len(), 2);
    assert_eq!(snap.commercial_pool.len(), 1);
    assert_eq!(snap.commercial_pool[0].kind, SegmentKind::Commercial);
    assert!(snap.rundown[0].duration_secs.unwrap_or(0.0) > 1.0);

    // 2. Direct TAKE on show1 via real libmpv
    let seg1_id = snap.rundown[0].id;
    core.dispatch(CoreCommand::TakeSegment(seg1_id)).unwrap();

    // Wait up to 3s for real libmpv to report duration/time-pos
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut loaded_ok = false;
    while Instant::now() < deadline {
        let s = core.snapshot();
        if s.duration > 1.0 && s.air_status == AirStatus::OnAir {
            loaded_ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(loaded_ok, "expected real libmpv to load and decode MP4 clip");
    assert!(core.snapshot().chyron.visible);

    // 3. Trigger on-demand commercial break pod and return to program
    core.dispatch(CoreCommand::TriggerBreakNow {
        max_duration_secs: Some(90.0),
    })
    .unwrap();
    let break_snap = core.snapshot();
    assert_eq!(break_snap.air_status, AirStatus::AdBreak);
    assert!(break_snap.break_status.in_break);
    assert_eq!(break_snap.break_status.clip_count, 1);

    core.dispatch(CoreCommand::ReturnFromBreak).unwrap();
    assert_eq!(core.snapshot().air_status, AirStatus::OnAir);
    assert_eq!(core.snapshot().now_playing.unwrap().id, seg1_id);

    core.shutdown();

    // 4. Move ep02 into a subfolder and delete ep01, then relaunch to verify startup re-binding & missing guard
    let moved_dir = media_root.join("moved");
    fs::create_dir_all(&moved_dir).unwrap();
    fs::rename(&show2, moved_dir.join("ep02_finale.mp4")).unwrap();
    fs::remove_file(&show1).unwrap();

    let core2 = AirDeckCore::start_with_mpv(MpvOutputMode::HeadlessNull, store).unwrap();
    let snap2 = core2.snapshot();
    assert_eq!(snap2.rebind_report.rebound_count, 1);
    assert_eq!(snap2.rebind_report.missing_count, 1);
    assert!(!snap2.rundown[0].is_playable(), "deleted file must be flagged missing");
    assert!(snap2.rundown[1].is_playable(), "moved file must auto-rebind");
    core2.shutdown();
}
