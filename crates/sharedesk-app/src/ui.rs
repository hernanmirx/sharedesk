use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Color32, ColorImage, Context, Pos2, Rect, RichText, TextureHandle, TextureOptions, Vec2};

use sharedesk_net::{TransferDirection, TransferStatus, ViewerSharedState};
use sharedesk_proto::{
    generate_temporary_password, hash_access_secret, AccountProfile, DeviceId, DeviceRecord,
    DirectoryEntry, InputEvent, MouseButton, StreamQuality, VideoCodec,
};

use crate::engine::{EngineEvent, EngineHandle, UiCommand};
use crate::keymap::{egui_key_to_keycode, is_non_text_control_key};
use crate::recents::{unix_now, RecentConnection, RecentsStore};

struct ActiveViewerUi {
    host_device_id: DeviceId,
    shared: Arc<Mutex<ViewerSharedState>>,
    texture: Option<TextureHandle>,
    last_frame_gen: u64,
    show_hud: bool,
    show_files_panel: bool,
    file_path_input: String,
    audio_muted: bool,
    relative_mouse: bool,
    last_mouse_norm: Option<(f32, f32)>,
    last_mouse_px: Option<Pos2>,
}

pub struct ShareDeskApp {
    engine: EngineHandle,
    server_url: String,
    local_device_id: DeviceId,
    gpu_summary: String,
    server_online: bool,
    ice_count: usize,
    host_session_count: usize,

    temp_password: String,
    unattended_password_input: String,
    has_unattended_password: bool,
    #[allow(dead_code)]
    windows_service_active: bool,

    // Quick connect form
    target_id_input: String,
    target_password_input: String,
    quality: StreamQuality,

    // Account & Address Book
    account_email: String,
    account_password: String,
    account_display_name: String,
    register_mode: bool,
    auth_token: Option<String>,
    account_profile: Option<AccountProfile>,
    bind_alias: String,
    devices: Vec<DeviceRecord>,

    // Global online directory
    directory: Vec<DirectoryEntry>,
    directory_error: Option<String>,
    last_directory_refresh: Option<Instant>,

    // Saved recent connections (encrypted at rest)
    recents_store: RecentsStore,
    recents: Vec<RecentConnection>,

    // Notifications
    status_banner: Option<(String, bool)>,

    // Active remote desktop viewer
    viewer: Option<ActiveViewerUi>,
}

impl ShareDeskApp {
    pub fn new(
        engine: EngineHandle,
        server_url: String,
        local_device_id: DeviceId,
        temp_password: String,
        has_unattended_password: bool,
        gpu_summary: String,
        #[allow(dead_code)]
    windows_service_active: bool,
        recents_store: RecentsStore,
        recents: Vec<RecentConnection>,
    ) -> Self {
        Self {
            engine,
            server_url,
            local_device_id,
            gpu_summary,
            server_online: false,
            ice_count: 0,
            host_session_count: 0,
            temp_password,
            unattended_password_input: String::new(),
            has_unattended_password,
            windows_service_active,
            target_id_input: String::new(),
            target_password_input: String::new(),
            quality: StreamQuality::default(),
            account_email: String::new(),
            account_password: String::new(),
            account_display_name: String::new(),
            register_mode: false,
            auth_token: None,
            account_profile: None,
            bind_alias: String::new(),
            devices: Vec::new(),
            directory: Vec::new(),
            directory_error: None,
            last_directory_refresh: None,
            recents_store,
            recents,
            status_banner: None,
            viewer: None,
        }
    }

    fn poll_engine_events(&mut self) {
        for ev in self.engine.drain_events() {
            match ev {
                EngineEvent::ServerConnected {
                    device_id,
                    ice_count,
                } => {
                    self.local_device_id = device_id;
                    self.server_online = true;
                    self.ice_count = ice_count;
                    self.status_banner = Some((
                        format!("Conectado al servidor · ID {} siempre en línea", device_id),
                        false,
                    ));
                }
                EngineEvent::ServerDisconnected(msg) => {
                    self.server_online = false;
                    self.status_banner = Some((msg, true));
                }
                EngineEvent::ServerError(msg) => {
                    self.status_banner = Some((msg, true));
                }
                EngineEvent::StatusNotice(msg) => {
                    self.status_banner = Some((msg, false));
                }
                EngineEvent::HostSessionCount(count) => {
                    self.host_session_count = count;
                }
                EngineEvent::ViewerStarted {
                    host_device_id,
                    shared,
                } => {
                    if let Some(hostname) = self.alias_for(host_device_id) {
                        if let Some(rec) = self.recents.iter_mut().find(|r| r.target_id == host_device_id) {
                            if rec.alias != hostname {
                                rec.alias = hostname;
                                self.recents_store.save(&self.recents);
                            }
                        }
                    }
                    self.viewer = Some(ActiveViewerUi {
                        host_device_id,
                        shared,
                        texture: None,
                        last_frame_gen: 0,
                        show_hud: true,
                        show_files_panel: false,
                        file_path_input: String::new(),
                        audio_muted: false,
                        relative_mouse: false,
                        last_mouse_norm: None,
                        last_mouse_px: None,
                    });
                    self.status_banner = None;
                }
                EngineEvent::ViewerEnded(reason) => {
                    self.viewer = None;
                    self.status_banner = Some((format!("Sesión finalizada: {reason}"), false));
                }
                EngineEvent::AccountAuthenticated { token, profile } => {
                    self.auth_token = Some(token);
                    self.status_banner = Some((
                        format!("Sesión iniciada como {}", profile.display_name),
                        false,
                    ));
                    self.account_profile = Some(profile);
                }
                EngineEvent::AccountError(err) => {
                    self.status_banner = Some((err, true));
                }
                EngineEvent::DevicesLoaded(devs) => {
                    self.devices = devs;
                }
                EngineEvent::DirectoryLoaded(hosts) => {
                    self.directory = hosts;
                    self.directory_error = None;
                }
                EngineEvent::DirectoryError(err) => {
                    self.directory_error = Some(err);
                }
            }
        }
    }

