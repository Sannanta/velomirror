use crate::save_config;
use crate::session::SessionManager;
use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, FontId, RichText, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};
use velomirror_core::{
    ConnectionMode, DecoderPreference, DevicePlatform, InputEvent, MouseButton, MirrorConfig,
    ResolutionMode, SessionState, TouchAction, VideoCodec, VideoFrame,
};

pub struct VeloMirrorApp {
    session: SessionManager,
    config: MirrorConfig,
    video_texture: Option<TextureHandle>,
    last_frame_gen: u64,
    last_frame: Option<VideoFrame>,
    fullscreen: bool,
    sidebar_visible: bool,
    wireless_ip_input: String,
    pairing_ip_input: String,
    pairing_code_input: String,
    pointer_pressed: bool,
    toast_message: Option<String>,
}

impl VeloMirrorApp {
    pub fn new(cc: &eframe::CreationContext<'_>, config: MirrorConfig, auto_demo: bool) -> Self {
        apply_dark_pro_theme(&cc.egui_ctx);

        let mut session = SessionManager::new();
        session.refresh_devices();
        if auto_demo {
            session.start_demo_stream(config.max_fps);
        }

        Self {
            session,
            config,
            video_texture: None,
            last_frame_gen: 0,
            last_frame: None,
            fullscreen: false,
            sidebar_visible: true,
            wireless_ip_input: "192.168.1.100:5555".into(),
            pairing_ip_input: "192.168.1.100:37123".into(),
            pairing_code_input: String::new(),
            pointer_pressed: false,
            toast_message: None,
        }
    }

    fn upload_latest_frame(&mut self, ctx: &egui::Context) {
        if let Some(frame) = self.session.frame_slot.take_if_newer(&mut self.last_frame_gen) {
            let size = [frame.width as usize, frame.height as usize];
            let image = ColorImage::from_rgba_unmultiplied(size, &frame.data);
            match self.video_texture.as_mut() {
                Some(tex) => tex.set(image, TextureOptions::LINEAR),
                None => {
                    self.video_texture =
                        Some(ctx.load_texture("velomirror_stream", image, TextureOptions::LINEAR));
                }
            }
            self.last_frame = Some(frame);
        }
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
    }
}

