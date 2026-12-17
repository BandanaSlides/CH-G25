use airdeck_core::{
    AirDeckCore, BugOpacity, CastTarget, CastTargetKind, CoreCommand, CoreSnapshot, CrtMode,
};
use gtk4::gdk;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Label, Orientation, Overlay, Window};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::stage_gl::BroadcastStage;

/// Enumerate all connected GDK4 monitors as `CastTargetKind::SecondaryDisplay` entries.
pub fn detect_gdk_displays() -> Vec<CastTarget> {
    let Some(display) = gdk::Display::default() else {
        return Vec::new();
    };
    let monitors = display.monitors();
    let count = monitors.n_items();
    let mut targets = Vec::new();

    for idx in 0..count {
        let Some(obj) = monitors.item(idx) else {
            continue;
        };
        let Ok(monitor) = obj.downcast::<gdk::Monitor>() else {
            continue;
        };
        let connector = monitor
            .connector()
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("Monitor-{}", idx + 1));
        let model = monitor
            .model()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());
        let geom = monitor.geometry();
        let w = geom.width().max(1) as u32;
        let h = geom.height().max(1) as u32;
        let role = if idx == 0 {
            "Primary Display"
        } else {
            "External TV / Display"
        };
        let name = match model {
            Some(m) => format!("{role} — {m} ({connector})"),
            None => format!("{role} — {connector}"),
        };

        targets.push(CastTarget {
            id: format!("display:{connector}"),
            name,
            subtitle: format!("{w}x{h} • Direct Fullscreen Stage Output"),
            kind: CastTargetKind::SecondaryDisplay {
                connector,
                monitor_index: idx as usize,
                width: w,
                height: h,
            },
            available: true,
        });
    }
    targets
}

/// Manages a clean, borderless fullscreen broadcast output window on a secondary monitor/TV.
/// Seamlessly moves the hardware-accelerated `BroadcastStage` onto the TV monitor while keeping
/// the main window active as a responsive live control deck.
pub struct ExternalTvWindow {
    window: Window,
    stage_host: GtkBox,
    bug_box: GtkBox,
    bug_label: Label,
    chyron_box: GtkBox,
    chyron_badge: Label,
    chyron_title: Label,
    chyron_subtitle: Label,
    break_box: GtkBox,
    break_title: Label,
    break_sub: Label,
}

impl ExternalTvWindow {
    pub fn open(
        core: Arc<AirDeckCore>,
        monitor_index: usize,
        stage: &BroadcastStage,
        main_stage_host: &GtkBox,
        on_closed: Rc<dyn Fn()>,
    ) -> Self {
        let window = Window::builder()
            .title("AirDeck — TV Output Stage")
            .decorated(false)
            .default_width(1280)
            .default_height(720)
            .build();
        window.add_css_class("airdeck-window");

        let overlay = Overlay::new();
        overlay.add_css_class("stage-backdrop");
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);

        let stage_host = GtkBox::new(Orientation::Vertical, 0);
        stage_host.set_hexpand(true);
        stage_host.set_vexpand(true);

        // Move the live GLArea stage seamlessly from main window to TV output window
        if stage.gl_area.parent().is_some() {
            main_stage_host.remove(&stage.gl_area);
        }
        stage_host.append(&stage.gl_area);
        overlay.set_child(Some(&stage_host));

        // Corner Channel Bug overlay for TV feed
        let bug_box = GtkBox::new(Orientation::Horizontal, 6);
        bug_box.add_css_class("channel-bug");
        bug_box.set_halign(Align::End);
        bug_box.set_valign(Align::Start);
        bug_box.set_can_target(false);
        let bug_label = Label::new(None);
        bug_label.add_css_class("channel-bug-label");
        bug_box.append(&bug_label);
        overlay.add_overlay(&bug_box);

        // Break Countdown Banner for TV feed
        let break_box = GtkBox::new(Orientation::Vertical, 2);
        break_box.add_css_class("break-banner");
        break_box.set_halign(Align::Start);
        break_box.set_valign(Align::Start);
        break_box.set_can_target(false);
        break_box.set_visible(false);
        let break_title = Label::new(None);
        break_title.add_css_class("break-banner-title");
        break_title.set_halign(Align::Start);
        let break_sub = Label::new(None);
        break_sub.add_css_class("break-banner-sub");
        break_sub.set_halign(Align::Start);
        break_box.append(&break_title);
        break_box.append(&break_sub);
        overlay.add_overlay(&break_box);

