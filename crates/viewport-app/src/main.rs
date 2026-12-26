mod controller;

use controller::AppController;
use slint::{
    CloseRequestResponse, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, VecModel,
};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use tracing_subscriber::EnvFilter;
use viewport_core::{Backend, Command, Event, StreamKind, StreamState, ThemeMode};
use viewport_gst::GstBackend;

slint::include_modules!();

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let backend: Arc<dyn Backend> = Arc::new(GstBackend::new()?);
    let events_rx = backend.events();
    let ctrl = Arc::new(Mutex::new(AppController::new(Arc::clone(&backend))));

    let ui = AppWindow::new()?;
    let video_win = VideoWindow::new()?;

    // VideoWindow fullscreen & close behavior
    {
        let vw = video_win.as_weak();
        video_win.on_toggle_fullscreen(move || {
            if let Some(w) = vw.upgrade() {
                let next = !w.get_is_fullscreen();
                w.set_is_fullscreen(next);
                w.window().set_fullscreen(next);
            }
        });
    }
    {
        let vw = video_win.as_weak();
        video_win.on_exit_fullscreen(move || {
            if let Some(w) = vw.upgrade() {
                w.set_is_fullscreen(false);
                w.window().set_fullscreen(false);
            }
        });
    }
    {
        let backend = Arc::clone(&backend);
        let vw = video_win.as_weak();
        video_win.window().on_close_requested(move || {
            if let Some(w) = vw.upgrade() {
                w.set_is_fullscreen(false);
                w.window().set_fullscreen(false);
                let _ = w.hide();
            }
            let _ = backend.send(Command::Stop);
            CloseRequestResponse::KeepWindowShown
        });
    }

    // Apply initial config to UI
    {
        let c = ctrl.lock().expect("controller lock");
        ui.invoke_apply_theme(c.config.theme == ThemeMode::Dark);
        ui.set_volume((c.config.volume * 100.0) as f32);
        ui.set_muted(c.config.muted);
        ui.set_auto_start(c.config.auto_start);
        sync_lists_to_ui(&ui, &c);
        sync_state_to_ui(&ui, &c.video_state, c.config.theme == ThemeMode::Dark);
    }

    // Wire UI callbacks
    {
        let ctrl = Arc::clone(&ctrl);
        ui.on_toggle_stream(move || {
            if let Ok(c) = ctrl.lock() {
                c.toggle_stream();
            }
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let weak = ui.as_weak();
        ui.on_video_changed(move |idx| {
            if let Ok(mut c) = ctrl.lock() {
                c.selected_video = idx.max(0) as usize;
                c.rebuild_format_options();
                c.sync_selected_to_config();
                if let Some(ui) = weak.upgrade() {
                    ui.set_format_options(to_model(c.format_labels()));
                    ui.set_selected_format(c.selected_format as i32);
                }
                c.restart_if_active();
            }
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        ui.on_audio_changed(move |idx| {
            if let Ok(mut c) = ctrl.lock() {
                c.selected_audio = idx.max(0) as usize;
                c.sync_selected_to_config();
                c.restart_if_active();
            }
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        ui.on_format_changed(move |idx| {
            if let Ok(mut c) = ctrl.lock() {
                c.selected_format = idx.max(0) as usize;
                c.sync_selected_to_config();
                c.restart_if_active();
            }
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        ui.on_volume_changed(move |v| {
            if let Ok(mut c) = ctrl.lock() {
                c.set_volume_percent(f64::from(v));
            }
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let weak = ui.as_weak();
        ui.on_mute_toggled(move || {
            if let Ok(mut c) = ctrl.lock() {
                let muted = c.toggle_mute();
                if let Some(ui) = weak.upgrade() {
                    ui.set_muted(muted);
                }
            }
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let weak = ui.as_weak();
        ui.on_theme_toggled(move || {
            if let Ok(mut c) = ctrl.lock() {
                let dark = c.toggle_theme() == ThemeMode::Dark;
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_apply_theme(dark);
                    sync_state_to_ui(&ui, &c.video_state, dark);
                }
            }
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        ui.on_auto_start_toggled(move |enabled| {
            if let Ok(mut c) = ctrl.lock() {
                c.set_auto_start(enabled);
            }
        });
    }

    {
        let backend = Arc::clone(&backend);
        ui.on_refresh_devices(move || {
            let _ = backend.send(Command::RefreshDevices);
        });
    }

    {
        let backend = Arc::clone(&backend);
        ui.on_learn_no_signal(move || {
            let _ = backend.send(Command::LearnNoSignalFingerprint);
        });
    }

    // Event pump thread: backend -> Slint UI event loop
    {
        let ctrl = Arc::clone(&ctrl);
        let backend = Arc::clone(&backend);
        let weak = ui.as_weak();
        let vweak = video_win.as_weak();
        thread::Builder::new()
            .name("viewport-ui-pump".into())
            .spawn(move || {
                while let Ok(event) = events_rx.recv() {
                    let ctrl = Arc::clone(&ctrl);
                    let backend = Arc::clone(&backend);
                    let weak = weak.clone();
                    let vweak = vweak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = weak.upgrade() else {
                            return;
                        };
                        let Ok(mut c) = ctrl.lock() else {
                            return;
                        };
                        let dark = c.config.theme == ThemeMode::Dark;
                        match event {
                            Event::DevicesChanged { video, audio } => {
                                c.update_devices(video, audio);
                                sync_lists_to_ui(&ui, &c);
                                c.maybe_auto_start();
                            }
                            Event::StateChanged { stream, state } => {
                                if stream == StreamKind::Video {
                                    c.video_state = state.clone();
                                    sync_state_to_ui(&ui, &state, dark);
                                    if let Some(vw) = vweak.upgrade() {
                                        let ch = c
                                            .video_devices
                                            .get(c.selected_video)
                                            .map(|d| format!("CH1 · {}", d.path))
                                            .unwrap_or_else(|| "CH1".to_string());
                                        sync_video_window(&vw, &state, &ch);
                                    }
                                }
                            }
                            Event::FrameReady => {
                                if let Some(frame) = backend.take_latest_frame() {
                                    if let Some(vw) = vweak.upgrade() {
                                        let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                                            &frame.rgb,
                                            frame.width,
                                            frame.height,
                                        );
                                        vw.set_frame(Image::from_rgb8(buf));
                                        vw.set_has_frame(true);
                                    }
                                }
                            }
                            Event::Stats(stats) => {
                                if c.video_state == StreamState::Playing {
                                    ui.set_fps_text(format!("{:.1}", stats.fps).into());
                                    ui.set_res_text(short_res(stats.width, stats.height).into());
                                    ui.set_status_message(
                                        format!(
                                            "{}×{} · {} · {:.0} fps",
                                            stats.width,
                                            stats.height,
                                            stats.format_label,
                                            stats.fps
                                        )
                                        .into(),
                                    );
                                }
                                ui.set_audio_level(stats.audio_level as f32);
                            }
                            Event::FingerprintLearned(fp) => {
                                c.record_learned_fingerprint(fp);
                                ui.set_status_message(
                                    format!("已记住当前无信号花屏指纹 ({fp:016x})").into(),
                                );
                            }
                            Event::Error(msg) => {
                                ui.set_status_message(msg.into());
                            }
                        }
                    });
                }
            })?;
    }

    // Close VideoWindow cleanly when main control panel exits
    {
        let vw = video_win.as_weak();
        let backend = Arc::clone(&backend);
        ui.window().on_close_requested(move || {
            let _ = backend.send(Command::Stop);
            if let Some(w) = vw.upgrade() {
                let _ = w.hide();
            }
            CloseRequestResponse::HideWindow
        });
    }

    ui.run()?;
    let _ = backend.send(Command::Stop);
    Ok(())
}

fn to_model(items: Vec<String>) -> ModelRc<SharedString> {
    let vec: Vec<SharedString> = items.into_iter().map(SharedString::from).collect();
    ModelRc::from(Rc::new(VecModel::from(vec)))
}

fn sync_lists_to_ui(ui: &AppWindow, c: &AppController) {
    ui.set_video_devices(to_model(c.video_labels()));
    ui.set_selected_video(c.selected_video as i32);
    ui.set_audio_devices(to_model(c.audio_labels()));
    ui.set_selected_audio(c.selected_audio as i32);
    ui.set_format_options(to_model(c.format_labels()));
    ui.set_selected_format(c.selected_format as i32);
}

fn sync_state_to_ui(ui: &AppWindow, state: &StreamState, dark: bool) {
    ui.set_is_running(state.is_active());
    ui.set_is_starting(matches!(state, StreamState::Starting));

    let label = if dark {
        state.short_code()
    } else {
        state.zh_label()
    };
    ui.set_state_text(label.into());

    let tone = match state {
        StreamState::Playing => 1,
        StreamState::NoSignal | StreamState::Reconnecting { .. } => 2,
        StreamState::Error(_) => 3,
        StreamState::Idle | StreamState::Starting => 0,
    };
    ui.set_state_tone(tone);

    if *state != StreamState::Playing {
        ui.set_fps_text("--".into());
        ui.set_res_text("--".into());
        ui.set_audio_level(0.0);
    }

    let status_msg = match state {
        StreamState::Idle => "等待开始".to_string(),
        StreamState::Starting => "正在打开设备…".to_string(),
        StreamState::Playing => "采集预览中".to_string(),
        StreamState::NoSignal => "未检测到输入信号，窗口保持打开".to_string(),
        StreamState::Reconnecting {
            attempt,
            next_retry_ms,
        } => format!(
            "设备重连中（第 {attempt} 次，{:.1}s 后重试）",
            *next_retry_ms as f64 / 1000.0
        ),
        StreamState::Error(msg) => msg.clone(),
    };
    ui.set_status_message(status_msg.into());
}

fn sync_video_window(vw: &VideoWindow, state: &StreamState, channel: &str) {
    vw.set_channel_label(channel.into());
    match state {
        StreamState::Idle => {
            vw.set_has_frame(false);
            vw.set_no_signal(false);
            vw.set_is_fullscreen(false);
            vw.window().set_fullscreen(false);
            let _ = vw.hide();
        }
        StreamState::Starting => {
            vw.set_has_frame(false);
            vw.set_no_signal(true);
            vw.set_status_tag("OPENING".into());
            vw.set_overlay_title("启动中".into());
            vw.set_overlay_sub("OPENING DEVICE...".into());
            let _ = vw.show();
        }
        StreamState::Playing => {
            vw.set_no_signal(false);
            vw.set_status_tag("LIVE".into());
            let _ = vw.show();
        }
        StreamState::NoSignal => {
            vw.set_no_signal(true);
            vw.set_status_tag("NO SIGNAL".into());
            vw.set_overlay_title("无信号".into());
            vw.set_overlay_sub("WAITING FOR INPUT...".into());
            let _ = vw.show();
        }
        StreamState::Reconnecting { attempt, .. } => {
            vw.set_no_signal(true);
            vw.set_status_tag("RECONNECTING".into());
            vw.set_overlay_title("重连中".into());
            vw.set_overlay_sub(format!("RETRY ATTEMPT #{attempt}...").into());
            let _ = vw.show();
        }
        StreamState::Error(msg) => {
            vw.set_no_signal(true);
            vw.set_status_tag("ERROR".into());
            vw.set_overlay_title("设备错误".into());
            vw.set_overlay_sub(msg.clone().into());
            let _ = vw.show();
        }
    }
}

fn short_res(width: u32, height: u32) -> String {
    match (width, height) {
        (3840, 2160) => "4K".to_string(),
        (2560, 1440) => "1440p".to_string(),
        (1920, 1080) => "1080p".to_string(),
        (1280, 720) => "720p".to_string(),
        (w, h) => format!("{w}x{h}"),
    }
}
