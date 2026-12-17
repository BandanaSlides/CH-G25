use crate::error::{AirDeckError, Result};
use crate::model::{MediaSource, Segment};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// Type of TV or external display cast target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CastTargetKind {
    /// Local secondary HDMI/DisplayPort/external display driven as a fullscreen broadcast stage.
    SecondaryDisplay {
        connector: String,
        monitor_index: usize,
        width: u32,
        height: u32,
    },
    /// UPnP/DLNA MediaRenderer on the local network (AVTransport SOAP control).
    DlnaMediaRenderer {
        location_url: String,
        control_url: Option<String>,
        server: Option<String>,
    },
    /// Google Cast / Chromecast / Android TV device on the local network.
    Chromecast {
        host: String,
        port: u16,
        model: Option<String>,
    },
}

/// Discovered or configured TV/display target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CastTarget {
    pub id: String,
    pub name: String,
    pub subtitle: String,
    pub kind: CastTargetKind,
    pub available: bool,
}

/// Resilient lifecycle state of TV casting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CastState {
    #[default]
    Idle,
    Discovering,
    AwaitingSelection {
        target_count: usize,
    },
    Connecting {
        target: CastTarget,
    },
    Casting {
        target: CastTarget,
        active_title: Option<String>,
        status_message: String,
    },
    Disconnected {
        target_name: String,
        reason: String,
    },
    Unavailable {
        target_name: String,
        reason: String,
    },
}

impl CastState {
    pub fn is_casting(&self) -> bool {
        matches!(self, Self::Casting { .. })
    }

    pub fn active_target(&self) -> Option<&CastTarget> {
        match self {
            Self::Connecting { target } | Self::Casting { target, .. } => Some(target),
            _ => None,
        }
    }

    pub fn summary_text(&self) -> String {
        match self {
            Self::Idle => "Cast: Off".to_string(),
            Self::Discovering => "Cast: Scanning local displays & network TVs…".to_string(),
            Self::AwaitingSelection { target_count } => {
                if *target_count == 0 {
                    "Cast: No external displays or network TVs found".to_string()
                } else {
                    format!("Cast: {target_count} target(s) ready — awaiting selection")
                }
            }
            Self::Connecting { target } => format!("Cast: Connecting to {}…", target.name),
            Self::Casting {
                target,
                status_message,
                ..
            } => format!("Casting to {} ({})", target.name, status_message),
            Self::Disconnected {
                target_name,
                reason,
            } => format!("Cast disconnected ({target_name}): {reason}"),
            Self::Unavailable {
                target_name,
                reason,
            } => format!("Cast unavailable ({target_name}): {reason}"),
        }
    }
}

/// Lightweight local HTTP media relay with byte-range (`206 Partial Content`) support so LAN
/// DLNA/Chromecast receivers can stream local media files directly from AirDeck without cloud uploads.
struct LocalMediaServer {
    port: u16,
    served_file: Arc<Mutex<Option<PathBuf>>>,
    running: Arc<AtomicBool>,
}

impl LocalMediaServer {
    fn start() -> Result<Self> {
        let listener = TcpListener::bind("0.0.0.0:0")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let served_file: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let running = Arc::new(AtomicBool::new(true));

        let file_ref = Arc::clone(&served_file);
        let run_ref = Arc::clone(&running);

        thread::Builder::new()
            .name("airdeck-cast-http".to_string())
            .spawn(move || {
                while run_ref.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            let file_path = file_ref.lock().clone();
                            thread::spawn(move || {
                                let _ = handle_http_media_request(stream, file_path);
                            });
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => break,
                    }
                }
            })?;

        debug!(port, "started local HTTP media relay for network casting");
        Ok(Self {
            port,
            served_file,
            running,
        })
    }

    fn expose_file(&self, path: &Path) -> String {
        *self.served_file.lock() = Some(path.to_path_buf());
        let ip = detect_lan_ip().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("mp4");
        format!("http://{ip}:{}/airdeck-stream.{ext}", self.port)
    }
}

