use crate::about::show_about;
use crate::audio_listener::AudioListener;
use crate::launch_at_login;
use crate::mic::MicController;
use crate::settings::Settings;
use crate::ui::UI;
use global_hotkey::GlobalHotKeyEvent;
use log::trace;
use muda::{MenuEvent, MenuId};
use parking_lot::RwLock;
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use tao::event::Event;
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder};
use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};

/// Cursor tracking for the popup placement, only while the popup is on screen.
const POLL_INTERVAL_MILLIS: u64 = 200;

#[derive(Debug)]
pub enum Message {
    HidePopup,
    /// A CoreAudio listener fired: device list, default input, mute or volume.
    AudioChanged,
}

pub type EventLoopMessage = EventLoop<Message>;
pub type EventLoopProxyMessage = tao::event_loop::EventLoopProxy<Message>;

pub fn create() -> EventLoopMessage {
    EventLoopBuilder::<Message>::with_user_event().build()
}

pub struct EventIds {
    pub button_toggle_mute: MenuId,
    pub button_launch_at_login: MenuId,
    pub button_show_in_dock: MenuId,
    pub button_show_popup: MenuId,
    pub button_about: MenuId,
    pub button_quit: MenuId,
    pub shortcut_mic: Arc<AtomicU32>,
}

fn update_mic(
    ui: Arc<RwLock<UI>>,
    controller: Arc<RwLock<MicController>>,
    proxy: EventLoopProxyMessage,
    toggle: bool,
) {
    let mut controller = controller.write();
    if toggle || controller.should_enforce_mute() {
        let state = if toggle { None } else { Some(true) };
        if !toggle && !controller.needs_enforcement() {
            return;
        }
        if let Err(err) = controller.toggle(state) {
            log::error!("Failed to update microphone mute state: {}", err);
        }
        let device_name = controller.active_device_name();
        let mut ui = ui.write();
        ui.update_mic(controller.muted, device_name.as_deref())
            .unwrap();
    }
    if toggle && !controller.muted {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(1));
            proxy.send_event(Message::HidePopup).ok();
        });
    }
}

pub fn restore_microphone_on_exit(controller: &Arc<RwLock<MicController>>) {
    if let Err(err) = controller.write().restore_on_exit() {
        log::error!("Failed to restore microphone state on exit: {}", err);
    }
}