    fn alias_for(&self, target_id: DeviceId) -> Option<String> {
        if let Some(rec) = self.recents.iter().find(|r| r.target_id == target_id) {
            if !rec.alias.trim().is_empty() {
                return Some(rec.alias.clone());
            }
        }
        if let Some(dev) = self.devices.iter().find(|d| d.device_id == target_id) {
            if !dev.alias.trim().is_empty() {
                return Some(dev.alias.clone());
            }
        }
        self.directory
            .iter()
            .find(|h| h.device_id == target_id)
            .map(|h| h.hostname.clone())
    }

    fn remember_recent(&mut self, target_id: DeviceId, alias: Option<String>, password: String) {
        let alias = alias
            .filter(|a| !a.trim().is_empty())
            .or_else(|| self.alias_for(target_id))
            .unwrap_or_default();
        self.recents.retain(|r| r.target_id != target_id);
        self.recents.insert(
            0,
            RecentConnection {
                target_id,
                alias,
                password,
                last_used_unix: unix_now(),
            },
        );
        if self.recents.len() > 12 {
            self.recents.truncate(12);
        }
        self.recents_store.save(&self.recents);
    }

    fn remove_recent(&mut self, target_id: DeviceId) {
        self.recents.retain(|r| r.target_id != target_id);
        self.recents_store.save(&self.recents);
    }

    fn request_connect(&mut self, target_id: DeviceId, password: String) {
        self.target_id_input = target_id.formatted();
        self.target_password_input = password.clone();
        self.remember_recent(target_id, None, password.clone());
        self.engine.send(UiCommand::ConnectToPeer {
            target_id,
            password,
            quality: self.quality.clone(),
        });
    }

    fn refresh_directory(&mut self) {
        self.last_directory_refresh = Some(Instant::now());
        self.engine.send(UiCommand::RefreshDirectory {
            server_url: self.server_url.clone(),
        });
    }