impl Drop for LocalMediaServer {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

/// Manages external display output and local-network DLNA/Chromecast sessions.
pub struct CastManager {
    pub state: CastState,
    pub displays: Vec<CastTarget>,
    pub network_targets: Vec<CastTarget>,
    media_server: Option<LocalMediaServer>,
}

impl Default for CastManager {
    fn default() -> Self {
        Self::new()
    }
}

impl CastManager {
    pub fn new() -> Self {
        let displays = detect_system_displays();
        Self {
            state: CastState::Idle,
            displays,
            network_targets: Vec::new(),
            media_server: None,
        }
    }

    /// Update external displays reported by the desktop toolkit (e.g., GDK4 monitors).
    pub fn set_displays(&mut self, displays: Vec<CastTarget>) {
        self.displays = displays;
        // If actively casting to a secondary display that was unplugged, surface graceful disconnect.
        if let CastState::Casting { target, .. } = &self.state {
            if matches!(target.kind, CastTargetKind::SecondaryDisplay { .. })
                && !self.displays.iter().any(|d| d.id == target.id)
            {
                let name = target.name.clone();
                self.state = CastState::Disconnected {
                    target_name: name,
                    reason: "External display was disconnected".to_string(),
                };
            }
        }
    }

    pub fn all_targets(&self) -> Vec<CastTarget> {
        let mut out = self.displays.clone();
        out.extend(self.network_targets.clone());
        out
    }

    /// Discover external displays + LAN DLNA/UPnP renderers (SSDP) + Chromecast (mDNS/Avahi).
    pub fn discover(&mut self, timeout_ms: u64) -> Vec<CastTarget> {
        self.state = CastState::Discovering;
        if self.displays.is_empty() {
            self.displays = detect_system_displays();
        }
        let mut net = Vec::new();
        net.extend(discover_dlna_renderers(Duration::from_millis(timeout_ms)));
        net.extend(discover_chromecasts(Duration::from_millis(timeout_ms.min(800))));
        self.network_targets = net;

        let all = self.all_targets();
        self.state = CastState::AwaitingSelection {
            target_count: all.len(),
        };
        info!(count = all.len(), "cast target discovery complete");
        all
    }