pub fn start(
    mut event_loop: EventLoop<Message>,
    event_ids: EventIds,
    ui: Arc<RwLock<UI>>,
    controller: Arc<RwLock<MicController>>,
    settings: Arc<RwLock<Settings>>,
) {
    let EventIds {
        button_toggle_mute,
        button_launch_at_login,
        button_show_in_dock,
        button_show_popup,
        button_about,
        button_quit,
        shortcut_mic,
    } = event_ids;

    let poll_interval = Duration::from_millis(POLL_INTERVAL_MILLIS);
    // Start in the past so the first iteration triggers the poll immediately.
    let mut last_poll = Instant::now() - poll_interval;

    // Poll the settings file for changes every 2 seconds so edits to
    // settings.json take effect without restarting the app.
    let settings_poll_interval = Duration::from_secs(2);
    let mut last_settings_check = Instant::now();
    let mut last_settings_mtime = Settings::mtime();

    let proxy_audio = parking_lot::Mutex::new(event_loop.create_proxy());
    let mut audio_listener = AudioListener::start(move || {
        proxy_audio.lock().send_event(Message::AudioChanged).ok();
    });
    audio_listener.sync_devices(&controller.read().input_device_ids());

    trace!("Starting event loop");
    let proxy = event_loop.create_proxy();
    // Set activation policy based on persisted show_in_dock before the loop starts.
    let initial_show_in_dock = settings.read().show_in_dock;
    event_loop.set_activation_policy(if initial_show_in_dock {
        ActivationPolicy::Regular
    } else {
        ActivationPolicy::Accessory
    });
    event_loop.run(move |event, _, control_flow| {
        let mut exit_requested = false;

        match event {
            Event::UserEvent(Message::HidePopup) => {
                let mic_controller = controller.read();
                if !mic_controller.muted {
                    let mut ui = ui.write();
                    ui.hide_popup().unwrap();
                }
            }
            Event::UserEvent(Message::AudioChanged) => {
                audio_listener.sync_devices(&controller.read().input_device_ids());
                update_mic(ui.clone(), controller.clone(), proxy.clone(), false);
            }
            _ => {}
        }

        if let Ok(event) = MenuEvent::receiver().try_recv() {
            trace!("Tray menu event: {:?}", event);
            if event.id == button_quit {
                trace!("Exit tray menu item selected");
                exit_requested = true;
            } else if event.id == button_toggle_mute {
                trace!("Toggle mic tray menu item selected");
                update_mic(ui.clone(), controller.clone(), proxy.clone(), true);
            } else if event.id == button_launch_at_login {
                trace!("Launch at login toggled");
                let mut s = settings.write();
                s.launch_at_login = !s.launch_at_login;
                let enabled = s.launch_at_login;
                if let Err(e) = s.save() {
                    log::error!("Failed to save settings: {}", e);
                }
                drop(s);
                if let Err(e) = launch_at_login::set(enabled) {
                    log::error!("Launch at login error: {}", e);
                }
            } else if event.id == button_show_in_dock {
                trace!("Show in dock toggled");
                let mut s = settings.write();
                s.show_in_dock = !s.show_in_dock;
                let visible = s.show_in_dock;
                if let Err(e) = s.save() {
                    log::error!("Failed to save settings: {}", e);
                }
                drop(s);
                launch_at_login::set_dock_visible(visible);
            } else if event.id == button_show_popup {
                trace!("Show popup toggled");
                let mut s = settings.write();
                s.show_popup = !s.show_popup;
                let visible = s.show_popup;
                if let Err(e) = s.save() {
                    log::error!("Failed to save settings: {}", e);
                }
                drop(s);
                if let Err(e) = ui.write().set_popup_enabled(visible) {
                    log::error!("Failed to apply popup setting: {}", e);
                }
            } else if event.id == button_about {
                trace!("About tray menu item selected");
                let mut s = settings.write();
                match show_about(&mut s) {
                    Ok(true) => {
                        // Reset to Default clicked — apply all settings immediately
                        let mut ui = ui.write();
                        if let Err(e) = ui.apply_settings(&s) {
                            log::error!("Failed to apply settings: {}", e);
                        } else {
                            shortcut_mic.store(ui.mic_shortcut_id(), Ordering::Relaxed);
                        }
                    }
                    Ok(false) => {}
                    Err(e) => log::error!("Preferences error: {}", e),
                }
            }
        }

        if let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
            // Only act on key-down; global-hotkey fires both Pressed and Released
            if event.state() == global_hotkey::HotKeyState::Pressed {
                let id = event.id();
                if shortcut_mic.load(Ordering::Relaxed) == id {
                    trace!("Toggle mic shortcut activated");
                    update_mic(ui.clone(), controller.clone(), proxy.clone(), true);
                }
            }
        }

        // Reload settings if the file has been modified since we last checked.
        if last_settings_check.elapsed() >= settings_poll_interval {
            last_settings_check = Instant::now();
            let current_mtime = Settings::mtime();
            if current_mtime != last_settings_mtime {
                last_settings_mtime = current_mtime;
                trace!("settings.json changed on disk — reloading");
                let new_settings = Settings::load();
                let mut s = settings.write();
                *s = new_settings.clone();
                drop(s);
                let mut ui_w = ui.write();
                if let Err(e) = ui_w.apply_settings(&new_settings) {
                    log::error!("Failed to apply reloaded settings: {}", e);
                } else {
                    shortcut_mic.store(ui_w.mic_shortcut_id(), Ordering::Relaxed);
                    trace!("Settings reloaded from settings.json");
                }
            }
        }

        // Mic state comes from the CoreAudio listeners. The only timer left is
        // the popup placement, and only while the popup can be on screen.
        let track_cursor = settings.read().show_popup && controller.read().muted;
        if track_cursor && last_poll.elapsed() >= poll_interval {
            last_poll = Instant::now();
            let mut ui_w = ui.write();
            ui_w.detect().unwrap();
        }

        if exit_requested {
            restore_microphone_on_exit(&controller);
            *control_flow = ControlFlow::Exit;
        } else {
            // Sleep until the next scheduled check rather than spinning.
            let next_settings = last_settings_check + settings_poll_interval;
            let next = if track_cursor {
                (last_poll + poll_interval).min(next_settings)
            } else {
                next_settings
            };
            *control_flow = ControlFlow::WaitUntil(next);
        }
    });
}
