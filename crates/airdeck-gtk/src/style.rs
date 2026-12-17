use gtk4::gdk;
use gtk4::{CssProvider, STYLE_PROVIDER_PRIORITY_APPLICATION};

pub const APP_CSS: &str = r#"
window.airdeck-window {
    background-color: #07090d;
    color: #e6ebf5;
    font-family: "Inter", "Ubuntu", "Cantarell", sans-serif;
}

.compact-header {
    background-color: rgba(11, 14, 20, 0.94);
    border-bottom: 1px solid rgba(255, 255, 255, 0.08);
    padding: 4px 10px;
    min-height: 36px;
}

.channel-entry {
    background-color: rgba(255, 255, 255, 0.05);
    color: #f4f7fc;
    border: 1px solid rgba(255, 255, 255, 0.10);
    border-radius: 5px;
    padding: 2px 8px;
    font-weight: 700;
    font-size: 12px;
    letter-spacing: 0.6px;
    min-height: 24px;
    min-width: 190px;
}

.channel-entry:focus {
    border-color: #38bdf8;
    background-color: rgba(56, 189, 248, 0.12);
}

.status-pill {
    border-radius: 999px;
    padding: 2px 10px;
    font-weight: 800;
    font-size: 11px;
    letter-spacing: 0.9px;
}

.status-on-air {
    background-color: rgba(239, 68, 68, 0.22);
    color: #ff6b6b;
    border: 1px solid rgba(239, 68, 68, 0.65);
}

.status-ad-break {
    background-color: rgba(245, 158, 11, 0.24);
    color: #fbbf24;
    border: 1px solid rgba(245, 158, 11, 0.7);
}

.status-casting {
    background-color: rgba(16, 185, 129, 0.22);
    color: #34d399;
    border: 1px solid rgba(16, 185, 129, 0.7);
}

.status-paused {
    background-color: rgba(148, 163, 184, 0.18);
    color: #cbd5e1;
    border: 1px solid rgba(148, 163, 184, 0.45);
}

.status-standby {
    background-color: rgba(51, 65, 85, 0.35);
    color: #94a3b8;
    border: 1px solid rgba(148, 163, 184, 0.25);
}

.header-btn {
    background-color: rgba(255, 255, 255, 0.06);
    color: #dbe4f3;
    border: 1px solid rgba(255, 255, 255, 0.10);
    border-radius: 5px;
    padding: 3px 9px;
    font-size: 11px;
    font-weight: 600;
    min-height: 24px;
}

.header-btn:hover {
    background-color: rgba(255, 255, 255, 0.14);
}

.header-btn-active {
    background-color: rgba(56, 189, 248, 0.22);
    border-color: rgba(56, 189, 248, 0.65);
    color: #7dd3fc;
}

.stage-backdrop {
    background-color: #05070a;
}

.standby-card {
    background-color: rgba(13, 17, 25, 0.88);
    border: 1px solid rgba(255, 255, 255, 0.10);
    border-radius: 12px;
    padding: 24px 32px;
}

.standby-title {
    font-size: 20px;
    font-weight: 800;
    letter-spacing: 1.4px;
    color: #f8fafc;
}

.standby-subtitle {
    font-size: 13px;
    color: #94a3b8;
}

/* Channel Bug / Corner Mark */
.channel-bug {
    background-color: rgba(8, 11, 16, 0.72);
    border: 1px solid rgba(255, 255, 255, 0.16);
    border-radius: 6px;
    padding: 5px 11px;
    margin: 16px;
    transition: opacity 220ms ease;
}

.channel-bug-label {
    font-size: 12px;
    font-weight: 800;
    letter-spacing: 1.1px;
    color: #f8fafc;
}

.bug-70 {
    opacity: 0.70;
}

.bug-30 {
    opacity: 0.30;
}

.bug-off {
    opacity: 0.0;
}

/* Break Countdown Banner */
.break-banner {
    background-color: rgba(20, 14, 6, 0.88);
    border: 1px solid rgba(245, 158, 11, 0.75);
    border-left: 4px solid #f59e0b;
    border-radius: 6px;
    padding: 6px 12px;
    margin: 16px;
}

.break-banner-title {
    color: #fbbf24;
    font-size: 12px;
    font-weight: 800;
    letter-spacing: 0.9px;
}

.break-banner-sub {
    color: #fef3c7;
    font-size: 11px;
}