    /// Connect to a selected cast target and optionally start casting the active segment.
    pub fn connect(
        &mut self,
        target_id: &str,
        active_segment: Option<&Segment>,
        is_paused: bool,
    ) -> Result<CastState> {
        let Some(target) = self.all_targets().into_iter().find(|t| t.id == target_id) else {
            let state = CastState::Unavailable {
                target_name: target_id.to_string(),
                reason: "Selected cast target is no longer available".to_string(),
            };
            self.state = state.clone();
            return Err(AirDeckError::Cast("target not found".to_string()));
        };

        self.state = CastState::Connecting {
            target: target.clone(),
        };

        match &target.kind {
            CastTargetKind::SecondaryDisplay {
                connector,
                width,
                height,
                ..
            } => {
                self.state = CastState::Casting {
                    target: target.clone(),
                    active_title: active_segment.map(|s| s.title.clone()),
                    status_message: format!("External TV Stage {connector} ({width}x{height})"),
                };
                Ok(self.state.clone())
            }
            CastTargetKind::DlnaMediaRenderer {
                location_url,
                control_url,
                ..
            } => {
                let resolved_control = control_url
                    .clone()
                    .or_else(|| resolve_dlna_control_url(location_url).ok());
                let Some(ctrl_url) = resolved_control else {
                    self.state = CastState::Unavailable {
                        target_name: target.name.clone(),
                        reason: "Could not resolve DLNA AVTransport control endpoint".to_string(),
                    };
                    return Err(AirDeckError::Cast(
                        "DLNA AVTransport endpoint unreachable".to_string(),
                    ));
                };

                let mut resolved_target = target.clone();
                if let CastTargetKind::DlnaMediaRenderer { control_url, .. } =
                    &mut resolved_target.kind
                {
                    *control_url = Some(ctrl_url.clone());
                }

                self.state = CastState::Casting {
                    target: resolved_target.clone(),
                    active_title: active_segment.map(|s| s.title.clone()),
                    status_message: "DLNA Connected".to_string(),
                };

                if let Some(seg) = active_segment {
                    if let Err(err) = self.sync_segment(seg, is_paused) {
                        warn!(error = %err, "initial DLNA handoff failed");
                    }
                }
                Ok(self.state.clone())
            }
            CastTargetKind::Chromecast { host, port, .. } => {
                // Verify TCP reachability on the CastV2 port (typically 8009)
                let addr = format!("{host}:{port}");
                let reachable = TcpStream::connect_timeout(
                    &addr
                        .parse()
                        .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], *port))),
                    Duration::from_millis(800),
                )
                .is_ok();
                if !reachable {
                    self.state = CastState::Unavailable {
                        target_name: target.name.clone(),
                        reason: format!("Device {addr} did not respond"),
                    };
                    return Err(AirDeckError::Cast(format!(
                        "Chromecast {addr} unreachable"
                    )));
                }
                self.state = CastState::Casting {
                    target: target.clone(),
                    active_title: active_segment.map(|s| s.title.clone()),
                    status_message: "Chromecast Ready".to_string(),
                };
                if let Some(seg) = active_segment {
                    let _ = self.sync_segment(seg, is_paused);
                }
                Ok(self.state.clone())
            }
        }
    }

    /// Synchronize the currently airing segment (show or commercial clip) to the active cast session.
    pub fn sync_segment(&mut self, segment: &Segment, paused: bool) -> Result<()> {
        let Some(target) = self.state.active_target().cloned() else {
            return Ok(());
        };

        let media_url = self.resolve_castable_url(&segment.source)?;
        match &target.kind {
            CastTargetKind::SecondaryDisplay {
                connector,
                width,
                height,
                ..
            } => {
                let status_message = format!("External TV Stage {connector} ({width}x{height})");
                self.state = CastState::Casting {
                    target,
                    active_title: Some(segment.title.clone()),
                    status_message,
                };
                Ok(())
            }
            CastTargetKind::DlnaMediaRenderer {
                control_url: Some(ctrl),
                ..
            } => {
                if let Err(err) = dlna_set_uri_and_play(ctrl, &media_url, &segment.title, paused) {
                    self.state = CastState::Disconnected {
                        target_name: target.name.clone(),
                        reason: format!("DLNA handoff error: {err}"),
                    };
                    return Err(err);
                }
                self.state = CastState::Casting {
                    target,
                    active_title: Some(segment.title.clone()),
                    status_message: if paused { "DLNA Paused" } else { "DLNA Playing" }.to_string(),
                };
                Ok(())
            }
            CastTargetKind::Chromecast { host, .. } => {
                // Attempt handoff via `catt` if installed on the system; otherwise keep session resilient
                // with clear status feedback and local HTTP relay URL ready.
                let status = try_chromecast_catt_cast(host, &media_url);
                match status {
                    Ok(()) => {
                        self.state = CastState::Casting {
                            target,
                            active_title: Some(segment.title.clone()),
                            status_message: "Chromecast Streaming".to_string(),
                        };
                        Ok(())
                    }
                    Err(msg) => {
                        self.state = CastState::Casting {
                            target,
                            active_title: Some(segment.title.clone()),
                            status_message: format!("Relay Ready ({msg})"),
                        };
                        Ok(())
                    }
                }
            }
            _ => Ok(()),
        }
    }

    /// Mirror pause/resume state to an active network cast receiver.
    pub fn sync_pause(&mut self, paused: bool) {
        let Some(target) = self.state.active_target().cloned() else {
            return;
        };
        if let CastTargetKind::DlnaMediaRenderer {
            control_url: Some(ctrl),
            ..
        } = &target.kind
        {
            let action = if paused { "Pause" } else { "Play" };
            let body = if paused {
                r#"<u:Pause xmlns:u="urn:schemas-upnp-org:service:AVTransport:1"><InstanceID>0</InstanceID></u:Pause>"#
            } else {
                r#"<u:Play xmlns:u="urn:schemas-upnp-org:service:AVTransport:1"><InstanceID>0</InstanceID><Speed>1</Speed></u:Play>"#
            };
            if let Err(err) = send_dlna_soap(ctrl, action, body) {
                self.state = CastState::Disconnected {
                    target_name: target.name,
                    reason: format!("Lost connection during {action}: {err}"),
                };
            }
        }
    }

    /// Cleanly stop casting and return playback to local-only stage.
    pub fn disconnect(&mut self) {
        if let Some(target) = self.state.active_target().cloned() {
            if let CastTargetKind::DlnaMediaRenderer {
                control_url: Some(ctrl),
                ..
            } = &target.kind
            {
                let body = r#"<u:Stop xmlns:u="urn:schemas-upnp-org:service:AVTransport:1"><InstanceID>0</InstanceID></u:Stop>"#;
                let _ = send_dlna_soap(ctrl, "Stop", body);
            }
            if let CastTargetKind::Chromecast { host, .. } = &target.kind {
                let _ = Command::new("catt").args(["-d", host, "stop"]).output();
            }
        }
        self.state = CastState::Idle;
    }

    fn resolve_castable_url(&mut self, source: &MediaSource) -> Result<String> {
        match source {
            MediaSource::StreamUrl { url } => Ok(url.clone()),
            MediaSource::LocalFile { path, .. } => {
                if !path.exists() {
                    return Err(AirDeckError::MissingFile(path.clone()));
                }
                if self.media_server.is_none() {
                    self.media_server = Some(LocalMediaServer::start()?);
                }
                Ok(self.media_server.as_ref().unwrap().expose_file(path))
            }
        }
    }
}

