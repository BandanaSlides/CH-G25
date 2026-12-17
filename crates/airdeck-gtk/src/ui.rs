use airdeck_core::{
    format_timecode, AirDeckCore, AirStatus, BreakPolicy, BugOpacity, CastState, CastTargetKind,
    CoreCommand, CoreEvent, CoreSnapshot, OperatingMode, SegmentKind,
};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Adjustment, Align, Application, ApplicationWindow, Box as GtkBox, Button, CheckButton,
    DragSource, DropTarget, Entry, EventControllerKey, EventControllerMotion, FileDialog, Label,
    Orientation, Overlay, Scale, ScrolledWindow, SearchEntry, Separator, SpinButton, Stack,
    StackSwitcher, Widget, Window,
};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tracing::warn;

use crate::external_tv::{detect_gdk_displays, ExternalTvWindow, SharedExternalTv};
use crate::stage_gl::BroadcastStage;

/// Build and present the primary AirDeck native GTK4 desktop window.
pub fn build_ui(app: &Application, core: Arc<AirDeckCore>) {
    crate::style::install_css();

    let window = ApplicationWindow::builder()
        .application(app)
        .title("AirDeck — Broadcast Media Player")
        .default_width(1280)
        .default_height(740)
        .build();
    window.add_css_class("airdeck-window");

    // Push detected GDK4 monitors into core immediately for Cast to TV secondary-display output
    let initial_displays = detect_gdk_displays();
    let _ = core.dispatch(CoreCommand::UpdateDetectedDisplays(initial_displays));

    let root_vbox = GtkBox::new(Orientation::Vertical, 0);
    root_vbox.set_hexpand(true);
    root_vbox.set_vexpand(true);

    // -------------------------------------------------------------------------
    // 1. Compact Header Bar (live-editable channel label, air status, toggles)
    // -------------------------------------------------------------------------
    let header_bar = GtkBox::new(Orientation::Horizontal, 8);
    header_bar.add_css_class("compact-header");

    let channel_entry = Entry::new();
    channel_entry.add_css_class("channel-entry");
    channel_entry.set_text(&core.snapshot().channel_label);
    channel_entry.set_tooltip_text(Some("Live-editable channel / feed label (press Enter)"));

    let status_pill = Label::new(Some("○ STANDBY"));
    status_pill.add_css_class("status-pill");
    status_pill.add_css_class("status-standby");

    let mode_btn = Button::with_label("CHANNEL");
    mode_btn.add_css_class("header-btn");
    mode_btn.set_tooltip_text(Some("Toggle Channel / Rundown Mode vs. Standard Media Player Mode (G)"));

    let header_spacer = GtkBox::new(Orientation::Horizontal, 0);
    header_spacer.set_hexpand(true);

    let now_playing_header = Label::new(Some("Drop media or open Rundown (R)"));
    now_playing_header.add_css_class("standby-subtitle");
    now_playing_header.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    now_playing_header.set_max_width_chars(46);

    let cast_header_btn = Button::with_label("Cast to TV");
    cast_header_btn.add_css_class("header-btn");
    cast_header_btn.set_tooltip_text(Some("Route stage to external TV display or DLNA/Chromecast (T)"));

    let fullscreen_header_btn = Button::with_label("TV Mode");
    fullscreen_header_btn.add_css_class("header-btn");
    fullscreen_header_btn.set_tooltip_text(Some("Toggle Fullscreen / TV Mode (F)"));

    let drawer_toggle_btn = Button::with_label("Rundown ▸");
    drawer_toggle_btn.add_css_class("header-btn");
    drawer_toggle_btn.set_tooltip_text(Some("Toggle Rundown & Library drawer (R / Tab)"));

    header_bar.append(&channel_entry);
    header_bar.append(&status_pill);
    header_bar.append(&mode_btn);
    header_bar.append(&header_spacer);
    header_bar.append(&now_playing_header);
    header_bar.append(&cast_header_btn);
    header_bar.append(&fullscreen_header_btn);
    header_bar.append(&drawer_toggle_btn);
    root_vbox.append(&header_bar);

    // -------------------------------------------------------------------------
    // 2. Main Split Body: Stage-First Viewport (95%+) + Collapsible Drawer
    // -------------------------------------------------------------------------
    let body_hbox = GtkBox::new(Orientation::Horizontal, 0);
    body_hbox.set_hexpand(true);
    body_hbox.set_vexpand(true);

    let stage_overlay = Overlay::new();
    stage_overlay.add_css_class("stage-backdrop");
    stage_overlay.set_hexpand(true);
    stage_overlay.set_vexpand(true);

    let stage = BroadcastStage::new(Arc::clone(&core));
    let main_stage_host = GtkBox::new(Orientation::Vertical, 0);
    main_stage_host.set_hexpand(true);
    main_stage_host.set_vexpand(true);
    main_stage_host.append(&stage.gl_area);
    stage_overlay.set_child(Some(&main_stage_host));

    // Standby / Cast-to-External-TV Placeholder Overlay
    let standby_box = GtkBox::new(Orientation::Vertical, 10);
    standby_box.add_css_class("standby-card");
    standby_box.set_halign(Align::Center);
    standby_box.set_valign(Align::Center);

    let standby_title = Label::new(Some("AIRDECK BROADCAST DECK"));
    standby_title.add_css_class("standby-title");
    let standby_sub = Label::new(Some(
        "Drop local video/audio files onto the stage, open a stream URL, or press R for Rundown & Library",
    ));
    standby_sub.add_css_class("standby-subtitle");

    let standby_actions = GtkBox::new(Orientation::Horizontal, 8);
    standby_actions.set_halign(Align::Center);
    let standby_open_btn = Button::with_label("Open Media File…");
    standby_open_btn.add_css_class("hud-btn");
    let standby_folder_btn = Button::with_label("Index Local Folder…");
    standby_folder_btn.add_css_class("hud-btn");
    let standby_drawer_btn = Button::with_label("Open Rundown (R)");
    standby_drawer_btn.add_css_class("hud-btn");
    standby_actions.append(&standby_open_btn);
    standby_actions.append(&standby_folder_btn);
    standby_actions.append(&standby_drawer_btn);

    standby_box.append(&standby_title);
    standby_box.append(&standby_sub);
    standby_box.append(&standby_actions);
    stage_overlay.add_overlay(&standby_box);

    // Toast notification overlay (top center)
    let toast_label = Label::new(None);
    toast_label.add_css_class("toast-banner");
    toast_label.set_halign(Align::Center);
    toast_label.set_valign(Align::Start);
    toast_label.set_visible(false);
    toast_label.set_can_target(false);
    stage_overlay.add_overlay(&toast_label);

    // Commercial Break Countdown Banner (top left)
    let break_banner = GtkBox::new(Orientation::Horizontal, 10);
    break_banner.add_css_class("break-banner");
    break_banner.set_halign(Align::Start);
    break_banner.set_valign(Align::Start);
    break_banner.set_visible(false);

    let break_text_col = GtkBox::new(Orientation::Vertical, 2);
    let break_title_lbl = Label::new(Some("◆ AD BREAK • 00:00"));
    break_title_lbl.add_css_class("break-banner-title");
    break_title_lbl.set_halign(Align::Start);
    let break_sub_lbl = Label::new(Some("CLIP 1/1"));
    break_sub_lbl.add_css_class("break-banner-sub");
    break_sub_lbl.set_halign(Align::Start);
    break_text_col.append(&break_title_lbl);
    break_text_col.append(&break_sub_lbl);

    let return_air_btn = Button::with_label("RETURN TO AIR");
    return_air_btn.add_css_class("small-btn");
    return_air_btn.add_css_class("take-btn");
    break_banner.append(&break_text_col);
    break_banner.append(&return_air_btn);
    stage_overlay.add_overlay(&break_banner);

    // Corner Channel Bug / Mark (top right)
    let bug_box = GtkBox::new(Orientation::Horizontal, 6);
    bug_box.add_css_class("channel-bug");
    bug_box.add_css_class("bug-70");
    bug_box.set_halign(Align::End);
    bug_box.set_valign(Align::Start);
    bug_box.set_can_target(false);
    let bug_label = Label::new(Some(&core.snapshot().channel_label));
    bug_label.add_css_class("channel-bug-label");
    bug_box.append(&bug_label);
    stage_overlay.add_overlay(&bug_box);

    // Lower-Third Chyron (bottom left)
    let chyron_box = GtkBox::new(Orientation::Vertical, 2);
    chyron_box.add_css_class("chyron-box");
    chyron_box.set_halign(Align::Start);
    chyron_box.set_valign(Align::End);
    chyron_box.set_can_target(false);

    let chyron_badge = Label::new(Some("PROGRAM"));
    chyron_badge.add_css_class("chyron-badge");
    chyron_badge.set_halign(Align::Start);
    let chyron_title = Label::new(Some(""));
    chyron_title.add_css_class("chyron-title");
    chyron_title.set_halign(Align::Start);
    let chyron_subtitle = Label::new(Some(""));
    chyron_subtitle.add_css_class("chyron-subtitle");
    chyron_subtitle.set_halign(Align::Start);
    chyron_box.append(&chyron_badge);
    chyron_box.append(&chyron_title);
    chyron_box.append(&chyron_subtitle);
    stage_overlay.add_overlay(&chyron_box);

    // -------------------------------------------------------------------------
    // 3. Auto-Hiding Transport HUD (bottom overlay, fades after ~2.5s idle)
    // -------------------------------------------------------------------------
    let hud_box = GtkBox::new(Orientation::Vertical, 6);
    hud_box.add_css_class("transport-hud");
    hud_box.add_css_class("hud-visible");
    hud_box.set_halign(Align::Fill);
    hud_box.set_valign(Align::End);

    // Scrubbable timeline row
    let timeline_row = GtkBox::new(Orientation::Horizontal, 8);
    let elapsed_lbl = Label::new(Some("00:00"));
    elapsed_lbl.add_css_class("hud-timecode");
    let seek_adj = Adjustment::new(0.0, 0.0, 100.0, 1.0, 5.0, 0.0);
    let seek_scale = Scale::new(Orientation::Horizontal, Some(&seek_adj));
    seek_scale.set_hexpand(true);
    seek_scale.set_draw_value(false);
    let duration_lbl = Label::new(Some("00:00"));
    duration_lbl.add_css_class("hud-timecode");
    timeline_row.append(&elapsed_lbl);
    timeline_row.append(&seek_scale);
    timeline_row.append(&duration_lbl);
    hud_box.append(&timeline_row);

    // Transport buttons row
    let controls_row = GtkBox::new(Orientation::Horizontal, 6);
    let prev_btn = Button::with_label("⏮");
    prev_btn.add_css_class("hud-btn");
    prev_btn.set_tooltip_text(Some("Previous segment (P)"));
    let play_pause_btn = Button::with_label("▶ Play");
    play_pause_btn.add_css_class("hud-btn");
    play_pause_btn.set_tooltip_text(Some("Play / Pause (Space)"));
    let next_btn = Button::with_label("⏭");
    next_btn.add_css_class("hud-btn");
    next_btn.set_tooltip_text(Some("Next segment (N)"));

    let mute_btn = Button::with_label("🔊");
    mute_btn.add_css_class("hud-btn");
    mute_btn.set_tooltip_text(Some("Mute / Unmute (M)"));
    let vol_adj = Adjustment::new(core.snapshot().volume, 0.0, 100.0, 5.0, 10.0, 0.0);
    let vol_scale = Scale::new(Orientation::Horizontal, Some(&vol_adj));
    vol_scale.set_width_request(86);
    vol_scale.set_draw_value(false);

    let break_btn = Button::with_label("◆ Break");
    break_btn.add_css_class("hud-btn");
    break_btn.add_css_class("hud-btn-break");
    break_btn.set_tooltip_text(Some("Trigger commercial break pod / Return to Air (B)"));

    let hud_spacer = GtkBox::new(Orientation::Horizontal, 0);
    hud_spacer.set_hexpand(true);

    let bug_btn = Button::with_label("Bug: 70%");
    bug_btn.add_css_class("hud-btn");
    bug_btn.set_tooltip_text(Some("Cycle Channel Bug opacity: 70% / 30% / OFF (O)"));

    let crt_btn = Button::with_label("CRT: SUBTLE");
    crt_btn.add_css_class("hud-btn");
    crt_btn.set_tooltip_text(Some("Cycle CRT / Scanlines shader: FULL / SUBTLE / OFF (C)"));

    let chyron_btn = Button::with_label("Chyron");
    chyron_btn.add_css_class("hud-btn");
    chyron_btn.set_tooltip_text(Some("Trigger Lower-Third Chyron (L)"));

    let hud_cast_btn = Button::with_label("Cast");
    hud_cast_btn.add_css_class("hud-btn");
    hud_cast_btn.set_tooltip_text(Some("Cast to TV / External Display (T)"));

    let hud_fs_btn = Button::with_label("⛶");
    hud_fs_btn.add_css_class("hud-btn");
    hud_fs_btn.set_tooltip_text(Some("Fullscreen / TV Mode (F)"));

    controls_row.append(&prev_btn);
    controls_row.append(&play_pause_btn);
    controls_row.append(&next_btn);
    controls_row.append(&mute_btn);
    controls_row.append(&vol_scale);
    controls_row.append(&break_btn);
    controls_row.append(&hud_spacer);
    controls_row.append(&bug_btn);
    controls_row.append(&crt_btn);
    controls_row.append(&chyron_btn);
    controls_row.append(&hud_cast_btn);
    controls_row.append(&hud_fs_btn);
    hud_box.append(&controls_row);
    stage_overlay.add_overlay(&hud_box);

    body_hbox.append(&stage_overlay);

    // -------------------------------------------------------------------------
    // 4. Collapsible Rundown, Commercial Pool & Local Library Drawer
    // -------------------------------------------------------------------------
    let drawer_box = GtkBox::new(Orientation::Vertical, 6);
    drawer_box.add_css_class("side-drawer");
    drawer_box.set_width_request(365);
    drawer_box.set_visible(false); // Stage-first 95%+ viewport by default

    let drawer_stack = Stack::new();
    drawer_stack.set_vexpand(true);
    let drawer_switcher = StackSwitcher::new();
    drawer_switcher.set_stack(Some(&drawer_stack));
    drawer_box.append(&drawer_switcher);
    drawer_box.append(&drawer_stack);

    // --- Tab A: Rundown Queue ---
    let rundown_tab = GtkBox::new(Orientation::Vertical, 6);
    let rundown_header = GtkBox::new(Orientation::Horizontal, 6);
    let rundown_summary_lbl = Label::new(Some("RUNDOWN QUEUE (0)"));
    rundown_summary_lbl.add_css_class("drawer-section-title");
    rundown_summary_lbl.set_hexpand(true);
    rundown_summary_lbl.set_halign(Align::Start);
    let open_file_small = Button::with_label("+ File");
    open_file_small.add_css_class("small-btn");
    rundown_header.append(&rundown_summary_lbl);
    rundown_header.append(&open_file_small);
    rundown_tab.append(&rundown_header);

    let rundown_list_box = GtkBox::new(Orientation::Vertical, 4);
    let rundown_scroll = ScrolledWindow::new();
    rundown_scroll.set_vexpand(true);
    rundown_scroll.set_child(Some(&rundown_list_box));
    rundown_tab.append(&rundown_scroll);

    let rundown_footer = GtkBox::new(Orientation::Horizontal, 6);
    let trigger_pod_btn = Button::with_label("◆ Air Ad Pod (≤01:30)");
    trigger_pod_btn.add_css_class("small-btn");
    trigger_pod_btn.set_hexpand(true);
    let import_json_btn = Button::with_label("Import");
    import_json_btn.add_css_class("small-btn");
    let export_json_btn = Button::with_label("Export");
    export_json_btn.add_css_class("small-btn");
    rundown_footer.append(&trigger_pod_btn);
    rundown_footer.append(&import_json_btn);
    rundown_footer.append(&export_json_btn);
    rundown_tab.append(&rundown_footer);
    drawer_stack.add_titled(&rundown_tab, Some("rundown"), "Rundown");

    // --- Tab B: Local Library & Stream URL Ingest ---
    let library_tab = GtkBox::new(Orientation::Vertical, 6);

    let stream_row = GtkBox::new(Orientation::Horizontal, 4);
    let stream_entry = Entry::new();
    stream_entry.set_placeholder_text(Some("Stream URL (http/hls/rtsp)…"));
    stream_entry.set_hexpand(true);
    let stream_play_btn = Button::with_label("Play");
    stream_play_btn.add_css_class("small-btn");
    let stream_add_btn = Button::with_label("+Q");
    stream_add_btn.add_css_class("small-btn");
    stream_row.append(&stream_entry);
    stream_row.append(&stream_play_btn);
    stream_row.append(&stream_add_btn);
    library_tab.append(&stream_row);

    let folder_btn_row = GtkBox::new(Orientation::Horizontal, 6);
    let add_folder_btn = Button::with_label("+ Index Folder…");
    add_folder_btn.add_css_class("small-btn");
    add_folder_btn.set_hexpand(true);
    let rescan_btn = Button::with_label("Rescan");
    rescan_btn.add_css_class("small-btn");
    folder_btn_row.append(&add_folder_btn);
    folder_btn_row.append(&rescan_btn);
    library_tab.append(&folder_btn_row);

    let library_search = SearchEntry::new();
    library_search.set_placeholder_text(Some("Filter local media…"));
    library_tab.append(&library_search);

    let library_folders_lbl = Label::new(Some("No folders indexed yet"));
    library_folders_lbl.add_css_class("standby-subtitle");
    library_folders_lbl.set_halign(Align::Start);
    library_folders_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    library_tab.append(&library_folders_lbl);

    let library_list_box = GtkBox::new(Orientation::Vertical, 4);
    let library_scroll = ScrolledWindow::new();
    library_scroll.set_vexpand(true);
    library_scroll.set_child(Some(&library_list_box));
    library_tab.append(&library_scroll);
    drawer_stack.add_titled(&library_tab, Some("library"), "Library");

    // --- Tab C: Commercial Pool & Broadcast Schedule Settings ---
    let breaks_tab = GtkBox::new(Orientation::Vertical, 8);
    let policy_snap = core.snapshot().break_policy;
    let auto_breaks_chk = CheckButton::with_label("Auto-schedule commercial breaks");
    auto_breaks_chk.set_active(policy_snap.auto_breaks_enabled);
    let boundary_chk = CheckButton::with_label("Wait for segment boundary before scheduled break");
    boundary_chk.set_active(policy_snap.wait_for_segment_boundary);
    let clean_tv_chk = CheckButton::with_label("Clean TV feed (disable CRT on external display)");
    clean_tv_chk.set_active(core.snapshot().overlays.clean_external_display_feed);

    let interval_row = GtkBox::new(Orientation::Horizontal, 6);
    let interval_lbl = Label::new(Some("Break Interval (min):"));
    interval_lbl.set_hexpand(true);
    interval_lbl.set_halign(Align::Start);
    let interval_spin = SpinButton::with_range(1.0, 120.0, 1.0);
    interval_spin.set_value((policy_snap.interval_secs / 60.0).max(1.0));
    interval_row.append(&interval_lbl);
    interval_row.append(&interval_spin);

    let pod_max_row = GtkBox::new(Orientation::Horizontal, 6);
    let pod_max_lbl = Label::new(Some("Max Ad Pod Length (sec):"));
    pod_max_lbl.set_hexpand(true);
    pod_max_lbl.set_halign(Align::Start);
    let pod_max_spin = SpinButton::with_range(15.0, 300.0, 15.0);
    pod_max_spin.set_value(policy_snap.max_pod_duration_secs);
    pod_max_row.append(&pod_max_lbl);
    pod_max_row.append(&pod_max_spin);

    let ad_pool_title = Label::new(Some("COMMERCIAL / INTERLUDE POOL (0)"));
    ad_pool_title.add_css_class("drawer-section-title");
    ad_pool_title.set_halign(Align::Start);

    let ad_pool_list_box = GtkBox::new(Orientation::Vertical, 4);
    let ad_pool_scroll = ScrolledWindow::new();
    ad_pool_scroll.set_vexpand(true);
    ad_pool_scroll.set_child(Some(&ad_pool_list_box));

    breaks_tab.append(&auto_breaks_chk);
    breaks_tab.append(&boundary_chk);
    breaks_tab.append(&clean_tv_chk);
    breaks_tab.append(&interval_row);
    breaks_tab.append(&pod_max_row);
    breaks_tab.append(&Separator::new(Orientation::Horizontal));
    breaks_tab.append(&ad_pool_title);
    breaks_tab.append(&ad_pool_scroll);
    drawer_stack.add_titled(&breaks_tab, Some("breaks"), "Breaks");

    body_hbox.append(&drawer_box);
    root_vbox.append(&body_hbox);
    window.set_child(Some(&root_vbox));

    // -------------------------------------------------------------------------
    // Shared UI Helpers: Auto-Hiding HUD (2.5s), Toast, External TV Window
    // -------------------------------------------------------------------------
    let hud_timer_id: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let toast_timer_id: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let updating_scales = Rc::new(Cell::new(false));
    let external_tv: SharedExternalTv = Rc::new(RefCell::new(None));

    let wake_hud: Rc<dyn Fn()> = {
        let hud_box_c = hud_box.clone();
        let header_c = header_bar.clone();
        let win_c = window.clone();
        let timer_ref = Rc::clone(&hud_timer_id);
        let core_c = Arc::clone(&core);
        Rc::new(move || {
            hud_box_c.add_css_class("hud-visible");
            hud_box_c.set_can_target(true);
            if win_c.is_fullscreen() {
                header_c.set_visible(true);
            }
            if let Some(old_id) = timer_ref.borrow_mut().take() {
                old_id.remove();
            }
            let timeout_ms = (core_c.snapshot().overlays.hud_timeout_secs * 1000.0)
                .clamp(1200.0, 10_000.0) as u64;
            let hud_hide = hud_box_c.clone();
            let hdr_hide = header_c.clone();
            let win_hide = win_c.clone();
            let timer_clear = Rc::clone(&timer_ref);
            let source_id = glib::timeout_add_local_once(Duration::from_millis(timeout_ms), move || {
                *timer_clear.borrow_mut() = None;
                hud_hide.remove_css_class("hud-visible");
                hud_hide.set_can_target(false);
                if win_hide.is_fullscreen() {
                    hdr_hide.set_visible(false);
                }
            });
            *timer_ref.borrow_mut() = Some(source_id);
        })
    };

    let show_toast: Rc<dyn Fn(&str)> = {
        let lbl = toast_label.clone();
        let timer_ref = Rc::clone(&toast_timer_id);
        Rc::new(move |msg: &str| {
            lbl.set_text(msg);
            lbl.set_visible(true);
            if let Some(old) = timer_ref.borrow_mut().take() {
                old.remove();
            }
            let lbl_hide = lbl.clone();
            let timer_clear = Rc::clone(&timer_ref);
            let id = glib::timeout_add_local_once(Duration::from_secs(3), move || {
                *timer_clear.borrow_mut() = None;
                lbl_hide.set_visible(false);
            });
            *timer_ref.borrow_mut() = Some(id);
        })
    };

    // Motion controller over stage wakes auto-hiding HUD
    {
        let motion = EventControllerMotion::new();
        let wake = Rc::clone(&wake_hud);
        motion.connect_motion(move |_, _, _| {
            wake();
        });
        stage_overlay.add_controller(motion);
    }

    // Native Drag-and-Drop local files onto the stage
    {
        let drop_target = DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        let core_drop = Arc::clone(&core);
        drop_target.connect_drop(move |_, value, _, _| {
            if let Ok(file_list) = value.get::<gdk::FileList>() {
                let files = file_list.files();
                for (i, file) in files.iter().enumerate() {
                    if let Some(path) = file.path() {
                        let _ = core_drop.dispatch(CoreCommand::OpenLocalFile {
                            path,
                            play_immediately: i == 0,
                        });
                    }
                }
                return true;
            }
            false
        });
        stage_overlay.add_controller(drop_target);
    }

    // Helper: Open file picker
    let open_media_dialog: Rc<dyn Fn()> = {
        let win_c = window.clone();
        let core_c = Arc::clone(&core);
        Rc::new(move || {
            let dialog = FileDialog::builder().title("Open Local Media File").build();
            let core_inner = Arc::clone(&core_c);
            dialog.open(Some(&win_c), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        let _ = core_inner.dispatch(CoreCommand::OpenLocalFile {
                            path,
                            play_immediately: true,
                        });
                    }
                }
            });
        })
    };

    // Helper: Pick folder to index
    let open_folder_dialog: Rc<dyn Fn()> = {
        let win_c = window.clone();
        let core_c = Arc::clone(&core);
        Rc::new(move || {
            let dialog = FileDialog::builder()
                .title("Select Local Media Folder to Index")
                .build();
            let core_inner = Arc::clone(&core_c);
            dialog.select_folder(Some(&win_c), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        let _ = core_inner.dispatch(CoreCommand::AddIndexedFolder(path));
                    }
                }
            });
        })
    };

    // Helper: Cast to TV Dialog
    let open_cast_dialog: Rc<dyn Fn()> = {
        let win_c = window.clone();
        let core_c = Arc::clone(&core);
        Rc::new(move || {
            // Refresh GDK displays right before opening dialog
            let _ = core_c.dispatch(CoreCommand::UpdateDetectedDisplays(detect_gdk_displays()));
            show_cast_dialog(&win_c, Arc::clone(&core_c));
        })
    };

    // Helper: Toggle Drawer
    let toggle_drawer: Rc<dyn Fn()> = {
        let drawer = drawer_box.clone();
        let btn = drawer_toggle_btn.clone();
        Rc::new(move || {
            let now_vis = !drawer.is_visible();
            drawer.set_visible(now_vis);
            btn.set_label(if now_vis { "Rundown ▾" } else { "Rundown ▸" });
            if now_vis {
                btn.add_css_class("header-btn-active");
            } else {
                btn.remove_css_class("header-btn-active");
            }
        })
    };

    // Helper: Toggle Fullscreen / TV Mode
    let toggle_fullscreen: Rc<dyn Fn()> = {
        let win_c = window.clone();
        let hdr = header_bar.clone();
        let drawer = drawer_box.clone();
        let wake = Rc::clone(&wake_hud);
        Rc::new(move || {
            if win_c.is_fullscreen() {
                win_c.unfullscreen();
                hdr.set_visible(true);
            } else {
                drawer.set_visible(false);
                win_c.fullscreen();
                wake();
            }
        })
    };

    // -------------------------------------------------------------------------
    // Wire Button & Control Signals -> AirDeckCore::dispatch
    // -------------------------------------------------------------------------
    {
        let core_c = Arc::clone(&core);
        channel_entry.connect_activate(move |entry| {
            let _ = core_c.dispatch(CoreCommand::SetChannelLabel(entry.text().to_string()));
        });
    }
    {
        let core_c = Arc::clone(&core);
        mode_btn.connect_clicked(move |_| {
            let _ = core_c.dispatch(CoreCommand::ToggleMode);
        });
    }
    {
        let cb = Rc::clone(&toggle_drawer);
        drawer_toggle_btn.connect_clicked(move |_| cb());
        let cb2 = Rc::clone(&toggle_drawer);
        standby_drawer_btn.connect_clicked(move |_| cb2());
    }
    {
        let cb = Rc::clone(&toggle_fullscreen);
        fullscreen_header_btn.connect_clicked(move |_| cb());
        let cb2 = Rc::clone(&toggle_fullscreen);
        hud_fs_btn.connect_clicked(move |_| cb2());
    }
    {
        let cb = Rc::clone(&open_cast_dialog);
        cast_header_btn.connect_clicked(move |_| cb());
        let cb2 = Rc::clone(&open_cast_dialog);
        hud_cast_btn.connect_clicked(move |_| cb2());
    }
    {
        let cb = Rc::clone(&open_media_dialog);
        standby_open_btn.connect_clicked(move |_| cb());
        let cb2 = Rc::clone(&open_media_dialog);
        open_file_small.connect_clicked(move |_| cb2());
    }
    {
        let cb = Rc::clone(&open_folder_dialog);
        standby_folder_btn.connect_clicked(move |_| cb());
        let cb2 = Rc::clone(&open_folder_dialog);
        add_folder_btn.connect_clicked(move |_| cb2());
    }
    {
        let core_c = Arc::clone(&core);
        rescan_btn.connect_clicked(move |_| {
            let _ = core_c.dispatch(CoreCommand::RescanLibrary);
        });
    }
    {
        let core_c = Arc::clone(&core);
        play_pause_btn.connect_clicked(move |_| {
            let _ = core_c.dispatch(CoreCommand::PlayPause);
        });
    }
    {
        let core_c = Arc::clone(&core);
        prev_btn.connect_clicked(move |_| {
            let _ = core_c.dispatch(CoreCommand::PrevSegment);
        });
    }
    {
        let core_c = Arc::clone(&core);
        next_btn.connect_clicked(move |_| {
            let _ = core_c.dispatch(CoreCommand::NextSegment);
        });
    }
    {
        let core_c = Arc::clone(&core);
        mute_btn.connect_clicked(move |_| {
            let _ = core_c.dispatch(CoreCommand::ToggleMute);
        });
    }
    {
        let core_c = Arc::clone(&core);
        let guard = Rc::clone(&updating_scales);
        vol_scale.connect_value_changed(move |s| {
            if !guard.get() {
                let _ = core_c.dispatch(CoreCommand::SetVolume(s.value()));
            }
        });
    }
    {
        let core_c = Arc::clone(&core);
        let guard = Rc::clone(&updating_scales);
        seek_scale.connect_change_value(move |_, _, val| {
            if !guard.get() {
                let _ = core_c.dispatch(CoreCommand::SeekAbsolute(val));
            }
            glib::Propagation::Proceed
        });
    }
    {
        let core_c = Arc::clone(&core);
        break_btn.connect_clicked(move |_| {
            let _ = core_c.dispatch(CoreCommand::ToggleBreak);
        });
    }
    {
        let core_c = Arc::clone(&core);
        return_air_btn.connect_clicked(move |_| {
            let _ = core_c.dispatch(CoreCommand::ReturnFromBreak);
        });
    }
    {
        let core_c = Arc::clone(&core);
        trigger_pod_btn.connect_clicked(move |_| {
            let _ = core_c.dispatch(CoreCommand::TriggerBreakNow {
                max_duration_secs: None,
            });
        });
    }
    {
        let core_c = Arc::clone(&core);
        bug_btn.connect_clicked(move |_| {
            let _ = core_c.dispatch(CoreCommand::CycleBugOpacity);
        });
    }
    {
        let core_c = Arc::clone(&core);
        crt_btn.connect_clicked(move |_| {
            let _ = core_c.dispatch(CoreCommand::CycleCrtMode);
        });
    }
    {
        let core_c = Arc::clone(&core);
        chyron_btn.connect_clicked(move |_| {
            let _ = core_c.dispatch(CoreCommand::ShowChyronNow);
        });
    }
    {
        let core_c = Arc::clone(&core);
        let entry = stream_entry.clone();
        stream_play_btn.connect_clicked(move |_| {
            let url = entry.text().to_string();
            if !url.trim().is_empty() {
                if core_c
                    .dispatch(CoreCommand::OpenStreamUrl {
                        url,
                        title: None,
                        play_immediately: true,
                    })
                    .is_ok()
                {
                    entry.set_text("");
                }
            }
        });
    }
    {
        let core_c = Arc::clone(&core);
        let entry = stream_entry.clone();
        stream_add_btn.connect_clicked(move |_| {
            let url = entry.text().to_string();
            if !url.trim().is_empty() {
                if core_c
                    .dispatch(CoreCommand::OpenStreamUrl {
                        url,
                        title: None,
                        play_immediately: false,
                    })
                    .is_ok()
                {
                    entry.set_text("");
                }
            }
        });
    }

    // Import / Export JSON schedule buttons
    {
        let win_c = window.clone();
        let core_c = Arc::clone(&core);
        import_json_btn.connect_clicked(move |_| {
            let dialog = FileDialog::builder()
                .title("Import Rundown Schedule JSON")
                .build();
            let core_i = Arc::clone(&core_c);
            dialog.open(Some(&win_c), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        let _ = core_i.dispatch(CoreCommand::ImportSchedule(path));
                    }
                }
            });
        });
    }
    {
        let win_c = window.clone();
        let core_c = Arc::clone(&core);
        export_json_btn.connect_clicked(move |_| {
            let dialog = FileDialog::builder()
                .title("Export Rundown Schedule JSON")
                .initial_name("airdeck-schedule.json")
                .build();
            let core_i = Arc::clone(&core_c);
            dialog.save(Some(&win_c), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        let _ = core_i.dispatch(CoreCommand::ExportSchedule(path));
                    }
                }
            });
        });
    }

    // Break Policy settings controls
    {
        let apply_policy = {
            let core_c = Arc::clone(&core);
            let auto_c = auto_breaks_chk.clone();
            let bnd_c = boundary_chk.clone();
            let int_c = interval_spin.clone();
            let max_c = pod_max_spin.clone();
            Rc::new(move || {
                let mut policy = core_c.snapshot().break_policy;
                policy = BreakPolicy {
                    auto_breaks_enabled: auto_c.is_active(),
                    wait_for_segment_boundary: bnd_c.is_active(),
                    interval_secs: int_c.value() * 60.0,
                    max_pod_duration_secs: max_c.value(),
                    ..policy
                };
                let _ = core_c.dispatch(CoreCommand::UpdateBreakPolicy(policy));
            })
        };
        let p1 = Rc::clone(&apply_policy);
        auto_breaks_chk.connect_toggled(move |_| p1());
        let p2 = Rc::clone(&apply_policy);
        boundary_chk.connect_toggled(move |_| p2());
        let p3 = Rc::clone(&apply_policy);
        interval_spin.connect_value_changed(move |_| p3());
        let p4 = Rc::clone(&apply_policy);
        pod_max_spin.connect_value_changed(move |_| p4());

        let core_clean = Arc::clone(&core);
        clean_tv_chk.connect_toggled(move |chk| {
            let _ = core_clean.dispatch(CoreCommand::SetCleanExternalFeed(chk.is_active()));
        });
    }

    // -------------------------------------------------------------------------
    // 5. Keyboard-First Workflow Hotkey Controller
    // -------------------------------------------------------------------------
    {
        let key_ctrl = EventControllerKey::new();
        let core_k = Arc::clone(&core);
        let win_k = window.clone();
        let wake_k = Rc::clone(&wake_hud);
        let fs_k = Rc::clone(&toggle_fullscreen);
        let drawer_k = Rc::clone(&toggle_drawer);
        let cast_k = Rc::clone(&open_cast_dialog);

        key_ctrl.connect_key_pressed(move |_, key, _, modifiers| {
            // Do not intercept typing when user is focused inside an Entry / SearchEntry / SpinButton
            if let Some(focus) = gtk4::prelude::GtkWindowExt::focus(&win_k) {
                if focus.is::<Entry>()
                    || focus.is::<SearchEntry>()
                    || focus.is::<SpinButton>()
                    || focus.is::<gtk4::Text>()
                {
                    if key == gdk::Key::Escape {
                        gtk4::prelude::GtkWindowExt::set_focus(&win_k, Widget::NONE);
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }
            }

            wake_k();
            let shift = modifiers.contains(gdk::ModifierType::SHIFT_MASK);

            match key {
                gdk::Key::space => {
                    let _ = core_k.dispatch(CoreCommand::PlayPause);
                    glib::Propagation::Stop
                }
                gdk::Key::f | gdk::Key::F | gdk::Key::F11 => {
                    fs_k();
                    glib::Propagation::Stop
                }
                gdk::Key::Escape => {
                    if win_k.is_fullscreen() {
                        fs_k();
                        return glib::Propagation::Stop;
                    }
                    glib::Propagation::Proceed
                }
                gdk::Key::Left => {
                    let _ = core_k.dispatch(CoreCommand::SeekRelative(if shift {
                        -30.0
                    } else {
                        -5.0
                    }));
                    glib::Propagation::Stop
                }
                gdk::Key::Right => {
                    let _ = core_k.dispatch(CoreCommand::SeekRelative(if shift {
                        30.0
                    } else {
                        5.0
                    }));
                    glib::Propagation::Stop
                }
                gdk::Key::n | gdk::Key::N | gdk::Key::Page_Down => {
                    let _ = core_k.dispatch(CoreCommand::NextSegment);
                    glib::Propagation::Stop
                }
                gdk::Key::p | gdk::Key::P | gdk::Key::Page_Up => {
                    let _ = core_k.dispatch(CoreCommand::PrevSegment);
                    glib::Propagation::Stop
                }
                gdk::Key::b | gdk::Key::B => {
                    let _ = core_k.dispatch(CoreCommand::ToggleBreak);
                    glib::Propagation::Stop
                }
                gdk::Key::o | gdk::Key::O => {
                    let _ = core_k.dispatch(CoreCommand::CycleBugOpacity);
                    glib::Propagation::Stop
                }
                gdk::Key::c | gdk::Key::C => {
                    let _ = core_k.dispatch(CoreCommand::CycleCrtMode);
                    glib::Propagation::Stop
                }
                gdk::Key::l | gdk::Key::L => {
                    let _ = core_k.dispatch(CoreCommand::ShowChyronNow);
                    glib::Propagation::Stop
                }
                gdk::Key::m | gdk::Key::M => {
                    let _ = core_k.dispatch(CoreCommand::ToggleMute);
                    glib::Propagation::Stop
                }
                gdk::Key::r | gdk::Key::R | gdk::Key::Tab => {
                    drawer_k();
                    glib::Propagation::Stop
                }
                gdk::Key::g | gdk::Key::G => {
                    let _ = core_k.dispatch(CoreCommand::ToggleMode);
                    glib::Propagation::Stop
                }
                gdk::Key::t | gdk::Key::T => {
                    cast_k();
                    glib::Propagation::Stop
                }
                k if matches!(k.to_unicode(), Some('1'..='9')) => {
                    let idx = (k.to_unicode().unwrap_or('1') as usize).saturating_sub('1' as usize);
                    let _ = core_k.dispatch(CoreCommand::TakeIndex(idx));
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        window.add_controller(key_ctrl);
    }

    // -------------------------------------------------------------------------
    // 6. Reactive UI Sync Loop driven by CoreEvent bus + CoreSnapshot
    // -------------------------------------------------------------------------
    let event_rx = core.subscribe();
    let last_list_fingerprint = Rc::new(RefCell::new(String::new()));

    let refresh_ui = {
        let core_r = Arc::clone(&core);
        let stage_r = stage.clone();
        let main_stage_host_r = main_stage_host.clone();
        let ext_tv_r = Rc::clone(&external_tv);
        let channel_entry_r = channel_entry.clone();
        let status_pill_r = status_pill.clone();
        let mode_btn_r = mode_btn.clone();
        let now_playing_hdr_r = now_playing_header.clone();
        let cast_hdr_btn_r = cast_header_btn.clone();
        let standby_box_r = standby_box.clone();
        let standby_title_r = standby_title.clone();
        let standby_sub_r = standby_sub.clone();
        let break_banner_r = break_banner.clone();
        let break_title_r = break_title_lbl.clone();
        let break_sub_r = break_sub_lbl.clone();
        let bug_box_r = bug_box.clone();
        let bug_lbl_r = bug_label.clone();
        let chyron_box_r = chyron_box.clone();
        let chyron_badge_r = chyron_badge.clone();
        let chyron_title_r = chyron_title.clone();
        let chyron_sub_r = chyron_subtitle.clone();
        let play_pause_r = play_pause_btn.clone();
        let mute_btn_r = mute_btn.clone();
        let break_btn_r = break_btn.clone();
        let bug_btn_r = bug_btn.clone();
        let crt_btn_r = crt_btn.clone();
        let elapsed_lbl_r = elapsed_lbl.clone();
        let duration_lbl_r = duration_lbl.clone();
        let seek_adj_r = seek_adj.clone();
        let vol_adj_r = vol_adj.clone();
        let guard_r = Rc::clone(&updating_scales);
        let rundown_list_r = rundown_list_box.clone();
        let rundown_sum_r = rundown_summary_lbl.clone();
        let ad_pool_list_r = ad_pool_list_box.clone();
        let ad_pool_title_r = ad_pool_title.clone();
        let lib_list_r = library_list_box.clone();
        let lib_folders_r = library_folders_lbl.clone();
        let lib_search_r = library_search.clone();
        let fp_ref = Rc::clone(&last_list_fingerprint);

        Rc::new(move |force_lists: bool| {
            let snap = core_r.snapshot();

            // Header bar sync
            if !channel_entry_r.has_focus() && channel_entry_r.text() != snap.channel_label {
                channel_entry_r.set_text(&snap.channel_label);
            }
            mode_btn_r.set_label(snap.mode.label());

            // Status pill styling
            for cls in [
                "status-on-air",
                "status-ad-break",
                "status-casting",
                "status-paused",
                "status-standby",
            ] {
                status_pill_r.remove_css_class(cls);
            }
            match snap.air_status {
                AirStatus::OnAir => {
                    status_pill_r.set_text("● ON AIR");
                    status_pill_r.add_css_class("status-on-air");
                }
                AirStatus::AdBreak => {
                    status_pill_r.set_text("◆ AD BREAK");
                    status_pill_r.add_css_class("status-ad-break");
                }
                AirStatus::Casting => {
                    status_pill_r.set_text("◉ CASTING");
                    status_pill_r.add_css_class("status-casting");
                }
                AirStatus::Paused => {
                    status_pill_r.set_text("❚❚ PAUSED");
                    status_pill_r.add_css_class("status-paused");
                }
                AirStatus::Standby => {
                    status_pill_r.set_text("○ STANDBY");
                    status_pill_r.add_css_class("status-standby");
                }
            }

            if let Some(np) = &snap.now_playing {
                now_playing_hdr_r.set_text(&np.title);
            } else {
                now_playing_hdr_r.set_text("Standby — drop media or open Rundown (R)");
            }

            if snap.cast_state.is_casting() {
                cast_hdr_btn_r.add_css_class("header-btn-active");
                cast_hdr_btn_r.set_label("Casting ◉");
            } else {
                cast_hdr_btn_r.remove_css_class("header-btn-active");
                cast_hdr_btn_r.set_label("Cast to TV");
            }

            // Secondary Display External TV Window lifecycle
            sync_external_tv_window(
                &snap,
                Arc::clone(&core_r),
                &stage_r,
                &main_stage_host_r,
                &ext_tv_r,
            );

            let casting_to_secondary = ext_tv_r.borrow().is_some();

            // Standby / External TV control deck placeholder
            if casting_to_secondary {
                standby_box_r.set_visible(true);
                standby_title_r.set_text("◉ EXTERNAL TV STAGE ACTIVE");
                standby_sub_r.set_text(&snap.cast_state.summary_text());
            } else if snap.now_playing.is_none() {
                standby_box_r.set_visible(true);
                standby_title_r.set_text("AIRDECK BROADCAST DECK");
                standby_sub_r.set_text(
                    "Drop local video/audio files onto the stage, open a stream URL, or press R for Rundown & Library",
                );
            } else {
                standby_box_r.set_visible(false);
            }

            // Channel Bug & CRT mode on local stage (when not moved to secondary TV)
            bug_lbl_r.set_text(&snap.channel_label);
            for cls in ["bug-70", "bug-30", "bug-off"] {
                bug_box_r.remove_css_class(cls);
            }
            if casting_to_secondary {
                bug_box_r.add_css_class("bug-off");
            } else {
                match snap.overlays.bug_opacity {
                    BugOpacity::Full70 => bug_box_r.add_css_class("bug-70"),
                    BugOpacity::Subtle30 => bug_box_r.add_css_class("bug-30"),
                    BugOpacity::Off => bug_box_r.add_css_class("bug-off"),
                }
                stage_r.set_crt_mode(snap.overlays.crt_mode);
            }

            // Break countdown banner
            if snap.break_status.in_break {
                break_banner_r.set_visible(true);
                break_title_r.set_text(&format!(
                    "◆ AD BREAK • {} REMAINING",
                    snap.break_status.formatted_countdown
                ));
                break_sub_r.set_text(&format!(
                    "CLIP {}/{} • {}",
                    snap.break_status.clip_index,
                    snap.break_status.clip_count,
                    snap.break_status
                        .current_clip_title
                        .as_deref()
                        .unwrap_or("Commercial")
                ));
                break_btn_r.set_label("↩ Return");
            } else {
                break_banner_r.set_visible(false);
                if snap.break_status.break_pending {
                    break_btn_r.set_label("◆ Break (Due)");
                } else {
                    break_btn_r.set_label("◆ Break");
                }
            }

            // Lower-Third Chyron
            if snap.chyron.visible && !casting_to_secondary {
                chyron_badge_r.set_text(&snap.chyron.badge);
                chyron_title_r.set_text(&snap.chyron.title);
                chyron_sub_r.set_text(&snap.chyron.subtitle);
                chyron_box_r.add_css_class("chyron-visible");
                if snap.break_status.in_break {
                    chyron_box_r.add_css_class("chyron-break");
                } else {
                    chyron_box_r.remove_css_class("chyron-break");
                }
            } else {
                chyron_box_r.remove_css_class("chyron-visible");
            }

            // Transport HUD buttons & timeline
            play_pause_r.set_label(if snap.now_playing.is_some() && !snap.paused {
                "❚❚ Pause"
            } else {
                "▶ Play"
            });
            mute_btn_r.set_label(if snap.muted { "🔇" } else { "🔊" });
            bug_btn_r.set_label(&format!("Bug: {}", snap.overlays.bug_opacity.label()));
            crt_btn_r.set_label(&format!("CRT: {}", snap.overlays.crt_mode.label()));

            elapsed_lbl_r.set_text(&format_timecode(snap.time_pos));
            duration_lbl_r.set_text(&format_timecode(snap.duration));

            guard_r.set(true);
            seek_adj_r.set_upper(snap.duration.max(1.0));
            seek_adj_r.set_value(snap.time_pos.min(snap.duration.max(1.0)));
            vol_adj_r.set_value(snap.volume.clamp(0.0, 100.0));
            guard_r.set(false);

            // Rebuild drawer lists only when queue/library/search actually changed (keeps CPU near zero!)
            let search_q = lib_search_r.text().to_string();
            let fp = compute_list_fingerprint(&snap, &search_q);
            if force_lists || *fp_ref.borrow() != fp {
                *fp_ref.borrow_mut() = fp;
                rebuild_rundown_list(&rundown_list_r, &rundown_sum_r, &snap, Arc::clone(&core_r));
                rebuild_ad_pool_list(&ad_pool_list_r, &ad_pool_title_r, &snap, Arc::clone(&core_r));
                rebuild_library_list(
                    &lib_list_r,
                    &lib_folders_r,
                    &snap,
                    &search_q,
                    Arc::clone(&core_r),
                );
            }
        })
    };

    // Trigger library filter on search typing
    {
        let refresh_s = Rc::clone(&refresh_ui);
        library_search.connect_search_changed(move |_| {
            refresh_s(true);
        });
    }

    // Initial UI population + HUD wake
    refresh_ui(true);
    wake_hud();

    // Poll CoreEvent channel cleanly on the GLib main loop (60ms interval, zero busy spinning)
    {
        let refresh_poll = Rc::clone(&refresh_ui);
        let toast_poll = Rc::clone(&show_toast);
        glib::timeout_add_local(Duration::from_millis(60), move || {
            let mut dirty = false;
            while let Ok(ev) = event_rx.try_recv() {
                dirty = true;
                if let CoreEvent::Toast { message, .. } = ev {
                    toast_poll(&message);
                }
            }
            if dirty {
                refresh_poll(false);
            }
            glib::ControlFlow::Continue
        });
    }

    // Clean shutdown of external TV window & core engine on main window close
    {
        let core_close = Arc::clone(&core);
        let ext_close = Rc::clone(&external_tv);
        let stage_close = stage.clone();
        let host_close = main_stage_host.clone();
        window.connect_close_request(move |_| {
            if let Some((_, tv)) = ext_close.borrow_mut().take() {
                tv.close_and_restore(&stage_close, &host_close);
            }
            core_close.shutdown();
            glib::Propagation::Proceed
        });
    }

    window.present();
}

fn sync_external_tv_window(
    snap: &CoreSnapshot,
    core: Arc<AirDeckCore>,
    stage: &BroadcastStage,
    main_stage_host: &GtkBox,
    ext_tv: &SharedExternalTv,
) {
    let desired_secondary = match &snap.cast_state {
        CastState::Casting { target, .. } => match &target.kind {
            CastTargetKind::SecondaryDisplay { monitor_index, .. } => {
                Some((target.id.clone(), *monitor_index))
            }
            _ => None,
        },
        _ => None,
    };

    match desired_secondary {
        Some((target_id, mon_idx)) => {
            let needs_open = {
                let guard = ext_tv.borrow();
                guard.as_ref().map(|(id, _)| id != &target_id).unwrap_or(true)
            };
            if needs_open {
                if let Some((_, old_tv)) = ext_tv.borrow_mut().take() {
                    old_tv.close_and_restore(stage, main_stage_host);
                }
                let core_on_close = Arc::clone(&core);
                let ext_clear = Rc::clone(ext_tv);
                let stage_restore = stage.clone();
                let host_restore = main_stage_host.clone();
                let tv = ExternalTvWindow::open(
                    core,
                    mon_idx,
                    stage,
                    main_stage_host,
                    Rc::new(move || {
                        if ext_clear.borrow_mut().take().is_some() {
                            if stage_restore.gl_area.parent().is_none() {
                                host_restore.append(&stage_restore.gl_area);
                            }
                            let _ = core_on_close.dispatch(CoreCommand::DisconnectCast);
                        }
                    }),
                );
                tv.sync_overlays(snap, stage);
                *ext_tv.borrow_mut() = Some((target_id, tv));
            } else if let Some((_, tv)) = ext_tv.borrow().as_ref() {
                tv.sync_overlays(snap, stage);
            }
        }
        None => {
            if let Some((_, old_tv)) = ext_tv.borrow_mut().take() {
                old_tv.close_and_restore(stage, main_stage_host);
            }
        }
    }
}

fn clear_box_children(container: &GtkBox) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

fn compute_list_fingerprint(snap: &CoreSnapshot, search: &str) -> String {
    let queue_ids: String = snap
        .active_queue()
        .iter()
        .map(|s| format!("{}:{:?}:{:?}", s.id, s.kind, s.availability))
        .collect::<Vec<_>>()
        .join("|");
    let ad_ids: String = snap
        .commercial_pool
        .iter()
        .map(|s| format!("{}:{:?}", s.id, s.availability))
        .collect::<Vec<_>>()
        .join("|");
    format!(
        "{:?}|{:?}|{}|{}|{}|{}|{}",
        snap.mode,
        snap.active_index,
        snap.now_playing.as_ref().map(|s| s.id.to_string()).unwrap_or_default(),
        queue_ids,
        ad_ids,
        snap.library_items.len(),
        search
    )
}

fn rebuild_rundown_list(
    container: &GtkBox,
    summary_lbl: &Label,
    snap: &CoreSnapshot,
    core: Arc<AirDeckCore>,
) {
    clear_box_children(container);
    let queue = snap.active_queue();
    let mode_title = match snap.mode {
        OperatingMode::Channel => "CHANNEL RUNDOWN",
        OperatingMode::Standard => "PLAYER QUEUE",
    };
    if snap.missing_count > 0 {
        summary_lbl.set_text(&format!(
            "{mode_title} ({}) • ⚠ {} MISSING",
            queue.len(),
            snap.missing_count
        ));
    } else {
        summary_lbl.set_text(&format!("{mode_title} ({})", queue.len()));
    }

    if queue.is_empty() {
        let empty = Label::new(Some("Queue is empty — add files from Library or drop onto stage"));
        empty.add_css_class("standby-subtitle");
        empty.set_wrap(true);
        empty.set_margin_top(14);
        container.append(&empty);
        return;
    }

    for (idx, seg) in queue.iter().enumerate() {
        let row = GtkBox::new(Orientation::Vertical, 4);
        row.add_css_class("rundown-row");
        let is_active = snap.now_playing.as_ref().map(|n| n.id) == Some(seg.id)
            || snap.active_index == Some(idx);
        if is_active {
            row.add_css_class("rundown-row-active");
        }
        if !seg.is_playable() {
            row.add_css_class("rundown-row-missing");
        }

        // Drag-and-Drop reordering inside the rundown list
        let drag_src = DragSource::new();
        drag_src.set_actions(gdk::DragAction::MOVE);
        let idx_str = idx.to_string();
        drag_src.connect_prepare(move |_, _, _| {
            Some(gdk::ContentProvider::for_value(&idx_str.to_value()))
        });
        row.add_controller(drag_src);

        let drop_tgt = DropTarget::new(String::static_type(), gdk::DragAction::MOVE);
        let core_dnd = Arc::clone(&core);
        drop_tgt.connect_drop(move |_, val, _, _| {
            if let Ok(from_str) = val.get::<String>() {
                if let Ok(from_idx) = from_str.parse::<usize>() {
                    let _ = core_dnd.dispatch(CoreCommand::MoveSegment {
                        from: from_idx,
                        to: idx,
                    });
                    return true;
                }
            }
            false
        });
        row.add_controller(drop_tgt);

        let top = GtkBox::new(Orientation::Horizontal, 6);
        let title_lbl = Label::new(Some(&format!("{:02}. {}", idx + 1, seg.title)));
        title_lbl.set_hexpand(true);
        title_lbl.set_halign(Align::Start);
        title_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);

        let dur_text = seg
            .duration_secs
            .map(format_timecode)
            .unwrap_or_else(|| if seg.source.is_stream() { "LIVE".into() } else { "--:--".into() });
        let dur_lbl = Label::new(Some(&dur_text));
        dur_lbl.add_css_class("hud-timecode");
        top.append(&title_lbl);
        top.append(&dur_lbl);
        row.append(&top);

        let bottom = GtkBox::new(Orientation::Horizontal, 4);
        let badge_btn = Button::with_label(if !seg.is_playable() {
            "⚠ MISSING"
        } else {
            seg.kind.badge()
        });
        badge_btn.add_css_class("small-btn");
        if !seg.is_playable() {
            badge_btn.add_css_class("badge-missing");
        } else if seg.kind.is_break_content() {
            badge_btn.add_css_class("badge-commercial");
        } else {
            badge_btn.add_css_class("badge-program");
        }
        let seg_id = seg.id;
        {
            let c = Arc::clone(&core);
            badge_btn.connect_clicked(move |_| {
                let _ = c.dispatch(CoreCommand::CycleSegmentKind(seg_id));
            });
        }

        let spacer = GtkBox::new(Orientation::Horizontal, 0);
        spacer.set_hexpand(true);

        let up_btn = Button::with_label("▲");
        up_btn.add_css_class("small-btn");
        {
            let c = Arc::clone(&core);
            up_btn.connect_clicked(move |_| {
                let _ = c.dispatch(CoreCommand::MoveSegmentUp(seg_id));
            });
        }

        let down_btn = Button::with_label("▼");
        down_btn.add_css_class("small-btn");
        {
            let c = Arc::clone(&core);
            down_btn.connect_clicked(move |_| {
                let _ = c.dispatch(CoreCommand::MoveSegmentDown(seg_id));
            });
        }

        let take_btn = Button::with_label("TAKE");
        take_btn.add_css_class("small-btn");
        take_btn.add_css_class("take-btn");
        take_btn.set_sensitive(seg.is_playable());
        {
            let c = Arc::clone(&core);
            take_btn.connect_clicked(move |_| {
                let _ = c.dispatch(CoreCommand::TakeSegment(seg_id));
            });
        }

        let del_btn = Button::with_label("✕");
        del_btn.add_css_class("small-btn");
        {
            let c = Arc::clone(&core);
            del_btn.connect_clicked(move |_| {
                let _ = c.dispatch(CoreCommand::RemoveSegment(seg_id));
            });
        }

        bottom.append(&badge_btn);
        bottom.append(&spacer);
        bottom.append(&up_btn);
        bottom.append(&down_btn);
        bottom.append(&take_btn);
        bottom.append(&del_btn);
        row.append(&bottom);
        container.append(&row);
    }
}

fn rebuild_ad_pool_list(
    container: &GtkBox,
    title_lbl: &Label,
    snap: &CoreSnapshot,
    core: Arc<AirDeckCore>,
) {
    clear_box_children(container);
    title_lbl.set_text(&format!(
        "COMMERCIAL / INTERLUDE POOL ({})",
        snap.commercial_pool.len()
    ));

    if snap.commercial_pool.is_empty() {
        let lbl = Label::new(Some(
            "No commercial clips yet. Index a folder with `commercials/` or click `+Ad` in Library.",
        ));
        lbl.add_css_class("standby-subtitle");
        lbl.set_wrap(true);
        container.append(&lbl);
        return;
    }

    for clip in &snap.commercial_pool {
        let row = GtkBox::new(Orientation::Horizontal, 6);
        row.add_css_class("rundown-row");
        if !clip.is_playable() {
            row.add_css_class("rundown-row-missing");
        }
        let name = Label::new(Some(&clip.title));
        name.set_hexpand(true);
        name.set_halign(Align::Start);
        name.set_ellipsize(gtk4::pango::EllipsizeMode::End);

        let dur = Label::new(Some(
            &clip
                .duration_secs
                .map(format_timecode)
                .unwrap_or_else(|| "00:30".into()),
        ));
        dur.add_css_class("hud-timecode");

        let del = Button::with_label("✕");
        del.add_css_class("small-btn");
        let clip_id = clip.id;
        let c = Arc::clone(&core);
        del.connect_clicked(move |_| {
            let _ = c.dispatch(CoreCommand::RemoveCommercialClip(clip_id));
        });

        row.append(&name);
        row.append(&dur);
        row.append(&del);
        container.append(&row);
    }
}

fn rebuild_library_list(
    container: &GtkBox,
    folders_lbl: &Label,
    snap: &CoreSnapshot,
    query: &str,
    core: Arc<AirDeckCore>,
) {
    clear_box_children(container);
    if snap.indexed_folders.is_empty() {
        folders_lbl.set_text("No local folders indexed yet");
    } else {
        let joined: Vec<String> = snap
            .indexed_folders
            .iter()
            .map(|p: &PathBuf| p.display().to_string())
            .collect();
        folders_lbl.set_text(&format!("Folders: {}", joined.join(", ")));
    }

    let q_lower = query.trim().to_ascii_lowercase();
    let mut shown = 0usize;
    for item in &snap.library_items {
        if !q_lower.is_empty()
            && !item.filename.to_ascii_lowercase().contains(&q_lower)
            && !item
                .relative_path
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains(&q_lower)
        {
            continue;
        }
        shown += 1;
        let row = GtkBox::new(Orientation::Horizontal, 4);
        row.add_css_class("rundown-row");

        let lbl = Label::new(Some(&item.filename));
        lbl.set_hexpand(true);
        lbl.set_halign(Align::Start);
        lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        lbl.set_tooltip_text(Some(&item.relative_path.to_string_lossy()));

        let play_btn = Button::with_label("▶");
        play_btn.add_css_class("small-btn");
        let path_play = item.path.clone();
        {
            let c = Arc::clone(&core);
            play_btn.connect_clicked(move |_| {
                let _ = c.dispatch(CoreCommand::OpenLocalFile {
                    path: path_play.clone(),
                    play_immediately: true,
                });
            });
        }

        let add_q_btn = Button::with_label("+Q");
        add_q_btn.add_css_class("small-btn");
        let seg_q = item.to_segment(Some(SegmentKind::Program));
        {
            let c = Arc::clone(&core);
            add_q_btn.connect_clicked(move |_| {
                let _ = c.dispatch(CoreCommand::AddToRundown(seg_q.clone()));
            });
        }

        let add_ad_btn = Button::with_label("+Ad");
        add_ad_btn.add_css_class("small-btn");
        let seg_ad = item.to_segment(Some(SegmentKind::Commercial));
        {
            let c = Arc::clone(&core);
            add_ad_btn.connect_clicked(move |_| {
                let _ = c.dispatch(CoreCommand::AddToCommercialPool(seg_ad.clone()));
            });
        }

        row.append(&lbl);
        row.append(&play_btn);
        row.append(&add_q_btn);
        row.append(&add_ad_btn);
        container.append(&row);
    }

    if shown == 0 {
        let lbl = Label::new(Some("No matching local media files found."));
        lbl.add_css_class("standby-subtitle");
        lbl.set_margin_top(10);
        container.append(&lbl);
    }
}

fn show_cast_dialog(parent: &ApplicationWindow, core: Arc<AirDeckCore>) {
    let dialog = Window::builder()
        .title("Cast to TV & External Displays")
        .transient_for(parent)
        .modal(false)
        .default_width(480)
        .default_height(380)
        .build();
    dialog.add_css_class("airdeck-window");

    let vbox = GtkBox::new(Orientation::Vertical, 10);
    vbox.set_margin_top(14);
    vbox.set_margin_bottom(14);
    vbox.set_margin_start(14);
    vbox.set_margin_end(14);

    let status_lbl = Label::new(Some(&core.snapshot().cast_state.summary_text()));
    status_lbl.add_css_class("toast-banner");
    status_lbl.set_halign(Align::Fill);
    status_lbl.set_wrap(true);
    vbox.append(&status_lbl);

    let action_row = GtkBox::new(Orientation::Horizontal, 8);
    let scan_btn = Button::with_label("Scan Network TVs (DLNA / Chromecast)");
    scan_btn.add_css_class("hud-btn");
    scan_btn.set_hexpand(true);
    let stop_cast_btn = Button::with_label("Stop Casting");
    stop_cast_btn.add_css_class("hud-btn");
    action_row.append(&scan_btn);
    action_row.append(&stop_cast_btn);
    vbox.append(&action_row);

    let targets_box = GtkBox::new(Orientation::Vertical, 6);
    let scroll = ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_child(Some(&targets_box));
    vbox.append(&scroll);

    dialog.set_child(Some(&vbox));

    let populate_targets = {
        let box_c = targets_box.clone();
        let status_c = status_lbl.clone();
        let core_c = Arc::clone(&core);
        Rc::new(move || {
            clear_box_children(&box_c);
            let snap = core_c.snapshot();
            status_c.set_text(&snap.cast_state.summary_text());

            if snap.cast_targets.is_empty() {
                let empty = Label::new(Some(
                    "No external displays or LAN cast devices detected yet. Click Scan to search for DLNA/UPnP TVs or Chromecasts.",
                ));
                empty.add_css_class("standby-subtitle");
                empty.set_wrap(true);
                box_c.append(&empty);
                return;
            }

            let active_id = snap.cast_state.active_target().map(|t| t.id.clone());
            for target in snap.cast_targets {
                let row = GtkBox::new(Orientation::Horizontal, 8);
                row.add_css_class("rundown-row");
                let info_col = GtkBox::new(Orientation::Vertical, 2);
                info_col.set_hexpand(true);
                let name = Label::new(Some(&target.name));
                name.set_halign(Align::Start);
                let sub = Label::new(Some(&target.subtitle));
                sub.add_css_class("standby-subtitle");
                sub.set_halign(Align::Start);
                info_col.append(&name);
                info_col.append(&sub);

                let is_active = active_id.as_deref() == Some(target.id.as_str());
                let btn = Button::with_label(if is_active { "Active ◉" } else { "Cast Here" });
                btn.add_css_class("small-btn");
                if is_active {
                    btn.add_css_class("header-btn-active");
                }
                let tid = target.id.clone();
                let c_conn = Arc::clone(&core_c);
                let st_lbl = status_c.clone();
                btn.connect_clicked(move |_| {
                    if let Err(err) = c_conn.dispatch(CoreCommand::ConnectCastTarget(tid.clone())) {
                        warn!(error = %err, "cast connect error");
                    }
                    st_lbl.set_text(&c_conn.snapshot().cast_state.summary_text());
                });

                row.append(&info_col);
                row.append(&btn);
                box_c.append(&row);
            }
        })
    };

    populate_targets();

    {
        let core_scan = Arc::clone(&core);
        let pop = Rc::clone(&populate_targets);
        let st_lbl = status_lbl.clone();
        scan_btn.connect_clicked(move |btn| {
            btn.set_sensitive(false);
            st_lbl.set_text("Scanning local displays, SSDP DLNA TVs, and Chromecast mDNS…");
            let core_bg = Arc::clone(&core_scan);
            let btn_done = btn.clone();
            let pop_done = Rc::clone(&pop);
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            std::thread::spawn(move || {
                let _ = core_bg.dispatch(CoreCommand::DiscoverCastTargets);
                let _ = tx.send(());
            });
            glib::timeout_add_local(Duration::from_millis(80), move || {
                if rx.try_recv().is_ok() {
                    btn_done.set_sensitive(true);
                    pop_done();
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
        });
    }

    {
        let core_stop = Arc::clone(&core);
        let pop = Rc::clone(&populate_targets);
        stop_cast_btn.connect_clicked(move |_| {
            let _ = core_stop.dispatch(CoreCommand::DisconnectCast);
            pop();
        });
    }

    dialog.present();
}