/* Lower-Third Chyron */
.chyron-box {
    background-color: rgba(9, 13, 21, 0.90);
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-left: 5px solid #38bdf8;
    border-radius: 6px;
    padding: 10px 18px;
    margin-left: 24px;
    margin-bottom: 84px;
    opacity: 0.0;
    transition: opacity 320ms ease;
}

.chyron-box.chyron-visible {
    opacity: 1.0;
}

.chyron-box.chyron-break {
    border-left-color: #f59e0b;
}

.chyron-badge {
    font-size: 10px;
    font-weight: 800;
    letter-spacing: 1.2px;
    color: #38bdf8;
}

.chyron-title {
    font-size: 18px;
    font-weight: 800;
    color: #f8fafc;
}

.chyron-subtitle {
    font-size: 12px;
    color: #94a3b8;
}

/* Auto-hiding Transport HUD */
.transport-hud {
    background-color: rgba(9, 12, 18, 0.90);
    border: 1px solid rgba(255, 255, 255, 0.12);
    border-radius: 10px;
    padding: 8px 14px;
    margin: 0px 18px 14px 18px;
    opacity: 0.0;
    transition: opacity 260ms ease;
}

.transport-hud.hud-visible {
    opacity: 1.0;
}

.hud-btn {
    background-color: rgba(255, 255, 255, 0.07);
    color: #f1f5f9;
    border: 1px solid rgba(255, 255, 255, 0.10);
    border-radius: 6px;
    padding: 4px 10px;
    font-size: 12px;
    font-weight: 700;
    min-height: 28px;
}

.hud-btn:hover {
    background-color: rgba(255, 255, 255, 0.16);
}

.hud-btn-break {
    background-color: rgba(245, 158, 11, 0.22);
    border-color: rgba(245, 158, 11, 0.65);
    color: #fcd34d;
}

.hud-btn-break:hover {
    background-color: rgba(245, 158, 11, 0.36);
}

.hud-timecode {
    font-family: "JetBrains Mono", "DejaVu Sans Mono", monospace;
    font-size: 11px;
    font-weight: 600;
    color: #cbd5e1;
}

/* Toast Notification Banner */
.toast-banner {
    background-color: rgba(15, 23, 42, 0.92);
    border: 1px solid rgba(56, 189, 248, 0.45);
    border-radius: 6px;
    padding: 6px 14px;
    margin-top: 14px;
    color: #e2e8f0;
    font-size: 12px;
    font-weight: 600;
}

/* Rundown & Library Drawer */
.side-drawer {
    background-color: #0c1017;
    border-left: 1px solid rgba(255, 255, 255, 0.09);
    padding: 8px;
}

.drawer-section-title {
    font-size: 11px;
    font-weight: 800;
    letter-spacing: 0.9px;
    color: #94a3b8;
    margin-top: 6px;
    margin-bottom: 4px;
}

.rundown-row {
    background-color: rgba(255, 255, 255, 0.03);
    border: 1px solid rgba(255, 255, 255, 0.06);
    border-radius: 6px;
    padding: 6px 8px;
    margin-bottom: 4px;
}

.rundown-row-active {
    background-color: rgba(56, 189, 248, 0.14);
    border-color: rgba(56, 189, 248, 0.55);
}

.rundown-row-missing {
    background-color: rgba(239, 68, 68, 0.10);
    border-color: rgba(239, 68, 68, 0.45);
}

.badge-program {
    color: #7dd3fc;
    font-size: 10px;
    font-weight: 800;
}

.badge-commercial {
    color: #fbbf24;
    font-size: 10px;
    font-weight: 800;
}

.badge-missing {
    color: #f87171;
    font-size: 10px;
    font-weight: 800;
}

.small-btn {
    padding: 2px 6px;
    min-height: 22px;
    min-width: 24px;
    font-size: 11px;
    border-radius: 4px;
    background-color: rgba(255, 255, 255, 0.07);
    color: #e2e8f0;
    border: 1px solid rgba(255, 255, 255, 0.10);
}

.small-btn:hover {
    background-color: rgba(255, 255, 255, 0.18);
}

.take-btn {
    background-color: rgba(239, 68, 68, 0.24);
    border-color: rgba(239, 68, 68, 0.65);
    color: #fca5a5;
    font-weight: 800;
}

.take-btn:hover {
    background-color: rgba(239, 68, 68, 0.42);
}

.cast-placeholder {
    background-color: #090d14;
    border: 1px dashed rgba(16, 185, 129, 0.45);
    border-radius: 12px;
    padding: 28px;
    margin: 28px;
}
"#;

pub fn install_css() {
    let provider = CssProvider::new();
    provider.load_from_string(APP_CSS);
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}