/// Detect connected external displays via `xrandr --listmonitors` (fallback when running headless/TUI).
pub fn detect_system_displays() -> Vec<CastTarget> {
    let Ok(output) = Command::new("xrandr").arg("--listmonitors").output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut targets = Vec::new();
    for (idx, line) in text.lines().skip(1).enumerate() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        let connector = parts[3].to_string();
        let geom = parts[2];
        let (w, h) = parse_xrandr_geometry(geom).unwrap_or((1920, 1080));
        let is_primary = parts[1].contains('*');
        let label = if is_primary {
            format!("Display {} — {} (Primary)", idx + 1, connector)
        } else {
            format!("External TV / Display {} — {}", idx + 1, connector)
        };
        targets.push(CastTarget {
            id: format!("display:{connector}"),
            name: label,
            subtitle: format!("{w}x{h} • Direct HDMI/DP Fullscreen Output"),
            kind: CastTargetKind::SecondaryDisplay {
                connector,
                monitor_index: idx,
                width: w,
                height: h,
            },
            available: true,
        });
    }
    targets
}

fn parse_xrandr_geometry(geom: &str) -> Option<(u32, u32)> {
    // e.g. "1920/527x1080/296+0+0"
    let dims = geom.split('+').next()?;
    let mut xy = dims.split('x');
    let w = xy.next()?.split('/').next()?.parse::<u32>().ok()?;
    let h = xy.next()?.split('/').next()?.parse::<u32>().ok()?;
    Some((w, h))
}

/// Real SSDP M-SEARCH UDP multicast discovery for DLNA/UPnP MediaRenderers on the LAN.
pub fn discover_dlna_renderers(timeout: Duration) -> Vec<CastTarget> {
    let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
        return Vec::new();
    };
    let _ = socket.set_read_timeout(Some(Duration::from_millis(120)));

    let msearch = concat!(
        "M-SEARCH * HTTP/1.1\r\n",
        "HOST: 239.255.255.250:1900\r\n",
        "MAN: \"ssdp:discover\"\r\n",
        "MX: 1\r\n",
        "ST: urn:schemas-upnp-org:service:AVTransport:1\r\n",
        "\r\n"
    );
    if socket
        .send_to(msearch.as_bytes(), "239.255.255.250:1900")
        .is_err()
    {
        return Vec::new();
    }

    let deadline = Instant::now() + timeout;
    let mut seen_locations = std::collections::HashSet::new();
    let mut results = Vec::new();
    let mut buf = [0u8; 4096];

    while Instant::now() < deadline {
        match socket.recv_from(&mut buf) {
            Ok((len, _addr)) => {
                let resp = String::from_utf8_lossy(&buf[..len]);
                let mut location = None;
                let mut server = None;
                for line in resp.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        match k.trim().to_ascii_lowercase().as_str() {
                            "location" => location = Some(v.trim().to_string()),
                            "server" => server = Some(v.trim().to_string()),
                            _ => {}
                        }
                    }
                }
                if let Some(loc) = location {
                    if seen_locations.insert(loc.clone()) {
                        let friendly = fetch_dlna_friendly_name(&loc)
                            .unwrap_or_else(|| format!("DLNA TV ({loc})"));
                        results.push(CastTarget {
                            id: format!("dlna:{loc}"),
                            name: friendly,
                            subtitle: format!(
                                "DLNA / UPnP TV{}",
                                server
                                    .as_deref()
                                    .map(|s| format!(" • {s}"))
                                    .unwrap_or_default()
                            ),
                            kind: CastTargetKind::DlnaMediaRenderer {
                                location_url: loc,
                                control_url: None,
                                server,
                            },
                            available: true,
                        });
                    }
                }
            }
            Err(_) => {
                if Instant::now() >= deadline {
                    break;
                }
            }
        }
    }
    results
}