impl eframe::App for VeloMirrorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.upload_latest_frame(ctx);

        if ctx.input(|i| i.key_pressed(egui::Key::F11)) {
            self.toggle_fullscreen(ctx);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && self.fullscreen {
            self.toggle_fullscreen(ctx);
        }

        let status = self.session.snapshot();
        let telemetry = self.session.frame_slot.telemetry();
        let is_streaming = matches!(status.state, SessionState::Streaming { .. });

        // Request continuous repaints while mirroring so native 60/120Hz frames display immediately.
        if is_streaming {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }

        // Top toolbar (hidden in fullscreen for distraction-free native mirroring)
        if !self.fullscreen {
            egui::TopBottomPanel::top("top_bar")
                .exact_height(46.0)
                .show(ctx, |ui| {
                    ui.horizontal_centered(|ui| {
                        if ui
                            .button(if self.sidebar_visible { "◧ Hide Panel" } else { "◧ Show Panel" })
                            .clicked()
                        {
                            self.sidebar_visible = !self.sidebar_visible;
                        }
                        ui.separator();
                        ui.label(
                            RichText::new("VELOMIRROR")
                                .strong()
                                .color(Color32::from_rgb(56, 189, 248))
                                .size(15.0),
                        );
                        ui.label(
                            RichText::new("Windows 10/11 • Native Res & FPS")
                                .weak()
                                .size(12.0),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if is_streaming && ui.button("⏹ Stop").clicked() {
                                self.session.stop_all();
                                self.video_texture = None;
                                self.last_frame = None;
                            }
                            if ui.button("⛶ Fullscreen (F11)").clicked() {
                                self.toggle_fullscreen(ctx);
                            }
                            if let Some(ref frame) = self.last_frame {
                                if ui.button("📷 Screenshot").clicked() {
                                    match self.session.save_screenshot(frame) {
                                        Ok(path) => {
                                            self.toast_message = Some(format!("Saved {path}"));
                                        }
                                        Err(e) => {
                                            self.toast_message =
                                                Some(format!("Screenshot failed: {e}"));
                                        }
                                    }
                                }
                            }
                            ui.checkbox(&mut self.config.show_hud, "HUD");
                        });
                    });
                });
        }

        // Left sidebar: devices, iOS AirPlay, Android Wireless, quality settings
        if self.sidebar_visible && !self.fullscreen {
            egui::SidePanel::left("sidebar")
                .default_width(310.0)
                .resizable(true)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.add_space(6.0);

                        // 1. Connected Devices Section
                        ui.horizontal(|ui| {
                            ui.heading("Devices (USB & Wi-Fi)");
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui
                                    .add_enabled(!status.scanning, egui::Button::new("🔄 Scan"))
                                    .clicked()
                                {
                                    self.session.refresh_devices();
                                }
                            });
                        });
                        ui.add_space(4.0);

                        if status.devices.is_empty() {
                            ui.label(
                                RichText::new(
                                    "No USB/ADB devices yet.\n• Android: enable USB Debugging\n• iOS USB: install Apple Devices / iTunes",
                                )
                                .weak()
                                .size(12.0),
                            );
                        } else {
                            for dev in &status.devices {
                                egui::Frame::group(ui.style())
                                    .corner_radius(CornerRadius::same(8))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let badge_color = match dev.platform {
                                                DevicePlatform::Android => {
                                                    Color32::from_rgb(74, 222, 128)
                                                }
                                                DevicePlatform::Ios => {
                                                    Color32::from_rgb(56, 189, 248)
                                                }
                                            };
                                            ui.label(
                                                RichText::new(format!(
                                                    "[{} • {}]",
                                                    dev.platform, dev.mode
                                                ))
                                                .color(badge_color)
                                                .strong()
                                                .size(11.0),
                                            );
                                            ui.label(RichText::new(&dev.name).strong());
                                        });
                                        ui.add_space(4.0);
                                        ui.horizontal(|ui| {
                                            if dev.platform == DevicePlatform::Android {
                                                if ui
                                                    .add_enabled(
                                                        dev.authorized,
                                                        egui::Button::new("▶ Mirror"),
                                                    )
                                                    .clicked()
                                                {
                                                    save_config(&self.config);
                                                    self.session.start_android_mirror(
                                                        dev.clone(),
                                                        self.config.clone(),
                                                    );
                                                }
                                                if dev.mode == ConnectionMode::WiredUsb
                                                    && dev.authorized
                                                    && ui.button("📶 USB → Wi-Fi").clicked()
                                                {
                                                    self.session
                                                        .switch_android_usb_to_wifi(dev.id.clone());
                                                }
                                            } else {
                                                ui.label(
                                                    RichText::new("Detected via usbmuxd")
                                                        .weak()
                                                        .size(11.5),
                                                );
                                            }
                                        });
                                    });
                                ui.add_space(4.0);
                            }
                        }

                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(6.0);

                        // 2. iOS Wireless AirPlay Receiver
                        ui.heading("iOS Wireless (AirPlay)");
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label("Name:");
                            ui.text_edit_singleline(&mut self.config.airplay_name);
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let ap_label = if status.airplay_running {
                                "⏹ Stop AirPlay"
                            } else {
                                "📡 Start AirPlay"
                            };
                            if ui.button(ap_label).clicked() {
                                save_config(&self.config);
                                self.session.toggle_airplay_receiver(&self.config);
                            }
                            if ui
                                .button("🛡 Allow Firewall")
                                .on_hover_text(
                                    "Add Windows Defender Firewall inbound rule for velomirror.exe (Private & Public Wi-Fi)",
                                )
                                .clicked()
                            {
                                self.toast_message = Some(self.session.allow_windows_firewall());
                            }
                        });
                        if status.airplay_running {
                            if let Some((ips, ntp_port)) = self.session.airplay_endpoints() {
                                let ip_list = if ips.is_empty() {
                                    "auto".to_string()
                                } else {
                                    ips.join(", ")
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "LAN: {ip_list}\nPorts: RTSP :{} | Video :{} | NTP :{ntp_port}",
                                        self.config.airplay_rtsp_port,
                                        self.config.airplay_mirror_port,
                                    ))
                                    .color(Color32::from_rgb(56, 189, 248))
                                    .size(11.5),
                                );
                            }
                            let logs = self.session.airplay_logs();
                            ui.collapsing(format!("AirPlay Log ({})", logs.len()), |ui| {
                                egui::ScrollArea::vertical()
                                    .max_height(120.0)
                                    .stick_to_bottom(true)
                                    .show(ui, |ui| {
                                        for line in &logs {
                                            ui.label(
                                                RichText::new(line)
                                                    .monospace()
                                                    .size(10.5)
                                                    .color(Color32::from_rgb(203, 213, 225)),
                                            );
                                        }
                                    });
                            });
                        }

                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(6.0);

                        // 3. Android Wireless Debugging / TCP-IP
                        ui.heading("Android Wireless (Wi-Fi)");
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.text_edit_singleline(&mut self.wireless_ip_input);
                            if ui.button("Connect").clicked() {
                                self.session
                                    .connect_android_wireless(self.wireless_ip_input.trim().into());
                            }
                        });
                        if !status.wireless_adb_targets.is_empty() {
                            ui.label(RichText::new("Discovered via mDNS:").weak().size(11.5));
                            for t in &status.wireless_adb_targets {
                                let ep = t.endpoint();
                                if ui.small_button(format!("+ {ep}")).clicked() {
                                    self.wireless_ip_input = ep.clone();
                                    self.session.connect_android_wireless(ep);
                                }
                            }
                        }
                        ui.collapsing("Android 11+ Pair Code", |ui| {
                            ui.horizontal(|ui| {
                                ui.label("IP:Port");
                                ui.text_edit_singleline(&mut self.pairing_ip_input);
                            });
                            ui.horizontal(|ui| {
                                ui.label("Code  ");
                                ui.text_edit_singleline(&mut self.pairing_code_input);
                            });
                            if ui.button("Pair Device").clicked() {
                                self.session.pair_android_wireless(
                                    self.pairing_ip_input.trim().into(),
                                    self.pairing_code_input.trim().into(),
                                );
                            }
                        });

                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(6.0);

                        // 4. Native Quality & Performance Settings
                        ui.heading("Stream Quality");
                        ui.add_space(4.0);

                        egui::ComboBox::from_label("Resolution")
                            .selected_text(match self.config.resolution {
                                ResolutionMode::Native => "Native (Original)".to_string(),
                                ResolutionMode::MaxDimension(px) => format!("Max {px}p"),
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.config.resolution,
                                    ResolutionMode::Native,
                                    "Native (Original)",
                                );
                                ui.selectable_value(
                                    &mut self.config.resolution,
                                    ResolutionMode::MaxDimension(1920),
                                    "Max 1920p",
                                );
                                ui.selectable_value(
                                    &mut self.config.resolution,
                                    ResolutionMode::MaxDimension(2560),
                                    "Max 2560p (2K)",
                                );
                                ui.selectable_value(
                                    &mut self.config.resolution,
                                    ResolutionMode::MaxDimension(3840),
                                    "Max 3840p (4K)",
                                );
                            });

                        egui::ComboBox::from_label("Target FPS")
                            .selected_text(if self.config.max_fps == 0 {
                                "Native (60/90/120Hz)".to_string()
                            } else {
                                format!("{} FPS", self.config.max_fps)
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.config.max_fps,
                                    0,
                                    "Native (60/90/120Hz)",
                                );
                                ui.selectable_value(&mut self.config.max_fps, 60, "60 FPS");
                                ui.selectable_value(&mut self.config.max_fps, 90, "90 FPS");
                                ui.selectable_value(&mut self.config.max_fps, 120, "120 FPS");
                            });

                        egui::ComboBox::from_label("Codec")
                            .selected_text(format!("{:?}", self.config.codec))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.config.codec,
                                    VideoCodec::H264,
                                    "H.264 (Best Compat)",
                                );
                                ui.selectable_value(
                                    &mut self.config.codec,
                                    VideoCodec::H265,
                                    "H.265 / HEVC (Needs FFmpeg)",
                                );
                            });

                        egui::ComboBox::from_label("Decoder")
                            .selected_text(match self.config.decoder {
                                DecoderPreference::AutoHardwareFirst => "Auto (HW + OpenH264)",
                                DecoderPreference::FfmpegHardware => "FFmpeg D3D11VA HW",
                                DecoderPreference::BuiltInOpenH264 => "Built-in OpenH264",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.config.decoder,
                                    DecoderPreference::AutoHardwareFirst,
                                    "Auto (HW + OpenH264)",
                                );
                                ui.selectable_value(
                                    &mut self.config.decoder,
                                    DecoderPreference::FfmpegHardware,
                                    "FFmpeg D3D11VA HW",
                                );
                                ui.selectable_value(
                                    &mut self.config.decoder,
                                    DecoderPreference::BuiltInOpenH264,
                                    "Built-in OpenH264",
                                );
                            });

                        let mut bitrate_mbps = (self.config.bitrate_bps / 1_000_000).max(2);
                        if ui
                            .add(egui::Slider::new(&mut bitrate_mbps, 4..=40).text("Mbps"))
                            .changed()
                        {
                            self.config.bitrate_bps = bitrate_mbps * 1_000_000;
                        }

                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(6.0);

                        if ui.button("⚡ Run 120Hz GPU Pipeline Test").clicked() {
                            self.session.start_demo_stream(self.config.max_fps);
                        }
                    });
                });
        }

        // Bottom status bar (hidden in fullscreen)
        if !self.fullscreen {
            egui::TopBottomPanel::bottom("status_bar")
                .exact_height(28.0)
                .show(ctx, |ui| {
                    ui.horizontal_centered(|ui| {
                        let msg = self
                            .toast_message
                            .as_deref()
                            .unwrap_or(&status.last_message);
                        ui.label(RichText::new(msg).weak().size(12.0));

                        if let SessionState::Streaming {
                            platform: DevicePlatform::Android,
                            mode,
                            ..
                        } = status.state
                        {
                            if mode != ConnectionMode::DemoSynthetic {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("▢ Recents").clicked() {
                                            self.session.send_input(InputEvent::AppSwitch);
                                        }
                                        if ui.small_button("◯ Home").clicked() {
                                            self.session.send_input(InputEvent::Home);
                                        }
                                        if ui.small_button("◁ Back").clicked() {
                                            self.session.send_input(InputEvent::BackOrScreenOn);
                                        }
                                    },
                                );
                            }
                        }
                    });
                });
        }

        // Central native-aspect-ratio video stage
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::from_rgb(9, 12, 18)))
            .show(ctx, |ui| {
                let avail = ui.available_size();
                if let Some(ref tex) = self.video_texture {
                    let tex_size = tex.size_vec2();
                    let scale = (avail.x / tex_size.x).min(avail.y / tex_size.y);
                    let draw_size = Vec2::new(tex_size.x * scale, tex_size.y * scale);
                    let offset = (avail - draw_size) * 0.5;
                    let rect = egui::Rect::from_min_size(ui.min_rect().min + offset, draw_size);

                    let response = ui.allocate_rect(rect, Sense::click_and_drag());
                    ui.painter().image(
                        tex.id(),
                        rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );

                    // Forward mouse touch & scroll interactions to Android scrcpy control channel
                    if let Some(pos) = response.interact_pointer_pos() {
                        let x_norm = ((pos.x - rect.min.x) / rect.width()).clamp(0.0, 1.0);
                        let y_norm = ((pos.y - rect.min.y) / rect.height()).clamp(0.0, 1.0);
                        let is_down = ui.input(|i| i.pointer.primary_down());

                        if is_down && !self.pointer_pressed {
                            self.pointer_pressed = true;
                            self.session.send_input(InputEvent::Touch {
                                action: TouchAction::Down,
                                pointer_id: 1,
                                x_norm,
                                y_norm,
                                button: MouseButton::Primary,
                            });
                        } else if is_down && self.pointer_pressed {
                            self.session.send_input(InputEvent::Touch {
                                action: TouchAction::Move,
                                pointer_id: 1,
                                x_norm,
                                y_norm,
                                button: MouseButton::Primary,
                            });
                        } else if !is_down && self.pointer_pressed {
                            self.pointer_pressed = false;
                            self.session.send_input(InputEvent::Touch {
                                action: TouchAction::Up,
                                pointer_id: 1,
                                x_norm,
                                y_norm,
                                button: MouseButton::Primary,
                            });
                        }
                    }

                    if response.hovered() {
                        let scroll = ui.input(|i| i.smooth_scroll_delta);
                        if scroll.length_sq() > 0.1 {
                            if let Some(hover) = response.hover_pos() {
                                let x_norm =
                                    ((hover.x - rect.min.x) / rect.width()).clamp(0.0, 1.0);
                                let y_norm =
                                    ((hover.y - rect.min.y) / rect.height()).clamp(0.0, 1.0);
                                self.session.send_input(InputEvent::Scroll {
                                    x_norm,
                                    y_norm,
                                    delta_x: (scroll.x / 120.0).clamp(-1.0, 1.0),
                                    delta_y: (scroll.y / 120.0).clamp(-1.0, 1.0),
                                });
                            }
                        }
                    }

                    // Translucent real-time telemetry HUD overlay
                    if self.config.show_hud && telemetry.width > 0 {
                        let hud_text = format!(
                            "{}×{}  •  {:.1} FPS  •  {:.2} ms decode  •  {:.1} Mbps  •  {}  •  drops: {}",
                            telemetry.width,
                            telemetry.height,
                            telemetry.fps,
                            telemetry.avg_decode_ms,
                            telemetry.bitrate_mbps,
                            telemetry.decoder_name,
                            telemetry.dropped_frames
                        );
                        let hud_pos = ui.min_rect().min + Vec2::new(14.0, 12.0);
                        let galley = ui.painter().layout_no_wrap(
                            hud_text,
                            FontId::monospace(12.0),
                            Color32::from_rgb(226, 232, 240),
                        );
                        let bg_rect = egui::Rect::from_min_size(
                            hud_pos - Vec2::new(8.0, 4.0),
                            galley.size() + Vec2::new(16.0, 8.0),
                        );
                        ui.painter().rect(
                            bg_rect,
                            CornerRadius::same(6),
                            Color32::from_rgba_unmultiplied(15, 23, 42, 200),
                            Stroke::new(1.0_f32, Color32::from_rgb(56, 189, 248)),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().galley(hud_pos, galley, Color32::WHITE);
                    }
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(avail.y * 0.32);
                            ui.label(
                                RichText::new("VeloMirror Ready")
                                    .size(26.0)
                                    .strong()
                                    .color(Color32::from_rgb(226, 232, 240)),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(
                                    "Connect an Android phone via USB/Wi-Fi, or start AirPlay Receiver for iOS.\nOr click 'Run 120Hz GPU Pipeline Test' to benchmark native rendering.",
                                )
                                .color(Color32::from_rgb(148, 163, 184))
                                .size(13.5),
                            );
                        });
                    });
                }
            });
    }
}

fn apply_dark_pro_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(13, 17, 23);
    visuals.panel_fill = Color32::from_rgb(22, 27, 34);
    visuals.extreme_bg_color = Color32::from_rgb(9, 12, 18);
    visuals.selection.bg_fill = Color32::from_rgb(14, 116, 144);
    ctx.set_visuals(visuals);
}