    fn render_viewer(&mut self, ctx: &Context) {
        let mut disconnect = false;
        let mut input_events: Vec<InputEvent> = Vec::new();
        let mut send_clipboard: Option<String> = None;
        let mut audio_mute_changed: Option<bool> = None;
        let mut selected_display: Option<usize> = None;
        let mut send_file_path: Option<PathBuf> = None;

        if let Some(viewer) = self.viewer.as_mut() {
            // Upload newest decoded RGBA frame into GPU texture (wgpu)
            let (stats_snapshot, displays_snapshot, active_disp, transfers_snapshot) = {
                let st = viewer.shared.lock().unwrap();
                if st.frame_generation != viewer.last_frame_gen {
                    if let Some(frame) = &st.latest_frame {
                        let image = ColorImage::from_rgba_unmultiplied(
                            [frame.width as usize, frame.height as usize],
                            &frame.rgba,
                        );
                        match &mut viewer.texture {
                            Some(tex) => tex.set(image, TextureOptions::LINEAR),
                            None => {
                                viewer.texture = Some(ctx.load_texture(
                                    "sharedesk-remote-video",
                                    image,
                                    TextureOptions::LINEAR,
                                ));
                            }
                        }
                        viewer.last_frame_gen = st.frame_generation;
                    }
                }
                (
                    st.stats.clone(),
                    st.displays.clone(),
                    st.active_display,
                    st.transfers.clone(),
                )
            };

            egui::TopBottomPanel::top("viewer_toolbar").show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(format!("ShareDesk · {}", viewer.host_device_id));
                    ui.separator();

                    // Multi-monitor selector buttons
                    if !displays_snapshot.is_empty() {
                        for disp in &displays_snapshot {
                            let label = format!("🖥 {} ({}x{})", disp.index + 1, disp.width, disp.height);
                            if ui.selectable_label(disp.index == active_disp, label).clicked() {
                                selected_display = Some(disp.index);
                            }
                        }
                        ui.separator();
                    }

                    let zc_tag = if stats_snapshot.host_telemetry.zero_copy_gpu {
                        " [Zero-Copy GPU]"
                    } else {
                        ""
                    };
                    ui.label(format!(
                        "{:.0} FPS | RTT {:.1} ms | {:.2} Mbps | {}{}",
                        stats_snapshot.decode_fps,
                        stats_snapshot.rtt_ms,
                        stats_snapshot.rx_kbps / 1000.0,
                        if stats_snapshot.host_telemetry.encoder_name.is_empty() {
                            "H.264"
                        } else {
                            &stats_snapshot.host_telemetry.encoder_name
                        },
                        zc_tag,
                    ));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(RichText::new("Desconectar").color(Color32::from_rgb(255, 110, 110)))
                            .clicked()
                        {
                            disconnect = true;
                        }
                        if ui
                            .button(if viewer.show_files_panel { "📁 Cerrar Archivos" } else { "📁 Archivos" })
                            .clicked()
                        {
                            viewer.show_files_panel = !viewer.show_files_panel;
                        }
                        if ui
                            .button(if viewer.show_hud { "Ocultar HUD" } else { "Mostrar HUD" })
                            .clicked()
                        {
                            viewer.show_hud = !viewer.show_hud;
                        }
                        if ui
                            .button(if viewer.audio_muted { "🔇 Audio OFF" } else { "🔊 Audio ON" })
                            .clicked()
                        {
                            viewer.audio_muted = !viewer.audio_muted;
                            audio_mute_changed = Some(viewer.audio_muted);
                        }
                        if ui
                            .button(if viewer.relative_mouse { "🎮 Relativo" } else { "🖱 Absoluto" })
                            .clicked()
                        {
                            viewer.relative_mouse = !viewer.relative_mouse;
                            viewer.last_mouse_px = None;
                        }
                        if ui.button("📋 Portapapeles").clicked() {
                            if let Ok(mut cb) = arboard::Clipboard::new() {
                                if let Ok(text) = cb.get_text() {
                                    send_clipboard = Some(text);
                                }
                            }
                        }
                    });
                });
            });

            // Optional collapsible File Transfer side panel (also supports drag-and-drop onto window!)
            ctx.input(|inp| {
                for dropped in &inp.raw.dropped_files {
                    if let Some(path) = &dropped.path {
                        send_file_path = Some(path.clone());
                    }
                }
            });

            if viewer.show_files_panel {
                egui::SidePanel::right("files_panel")
                    .default_width(300.0)
                    .show(ctx, |ui| {
                        ui.heading("Transferencia de Archivos");
                        ui.label(
                            RichText::new("Arrastra cualquier archivo sobre la ventana o pega la ruta abajo (canal WebRTC separado con SHA-256).")
                                .weak()
                                .small(),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut viewer.file_path_input)
                                    .hint_text("/ruta/al/archivo...")
                                    .desired_width(200.0),
                            );
                            if ui.button("Enviar").clicked() && !viewer.file_path_input.trim().is_empty() {
                                send_file_path = Some(PathBuf::from(viewer.file_path_input.trim()));
                                viewer.file_path_input.clear();
                            }
                        });
                        ui.separator();
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            if transfers_snapshot.is_empty() {
                                ui.label(RichText::new("Sin transferencias en esta sesión.").weak());
                            } else {
                                for rec in transfers_snapshot.iter().rev() {
                                    let dir_icon = match rec.direction {
                                        TransferDirection::Sending => "⬆",
                                        TransferDirection::Receiving => "⬇",
                                    };
                                    let pct = if rec.total_bytes > 0 {
                                        (rec.bytes_done as f32 / rec.total_bytes as f32).clamp(0.0, 1.0)
                                    } else {
                                        1.0
                                    };
                                    ui.group(|ui| {
                                        ui.label(format!("{dir_icon} {}", rec.file_name));
                                        ui.add(egui::ProgressBar::new(pct).show_percentage());
                                        match &rec.status {
                                            TransferStatus::InProgress => {
                                                ui.label(RichText::new(format!("{}/{} bytes", rec.bytes_done, rec.total_bytes)).small());
                                            }
                                            TransferStatus::Completed { saved_path, verified } => {
                                                let badge = if *verified { "✅ SHA-256 OK" } else { "⚠ Sin verificar" };
                                                ui.label(RichText::new(badge).color(Color32::from_rgb(90, 235, 150)).small());
                                                if let Some(p) = saved_path {
                                                    ui.label(RichText::new(p).weak().small());
                                                }
                                            }
                                            TransferStatus::Failed(err) => {
                                                ui.label(RichText::new(format!("❌ {err}")).color(Color32::from_rgb(255, 110, 110)).small());
                                            }
                                        }
                                    });
                                }
                            }
                        });
                    });
            }

            egui::CentralPanel::default()
                .frame(egui::Frame::none().fill(Color32::BLACK))
                .show(ctx, |ui| {
                    let avail = ui.available_size();
                    if let Some(tex) = &viewer.texture {
                        let tex_size = tex.size_vec2();
                        let scale = (avail.x / tex_size.x.max(1.0))
                            .min(avail.y / tex_size.y.max(1.0));
                        let draw_size = tex_size * scale;
                        let offset = (avail - draw_size) * 0.5;
                        let top_left = ui.min_rect().min + offset;
                        let video_rect = Rect::from_min_size(top_left, draw_size);

                        ui.painter().image(
                            tex.id(),
                            video_rect,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );

                        // Capture pointer + wheel + keyboard inside the video surface
                        let resp = ui.allocate_rect(video_rect, egui::Sense::click_and_drag());
                        if let Some(pos) = resp.hover_pos() {
                            if viewer.relative_mouse {
                                if let Some(prev) = viewer.last_mouse_px {
                                    let dx = (pos.x - prev.x).round() as i32;
                                    let dy = (pos.y - prev.y).round() as i32;
                                    if dx != 0 || dy != 0 {
                                        input_events.push(InputEvent::MouseMoveRel { dx, dy });
                                    }
                                }
                                viewer.last_mouse_px = Some(pos);
                            } else {
                                let nx = ((pos.x - video_rect.min.x) / video_rect.width().max(1.0))
                                    .clamp(0.0, 1.0);
                                let ny = ((pos.y - video_rect.min.y) / video_rect.height().max(1.0))
                                    .clamp(0.0, 1.0);
                                let moved = viewer
                                    .last_mouse_norm
                                    .map(|(lx, ly)| (lx - nx).abs() > 0.0005 || (ly - ny).abs() > 0.0005)
                                    .unwrap_or(true);
                                if moved {
                                    viewer.last_mouse_norm = Some((nx, ny));
                                    input_events.push(InputEvent::MouseMoveAbs { x: nx, y: ny });
                                }
                            }
                        }

                        ctx.input(|inp| {
                            for ev in &inp.events {
                                match ev {
                                    egui::Event::PointerButton {
                                        button, pressed, ..
                                    } => {
                                        if resp.hovered() {
                                            let mb = match button {
                                                egui::PointerButton::Primary => MouseButton::Left,
                                                egui::PointerButton::Secondary => MouseButton::Right,
                                                egui::PointerButton::Middle => MouseButton::Middle,
                                                egui::PointerButton::Extra1 => MouseButton::Back,
                                                egui::PointerButton::Extra2 => MouseButton::Forward,
                                            };
                                            input_events.push(InputEvent::MouseButton {
                                                button: mb,
                                                pressed: *pressed,
                                            });
                                        }
                                    }
                                    egui::Event::MouseWheel { delta, .. } => {
                                        if resp.hovered() {
                                            let dy = (delta.y / 24.0).round() as i32;
                                            let dx = (delta.x / 24.0).round() as i32;
                                            if dx != 0 || dy != 0 {
                                                input_events.push(InputEvent::MouseWheel { dx, dy });
                                            }
                                        }
                                    }
                                    egui::Event::Text(text) => {
                                        if !viewer.relative_mouse {
                                            let filtered: String = text
                                                .chars()
                                                .filter(|&c| !c.is_control())
                                                .collect();
                                            if !filtered.is_empty() {
                                                input_events.push(InputEvent::Text(filtered));
                                            }
                                        }
                                    }
                                    egui::Event::Key {
                                        key,
                                        pressed,
                                        repeat,
                                        modifiers,
                                        ..
                                    } => {
                                        if *key == egui::Key::F9 && *pressed && !*repeat {
                                            viewer.show_hud = !viewer.show_hud;
                                        } else if let Some(code) = egui_key_to_keycode(*key) {
                                            let is_shortcut = modifiers.ctrl
                                                || modifiers.command
                                                || (modifiers.alt && !modifiers.shift);
                                            if viewer.relative_mouse || is_non_text_control_key(*key) {
                                                if !*repeat || is_non_text_control_key(*key) {
                                                    input_events.push(InputEvent::Key {
                                                        code,
                                                        pressed: *pressed,
                                                    });
                                                }
                                            } else if is_shortcut && *pressed && !*repeat {
                                                if modifiers.ctrl || modifiers.command {
                                                    input_events.push(InputEvent::Key {
                                                        code: sharedesk_proto::KeyCode::ControlLeft,
                                                        pressed: true,
                                                    });
                                                }
                                                if modifiers.alt {
                                                    input_events.push(InputEvent::Key {
                                                        code: sharedesk_proto::KeyCode::AltLeft,
                                                        pressed: true,
                                                    });
                                                }
                                                if modifiers.shift {
                                                    input_events.push(InputEvent::Key {
                                                        code: sharedesk_proto::KeyCode::ShiftLeft,
                                                        pressed: true,
                                                    });
                                                }
                                                input_events.push(InputEvent::Key {
                                                    code,
                                                    pressed: true,
                                                });
                                                input_events.push(InputEvent::Key {
                                                    code,
                                                    pressed: false,
                                                });
                                                if modifiers.shift {
                                                    input_events.push(InputEvent::Key {
                                                        code: sharedesk_proto::KeyCode::ShiftLeft,
                                                        pressed: false,
                                                    });
                                                }
                                                if modifiers.alt {
                                                    input_events.push(InputEvent::Key {
                                                        code: sharedesk_proto::KeyCode::AltLeft,
                                                        pressed: false,
                                                    });
                                                }
                                                if modifiers.ctrl || modifiers.command {
                                                    input_events.push(InputEvent::Key {
                                                        code: sharedesk_proto::KeyCode::ControlLeft,
                                                        pressed: false,
                                                    });
                                                }
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        });

                        if viewer.show_hud {
                            egui::Area::new(egui::Id::new("parsec_hud"))
                                .fixed_pos(video_rect.min + Vec2::new(14.0, 14.0))
                                .show(ctx, |ui| {
                                    egui::Frame::none()
                                        .fill(Color32::from_rgba_unmultiplied(15, 18, 24, 210))
                                        .rounding(8.0)
                                        .inner_margin(8.0)
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "⚡ {:.0} FPS · RTT {:.1} ms · {:.1} Mbps · {}x{}",
                                                    stats_snapshot.decode_fps,
                                                    stats_snapshot.rtt_ms,
                                                    stats_snapshot.rx_kbps / 1000.0,
                                                    stats_snapshot.host_telemetry.width,
                                                    stats_snapshot.host_telemetry.height,
                                                ))
                                                .color(Color32::from_rgb(100, 245, 160))
                                                .monospace(),
                                            );
                                        });
                                });
                        }
                    } else {
                        ui.centered_and_justified(|ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(40.0);
                                ui.label(
                                    RichText::new(format!(
                                        "Negociando WebRTC P2P con {} ({} / ICE: {})...",
                                        viewer.host_device_id,
                                        stats_snapshot.connection_state,
                                        stats_snapshot.ice_state,
                                    ))
                                    .size(18.0)
                                    .color(Color32::LIGHT_GRAY),
                                );
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new(format!(
                                        "Paquetes RTP video: {} · Frames decodificados: {} · Audio: {}",
                                        stats_snapshot.rtp_video_packets,
                                        stats_snapshot.frames_received,
                                        stats_snapshot.audio_packets_received,
                                    ))
                                    .monospace()
                                    .color(Color32::from_rgb(150, 190, 220)),
                                );
                                if let Some(err) = &stats_snapshot.last_error {
                                    ui.add_space(12.0);
                                    ui.label(
                                        RichText::new(format!("⚠ {err}"))
                                            .size(15.0)
                                            .color(Color32::from_rgb(255, 110, 110)),
                                    );
                                } else if stats_snapshot.rtp_video_packets == 0 {
                                    ui.add_space(12.0);
                                    ui.label(
                                        RichText::new(
                                            "Tip: si ICE no pasa a Connected, permite tráfico UDP en el firewall LAN.\nSi ya está Connected pero RTP=0, acepta compartir pantalla en el equipo Host (Wayland) y verifica que FFmpeg esté instalado en ambos equipos.",
                                        )
                                        .small()
                                        .color(Color32::GRAY),
                                    );
                                }
                            });
                        });
                    }
                });
        }

        for ev in input_events {
            self.engine.send(UiCommand::SendInput(ev));
        }
        if let Some(text) = send_clipboard {
            self.engine.send(UiCommand::SendClipboard(text));
        }
        if let Some(muted) = audio_mute_changed {
            self.engine.send(UiCommand::SetAudioMuted(muted));
        }
        if let Some(idx) = selected_display {
            self.engine.send(UiCommand::SelectDisplay(idx));
        }
        if let Some(path) = send_file_path {
            self.engine.send(UiCommand::SendFileToHost(path));
        }
        if disconnect {
            self.engine.send(UiCommand::DisconnectViewer);
        }

        // Repaint smoothly at ~60 Hz while viewing live video
        ctx.request_repaint_after(Duration::from_millis(16));
    }

    fn render_dashboard(&mut self, ctx: &Context) {
        if self.server_online
            && self
                .last_directory_refresh
                .map(|t| t.elapsed() >= Duration::from_secs(10))
                .unwrap_or(true)
        {
            self.refresh_directory();
        }

        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("ShareDesk")
                        .strong()
                        .size(20.0)
                        .color(Color32::from_rgb(76, 209, 145)),
                );
                ui.label(RichText::new("Low-Latency Remote Desktop (WebRTC + wgpu)").weak());
                ui.separator();

                ui.label("Servidor:");
                ui.add(egui::TextEdit::singleline(&mut self.server_url).desired_width(210.0));
                if ui.button("Reconectar").clicked() {
                    self.engine.send(UiCommand::ConnectServer {
                        server_url: self.server_url.clone(),
                    });
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (dot_color, text) = if self.server_online {
                        (
                            Color32::from_rgb(64, 220, 128),
                            format!("● En línea (ICE: {})", self.ice_count),
                        )
                    } else {
                        (Color32::from_rgb(240, 100, 100), "● Desconectado".into())
                    };
                    ui.label(RichText::new(text).color(dot_color));
                });
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            if let Some((msg, is_err)) = &self.status_banner {
                let color = if *is_err {
                    Color32::from_rgb(255, 115, 115)
                } else {
                    Color32::from_rgb(100, 225, 165)
                };
                egui::Frame::none()
                    .fill(Color32::from_rgb(28, 32, 42))
                    .rounding(6.0)
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(msg).color(color));
                        });
                    });
                ui.add_space(8.0);
            }

            ui.columns(2, |cols| {
                // LEFT COLUMN: Local Host Identity (TeamViewer / RustDesk style)
                cols[0].group(|ui| {
                    ui.set_min_height(250.0);
                    ui.heading("Este Equipo (Host)");
                    ui.label("Comparte tu ID único y contraseña para recibir conexiones remotas.");
                    ui.add_space(10.0);

                    ui.label(RichText::new("Tu ID de ShareDesk").weak());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(self.local_device_id.formatted())
                                .size(30.0)
                                .monospace()
                                .strong()
                                .color(Color32::from_rgb(120, 215, 255)),
                        );
                        if ui.button("Copiar ID").clicked() {
                            ui.output_mut(|o| o.copied_text = self.local_device_id.compact());
                        }
                    });

                    ui.add_space(10.0);
                    ui.label(RichText::new("Contraseña temporal").weak());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&self.temp_password)
                                .size(22.0)
                                .monospace()
                                .strong()
                                .color(Color32::from_rgb(255, 210, 110)),
                        );
                        if ui.button("Copiar").clicked() {
                            ui.output_mut(|o| o.copied_text = self.temp_password.clone());
                        }
                        if ui.button("Regenerar").clicked() {
                            self.temp_password = generate_temporary_password();
                            self.engine.send(UiCommand::UpdateTempPassword {
                                temp_password: self.temp_password.clone(),
                            });
                        }
                    });

                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(if self.has_unattended_password {
                            "Acceso desatendido: ACTIVO (contraseña fija configurada)"
                        } else {
                            "Configurar contraseña fija (acceso desatendido 24/7)"
                        })
                        .weak(),
                    );
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.unattended_password_input)
                                .password(true)
                                .hint_text("Nueva contraseña fija..."),
                        );
                        if ui.button("Guardar").clicked() && !self.unattended_password_input.is_empty() {
                            let h = hash_access_secret(self.unattended_password_input.trim());
                            self.has_unattended_password = true;
                            self.unattended_password_input.clear();
                            self.engine.send(UiCommand::UpdateUnattendedPassword {
                                unattended_hash: Some(h),
                            });
                            self.status_banner = Some((
                                "Contraseña fija de acceso desatendido guardada (disponible incluso con pantalla bloqueada)".into(),
                                false,
                            ));
                        }
                    });

                    #[cfg(target_os = "linux")]
                    {
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if sharedesk_capture::linux_kms::is_linux_kms_ready() {
                                ui.label(
                                    RichText::new("🟢 Pantalla de bloqueo REAL (Linux KMS): ACTIVA")
                                        .small()
                                        .color(Color32::from_rgb(80, 235, 140)),
                                );
                            } else if ui
                                .button("🔓 Habilitar Pantalla de Bloqueo Real (Linux KMS)")
                                .on_hover_text(
                                    "Configura /usr/local/lib/sharedesk/ffmpeg-kms (cap_sys_admin) para ver y desbloquear la pantalla de bloqueo nativa de KDE/GNOME directamente.",
                                )
                                .clicked()
                            {
                                self.engine.send(UiCommand::EnableLinuxKmsLockScreen);
                            }

                            if std::env::var_os("WAYLAND_DISPLAY").is_some()
                                && ui
                                    .button("🖥 Re-seleccionar pantallas (Wayland)")
                                    .on_hover_text(
                                        "Abre el selector de KDE/GNOME para autorizar tus monitores en sesión desbloqueada.",
                                    )
                                    .clicked()
                            {
                                self.engine.send(UiCommand::ResetWaylandPortal);
                            }
                        });
                    }

                    #[cfg(target_os = "windows")]
                    {
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if self.windows_service_active {
                                ui.label(
                                    RichText::new("🟢 Servicio Windows 24/7 ACTIVO (acceso en pantalla de bloqueo)")
                                        .small()
                                        .color(Color32::from_rgb(80, 235, 140)),
                                );
                                if ui.small_button("Reinstalar/Sincronizar").clicked() {
                                    self.engine.send(UiCommand::InstallWindowsService);
                                }
                                if ui.small_button("Desinstalar Servicio").clicked() {
                                    self.engine.send(UiCommand::UninstallWindowsService);
                                    self.windows_service_active = false;
                                }
                            } else if ui
                                .button("🔓 Habilitar acceso en Pantalla de Bloqueo (Servicio Windows)")
                                .on_hover_text(
                                    "Instala ShareDesk como servicio LocalSystem para ver y desbloquear la pantalla de bloqueo de Windows 10/11 remotamente desde el móvil.",
                                )
                                .clicked()
                            {
                                self.engine.send(UiCommand::InstallWindowsService);
                                self.windows_service_active = true;
                            }
                        });
                    }

                    if self.host_session_count > 0 {
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "🟢 {} cliente(s) conectado(s) a este escritorio",
                                    self.host_session_count
                                ))
                                .color(Color32::from_rgb(80, 235, 140)),
                            );
                            if ui.button("Cerrar sesiones").clicked() {
                                self.engine.send(UiCommand::DisconnectAllHosts);
                            }
                        });
                    }
                });

                // RIGHT COLUMN: Connect to Remote Device + Parsec/Sunshine Quality Settings
                cols[1].group(|ui| {
                    ui.set_min_height(250.0);
                    ui.heading("Conectar a Escritorio Remoto");
                    ui.label("Ingresa el ID de 9 dígitos del equipo destino.");
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        ui.label("ID remoto:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.target_id_input)
                                .hint_text("Ej. 482 910 374")
                                .desired_width(180.0),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("Contraseña:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.target_password_input)
                                .password(true)
                                .hint_text("Temporal o fija")
                                .desired_width(180.0),
                        );
                    });

                    ui.add_space(10.0);
                    ui.label(RichText::new("Perfil de Streaming Baja Latencia").strong());

                    ui.horizontal(|ui| {
                        ui.label("FPS:");
                        for fps in [30u32, 60, 120] {
                            ui.selectable_value(&mut self.quality.target_fps, fps, format!("{fps}"));
                        }
                        ui.separator();
                        ui.label("Códec:");
                        ui.selectable_value(&mut self.quality.codec, VideoCodec::H264, "H.264");
                        ui.selectable_value(&mut self.quality.codec, VideoCodec::Hevc, "HEVC");
                    });

                    ui.horizontal(|ui| {
                        ui.label("Bitrate (Mbps):");
                        let mut mbps = self.quality.bitrate_kbps / 1000;
                        if ui.add(egui::Slider::new(&mut mbps, 2..=40)).changed() {
                            self.quality.bitrate_kbps = mbps * 1000;
                        }
                    });

                    ui.checkbox(
                        &mut self.quality.prefer_hardware,
                        "Usar aceleración por hardware GPU (NVENC / VAAPI / QSV / AMF)",
                    );
                    ui.checkbox(
                        &mut self.quality.enable_audio,
                        "Transmitir audio del escritorio en tiempo real (Opus 48 kHz)",
                    );
                    ui.label(
                        RichText::new(format!("Motor detectado: {}", self.gpu_summary))
                            .small()
                            .color(Color32::from_rgb(120, 215, 255)),
                    );

                    ui.add_space(10.0);
                    if ui
                        .add_sized(
                            [180.0, 34.0],
                            egui::Button::new(RichText::new("🚀 Conectar").size(16.0).strong()),
                        )
                        .clicked()
                    {
                        match self.target_id_input.parse::<DeviceId>() {
                            Ok(target_id) => {
                                let password = self.target_password_input.clone();
                                self.request_connect(target_id, password);
                            }
                            Err(_) => {
                                self.status_banner = Some((
                                    "ID inválido: ingresa 9 dígitos (ej. 482 910 374)".into(),
                                    true,
                                ));
                            }
                        }
                    }

                    if !self.recents.is_empty() {
                        ui.add_space(10.0);
                        ui.separator();
                        ui.label(RichText::new("Conexiones recientes (contraseña guardada)").strong());
                        egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                            for rec in self.recents.clone() {
                                ui.horizontal(|ui| {
                                    let label = if rec.alias.trim().is_empty() {
                                        rec.target_id.formatted()
                                    } else {
                                        format!("{} · {}", rec.alias, rec.target_id.formatted())
                                    };
                                    ui.label(RichText::new(label).monospace());
                                    if ui
                                        .small_button("Conectar")
                                        .on_hover_text("Conectar usando la contraseña guardada")
                                        .clicked()
                                    {
                                        self.request_connect(rec.target_id, rec.password.clone());
                                    }
                                    if ui.small_button("Cargar").clicked() {
                                        self.target_id_input = rec.target_id.formatted();
                                        self.target_password_input = rec.password.clone();
                                    }
                                    if ui.small_button("✕").clicked() {
                                        self.remove_recent(rec.target_id);
                                    }
                                });
                            }
                        });
                    }
                });
            });

            ui.add_space(12.0);

            // BOTTOM SECTION: User Account & Device Address Book
            ui.group(|ui| {
                ui.heading("Cuenta y Libreta de Equipos");
                if let (Some(profile), Some(token)) =
                    (self.account_profile.clone(), self.auth_token.clone())
                {
                    ui.horizontal(|ui| {
                        ui.label(format!(
                            "Conectado como {} ({})",
                            profile.display_name, profile.email
                        ));
                        ui.separator();
                        ui.add(
                            egui::TextEdit::singleline(&mut self.bind_alias)
                                .hint_text("Alias para este PC (ej. Oficina Linux)")
                                .desired_width(220.0),
                        );
                        if ui.button("Vincular este equipo").clicked() {
                            self.engine.send(UiCommand::BindCurrentDevice {
                                server_url: self.server_url.clone(),
                                token: token.clone(),
                                alias: self.bind_alias.clone(),
                            });
                        }
                        if ui.button("Actualizar lista").clicked() {
                            self.engine.send(UiCommand::RefreshDevices {
                                server_url: self.server_url.clone(),
                                token: token.clone(),
                            });
                        }
                    });

                    ui.add_space(8.0);
                    if self.devices.is_empty() {
                        ui.label(RichText::new("Aún no tienes equipos vinculados a esta cuenta.").weak());
                    } else {
                        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                            for dev in &self.devices.clone() {
                                ui.horizontal(|ui| {
                                    let (dot, color) = if dev.online {
                                        ("●", Color32::from_rgb(70, 230, 130))
                                    } else {
                                        ("●", Color32::GRAY)
                                    };
                                    ui.label(RichText::new(dot).color(color));
                                    ui.strong(&dev.alias);
                                    ui.label(
                                        RichText::new(format!(
                                            "[{}] · {}",
                                            dev.device_id.formatted(),
                                            dev.os.as_str()
                                        ))
                                        .monospace(),
                                    );
                                    if ui.button("Seleccionar").clicked() {
                                        self.target_id_input = dev.device_id.formatted();
                                    }
                                });
                            }
                        });
                    }
                } else {
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.register_mode, false, "Iniciar Sesión");
                        ui.selectable_value(&mut self.register_mode, true, "Crear Cuenta");
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Email:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.account_email).desired_width(190.0),
                        );
                        if self.register_mode {
                            ui.label("Nombre:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.account_display_name)
                                    .desired_width(140.0),
                            );
                        }
                        ui.label("Contraseña:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.account_password)
                                .password(true)
                                .desired_width(140.0),
                        );
                        let btn_label = if self.register_mode {
                            "Registrarse"
                        } else {
                            "Entrar"
                        };
                        if ui.button(btn_label).clicked() {
                            if self.register_mode {
                                self.engine.send(UiCommand::AccountRegister {
                                    server_url: self.server_url.clone(),
                                    email: self.account_email.clone(),
                                    display_name: self.account_display_name.clone(),
                                    password: self.account_password.clone(),
                                });
                            } else {
                                self.engine.send(UiCommand::AccountLogin {
                                    server_url: self.server_url.clone(),
                                    email: self.account_email.clone(),
                                    password: self.account_password.clone(),
                                });
                            }
                        }
                    });
                }
            });

            ui.add_space(12.0);

            // GLOBAL ONLINE DIRECTORY
            ui.group(|ui| {
                ui.horizontal(|ui| {
                    ui.heading("Directorio Global de Hosts en Línea");
                    if ui.button("Actualizar ahora").clicked() {
                        self.refresh_directory();
                    }
                    if let Some(last) = self.last_directory_refresh {
                        ui.label(
                            RichText::new(format!(
                                "Actualizado hace {} s",
                                last.elapsed().as_secs()
                            ))
                            .weak()
                            .small(),
                        );
                    }
                });
                if let Some(err) = &self.directory_error {
                    ui.label(
                        RichText::new(format!("No se pudo obtener el directorio: {err}"))
                            .color(Color32::from_rgb(255, 115, 115))
                            .small(),
                    );
                }
                let hosts: Vec<DirectoryEntry> = self
                    .directory
                    .iter()
                    .filter(|h| h.device_id != self.local_device_id)
                    .cloned()
                    .collect();
                if hosts.is_empty() {
                    ui.label(
                        RichText::new(
                            "No hay otros hosts en línea conectados al servidor en este momento.",
                        )
                        .weak(),
                    );
                } else {
                    egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                        for host in hosts {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("●").color(Color32::from_rgb(70, 230, 130)),
                                );
                                ui.strong(&host.hostname);
                                ui.label(
                                    RichText::new(format!(
                                        "[{}] · {}",
                                        host.device_id.formatted(),
                                        host.os.as_str()
                                    ))
                                    .monospace(),
                                );
                                if ui.button("Seleccionar").clicked() {
                                    self.target_id_input = host.device_id.formatted();
                                    if let Some(rec) =
                                        self.recents.iter().find(|r| r.target_id == host.device_id)
                                    {
                                        self.target_password_input = rec.password.clone();
                                    }
                                }
                                if let Some(rec) =
                                    self.recents.iter().find(|r| r.target_id == host.device_id)
                                {
                                    if ui
                                        .small_button("Conectar")
                                        .on_hover_text("Conectar usando la contraseña guardada")
                                        .clicked()
                                    {
                                        self.request_connect(host.device_id, rec.password.clone());
                                    }
                                }
                            });
                        }
                    });
                }
            });
            });
        });

        // Poll engine status cleanly at ~10 Hz when idle on dashboard
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

impl eframe::App for ShareDeskApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.poll_engine_events();
        if self.viewer.is_some() {
            self.render_viewer(ctx);
        } else {
            self.render_dashboard(ctx);
        }
    }
}