/// Discover Google Cast / Chromecast devices via `avahi-browse` when available on Linux.
pub fn discover_chromecasts(_timeout: Duration) -> Vec<CastTarget> {
    let Ok(output) = Command::new("avahi-browse")
        .args(["-r", "-t", "-p", "_googlecast._tcp"])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut targets = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for line in stdout.lines() {
        if !line.starts_with('=') {
            continue;
        }
        let cols: Vec<&str> = line.split(';').collect();
        if cols.len() < 9 {
            continue;
        }
        let host = cols[7].trim().to_string();
        let port = cols[8].trim().parse::<u16>().unwrap_or(8009);
        if host.is_empty() || !seen.insert(format!("{host}:{port}")) {
            continue;
        }
        let txt = cols.get(9).copied().unwrap_or("");
        let friendly = extract_txt_kv(txt, "fn").unwrap_or_else(|| cols[3].to_string());
        let model = extract_txt_kv(txt, "md");
        targets.push(CastTarget {
            id: format!("chromecast:{host}:{port}"),
            name: friendly,
            subtitle: format!(
                "Chromecast ({host}:{port}){}",
                model
                    .as_deref()
                    .map(|m| format!(" • {m}"))
                    .unwrap_or_default()
            ),
            kind: CastTargetKind::Chromecast { host, port, model },
            available: true,
        });
    }
    targets
}