        // Lower-Third Chyron for TV feed
        let chyron_box = GtkBox::new(Orientation::Vertical, 2);
        chyron_box.add_css_class("chyron-box");
        chyron_box.set_halign(Align::Start);
        chyron_box.set_valign(Align::End);
        chyron_box.set_can_target(false);
        let chyron_badge = Label::new(None);
        chyron_badge.add_css_class("chyron-badge");
        chyron_badge.set_halign(Align::Start);
        let chyron_title = Label::new(None);
        chyron_title.add_css_class("chyron-title");
        chyron_title.set_halign(Align::Start);
        let chyron_subtitle = Label::new(None);
        chyron_subtitle.add_css_class("chyron-subtitle");
        chyron_subtitle.set_halign(Align::Start);
        chyron_box.append(&chyron_badge);
        chyron_box.append(&chyron_title);
        chyron_box.append(&chyron_subtitle);
        overlay.add_overlay(&chyron_box);

        window.set_child(Some(&overlay));

        // Fullscreen onto target GDK monitor if available
        if let Some(display) = gdk::Display::default() {
            if let Some(obj) = display.monitors().item(monitor_index as u32) {
                if let Ok(mon) = obj.downcast::<gdk::Monitor>() {
                    window.fullscreen_on_monitor(&mon);
                } else {
                    window.fullscreen();
                }
            } else {
                window.fullscreen();
            }
        } else {
            window.fullscreen();
        }

        // Escape key on TV window cleanly returns stage to primary window
        let key_ctrl = gtk4::EventControllerKey::new();
        let core_esc = Arc::clone(&core);
        key_ctrl.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                let _ = core_esc.dispatch(CoreCommand::DisconnectCast);
                return gtk4::glib::Propagation::Stop;
            }
            gtk4::glib::Propagation::Proceed
        });
        window.add_controller(key_ctrl);

        let closed_cb = Rc::clone(&on_closed);
        window.connect_close_request(move |_| {
            closed_cb();
            gtk4::glib::Propagation::Proceed
        });

        window.present();

        Self {
            window,
            stage_host,
            bug_box,
            bug_label,
            chyron_box,
            chyron_badge,
            chyron_title,
            chyron_subtitle,
            break_box,
            break_title,
            break_sub,
        }
    }

    pub fn sync_overlays(&self, snap: &CoreSnapshot, stage: &BroadcastStage) {
        self.bug_label.set_text(&snap.channel_label);
        self.bug_box.remove_css_class("bug-70");
        self.bug_box.remove_css_class("bug-30");
        self.bug_box.remove_css_class("bug-off");
        match snap.overlays.bug_opacity {
            BugOpacity::Full70 => self.bug_box.add_css_class("bug-70"),
            BugOpacity::Subtle30 => self.bug_box.add_css_class("bug-30"),
            BugOpacity::Off => self.bug_box.add_css_class("bug-off"),
        }

        // Keep external TV crisp when clean_external_display_feed is enabled
        let effective_crt = if snap.overlays.clean_external_display_feed {
            CrtMode::Off
        } else {
            snap.overlays.crt_mode
        };
        stage.set_crt_mode(effective_crt);

        if snap.break_status.in_break {
            self.break_box.set_visible(true);
            self.break_title.set_text(&format!(
                "◆ AD BREAK • {} REMAINING",
                snap.break_status.formatted_countdown
            ));
            self.break_sub.set_text(&format!(
                "CLIP {}/{} • {}",
                snap.break_status.clip_index,
                snap.break_status.clip_count,
                snap.break_status
                    .current_clip_title
                    .as_deref()
                    .unwrap_or("Commercial")
            ));
        } else {
            self.break_box.set_visible(false);
        }

        if snap.chyron.visible {
            self.chyron_badge.set_text(&snap.chyron.badge);
            self.chyron_title.set_text(&snap.chyron.title);
            self.chyron_subtitle.set_text(&snap.chyron.subtitle);
            self.chyron_box.add_css_class("chyron-visible");
            if snap.break_status.in_break {
                self.chyron_box.add_css_class("chyron-break");
            } else {
                self.chyron_box.remove_css_class("chyron-break");
            }
        } else {
            self.chyron_box.remove_css_class("chyron-visible");
        }
    }

    pub fn close_and_restore(&self, stage: &BroadcastStage, main_stage_host: &GtkBox) {
        if stage.gl_area.parent().as_ref() == Some(self.stage_host.upcast_ref()) {
            self.stage_host.remove(&stage.gl_area);
        }
        if stage.gl_area.parent().is_none() {
            main_stage_host.append(&stage.gl_area);
        }
        self.window.close();
    }
}

pub type SharedExternalTv = Rc<RefCell<Option<(String, ExternalTvWindow)>>>;