fn extract_txt_kv(txt: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    for part in txt.split('"') {
        if let Some(val) = part.strip_prefix(&prefix) {
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn try_chromecast_catt_cast(host: &str, media_url: &str) -> std::result::Result<(), String> {
    let out = Command::new("catt")
        .args(["-d", host, "cast", media_url])
        .output()
        .map_err(|_| "install `catt` for direct CastV2 control".to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            "CastV2 handoff rejected".to_string()
        } else {
            stderr
        })
    }
}

fn fetch_dlna_friendly_name(location_url: &str) -> Option<String> {
    let xml = http_get_text(location_url).ok()?;
    extract_xml_tag(&xml, "friendlyName")
}

fn resolve_dlna_control_url(location_url: &str) -> Result<String> {
    let xml = http_get_text(location_url)?;
    let parsed = url::Url::parse(location_url)
        .map_err(|e| AirDeckError::Cast(format!("invalid DLNA URL: {e}")))?;

    // Find the AVTransport service block and extract its <controlURL>
    let marker = "AVTransport";
    let idx = xml
        .find(marker)
        .ok_or_else(|| AirDeckError::Cast("AVTransport service not found in device XML".into()))?;
    let slice = &xml[idx..];
    let control = extract_xml_tag(slice, "controlURL")
        .ok_or_else(|| AirDeckError::Cast("controlURL missing in AVTransport XML".into()))?;
    let joined = parsed
        .join(&control)
        .map_err(|e| AirDeckError::Cast(format!("invalid controlURL: {e}")))?;
    Ok(joined.to_string())
}

fn dlna_set_uri_and_play(
    control_url: &str,
    media_url: &str,
    title: &str,
    paused: bool,
) -> Result<()> {
    let escaped_url = xml_escape(media_url);
    let escaped_title = xml_escape(title);
    let didl = format!(
        "&lt;DIDL-Lite xmlns=&quot;urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/&quot; \
         xmlns:dc=&quot;http://purl.org/dc/elements/1.1/&quot; \
         xmlns:upnp=&quot;urn:schemas-upnp-org:metadata-1-0/upnp/&quot;&gt;\
         &lt;item id=&quot;0&quot; parentID=&quot;-1&quot; restricted=&quot;1&quot;&gt;\
         &lt;dc:title&gt;{escaped_title}&lt;/dc:title&gt;\
         &lt;upnp:class&gt;object.item.videoItem&lt;/upnp:class&gt;\
         &lt;res protocolInfo=&quot;http-get:*:video/mp4:*&quot;&gt;{escaped_url}&lt;/res&gt;\
         &lt;/item&gt;&lt;/DIDL-Lite&gt;"
    );
    let set_body = format!(
        r#"<u:SetAVTransportURI xmlns:u="urn:schemas-upnp-org:service:AVTransport:1"><InstanceID>0</InstanceID><CurrentURI>{escaped_url}</CurrentURI><CurrentURIMetaData>{didl}</CurrentURIMetaData></u:SetAVTransportURI>"#
    );
    send_dlna_soap(control_url, "SetAVTransportURI", &set_body)?;
    if !paused {
        let play_body = r#"<u:Play xmlns:u="urn:schemas-upnp-org:service:AVTransport:1"><InstanceID>0</InstanceID><Speed>1</Speed></u:Play>"#;
        send_dlna_soap(control_url, "Play", play_body)?;
    }
    Ok(())
}

fn send_dlna_soap(control_url: &str, action: &str, inner_body: &str) -> Result<()> {
    let parsed = url::Url::parse(control_url)
        .map_err(|e| AirDeckError::Cast(format!("bad control URL: {e}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| AirDeckError::Cast("missing host".into()))?;
    let port = parsed.port_or_known_default().unwrap_or(80);
    let path = if let Some(q) = parsed.query() {
        format!("{}?{q}", parsed.path())
    } else {
        parsed.path().to_string()
    };

    let envelope = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body>{inner_body}</s:Body></s:Envelope>"#
    );

    let req = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: {host}:{port}\r\n\
         Content-Type: text/xml; charset=\"utf-8\"\r\n\
         Content-Length: {}\r\n\
         SOAPACTION: \"urn:schemas-upnp-org:service:AVTransport:1#{action}\"\r\n\
         Connection: close\r\n\r\n{envelope}",
        envelope.len()
    );

    let mut stream = TcpStream::connect((host, port))
        .map_err(|e| AirDeckError::Cast(format!("TCP connect failed: {e}")))?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    stream.write_all(req.as_bytes())?;

    let mut resp = String::new();
    let _ = stream.read_to_string(&mut resp);
    if resp.starts_with("HTTP/1.1 200") || resp.starts_with("HTTP/1.0 200") {
        Ok(())
    } else {
        let first_line = resp.lines().next().unwrap_or("empty response");
        Err(AirDeckError::Cast(format!("SOAP {action} failed: {first_line}")))
    }
}

fn http_get_text(raw_url: &str) -> Result<String> {
    let parsed = url::Url::parse(raw_url)
        .map_err(|e| AirDeckError::Cast(format!("invalid URL: {e}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| AirDeckError::Cast("missing host".into()))?;
    let port = parsed.port_or_known_default().unwrap_or(80);
    let path = if let Some(q) = parsed.query() {
        format!("{}?{q}", parsed.path())
    } else {
        parsed.path().to_string()
    };
    let mut stream = TcpStream::connect((host, port))
        .map_err(|e| AirDeckError::Cast(format!("connect error: {e}")))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes())?;
    let mut buf = String::new();
    let _ = stream.read_to_string(&mut buf);
    if let Some((_, body)) = buf.split_once("\r\n\r\n") {
        Ok(body.to_string())
    } else {
        Ok(buf)
    }
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    Some(xml[start..start + end].trim().to_string())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn detect_lan_ip() -> Option<IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip())
}

fn handle_http_media_request(mut stream: TcpStream, file_path: Option<PathBuf>) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut req_buf = [0u8; 4096];
    let n = stream.read(&mut req_buf)?;
    if n == 0 {
        return Ok(());
    }
    let req_text = String::from_utf8_lossy(&req_buf[..n]);
    let is_head = req_text.starts_with("HEAD ");

    let Some(path) = file_path.filter(|p| p.exists() && p.is_file()) else {
        let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        stream.write_all(resp.as_bytes())?;
        return Ok(());
    };

    let mut file = File::open(&path)?;
    let total_len = file.metadata()?.len();
    let mime = guess_mime(&path);

    let mut range_start = 0u64;
    let mut range_end = total_len.saturating_sub(1);
    let mut is_partial = false;

    for line in req_text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                if let Some(spec) = v.trim().strip_prefix("bytes=") {
                    let mut parts = spec.split('-');
                    if let Some(s) = parts.next().and_then(|x| x.parse::<u64>().ok()) {
                        range_start = s.min(total_len.saturating_sub(1));
                        is_partial = true;
                    }
                    if let Some(e) = parts.next().and_then(|x| x.parse::<u64>().ok()) {
                        range_end = e.min(total_len.saturating_sub(1));
                    }
                }
            }
        }
    }

    if range_end < range_start {
        range_end = total_len.saturating_sub(1);
    }
    let content_len = if total_len == 0 {
        0
    } else {
        range_end - range_start + 1
    };

    if is_partial && total_len > 0 {
        let hdr = format!(
            "HTTP/1.1 206 Partial Content\r\n\
             Content-Type: {mime}\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Range: bytes {range_start}-{range_end}/{total_len}\r\n\
             Content-Length: {content_len}\r\n\
             Connection: close\r\n\r\n"
        );
        stream.write_all(hdr.as_bytes())?;
    } else {
        let hdr = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: {mime}\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Length: {total_len}\r\n\
             Connection: close\r\n\r\n"
        );
        stream.write_all(hdr.as_bytes())?;
    }

    if is_head || content_len == 0 {
        return Ok(());
    }

    file.seek(SeekFrom::Start(range_start))?;
    let mut remaining = content_len;
    let mut chunk = [0u8; 64 * 1024];
    while remaining > 0 {
        let to_read = (remaining as usize).min(chunk.len());
        let read_n = file.read(&mut chunk[..to_read])?;
        if read_n == 0 {
            break;
        }
        if stream.write_all(&chunk[..read_n]).is_err() {
            break;
        }
        remaining -= read_n as u64;
    }
    Ok(())
}

fn guess_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("mov") => "video/quicktime",
        Some("ts" | "m2ts") => "video/mp2t",
        Some("mp3") => "audio/mpeg",
        Some("flac") => "audio/flac",
        Some("ogg" | "opus") => "audio/ogg",
        Some("wav") => "audio/wav",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cast_manager_handles_unavailable_and_secondary_display_disconnect() {
        let mut mgr = CastManager::new();
        let disp = CastTarget {
            id: "display:HDMI-1".to_string(),
            name: "Living Room TV".to_string(),
            subtitle: "1920x1080".to_string(),
            kind: CastTargetKind::SecondaryDisplay {
                connector: "HDMI-1".to_string(),
                monitor_index: 1,
                width: 1920,
                height: 1080,
            },
            available: true,
        };
        mgr.set_displays(vec![disp.clone()]);

        let st = mgr.connect("display:HDMI-1", None, false).unwrap();
        assert!(st.is_casting());

        // Simulate display unplugged
        mgr.set_displays(vec![]);
        assert!(matches!(mgr.state, CastState::Disconnected { .. }));

        // Trying to connect to a nonexistent target produces Unavailable state
        assert!(mgr.connect("dlna:nonexistent", None, false).is_err());
        assert!(matches!(mgr.state, CastState::Unavailable { .. }));
    }
}
