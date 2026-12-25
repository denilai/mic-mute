//! CoreAudio property listeners: wake the event loop when an input device's
//! mute or volume changes, a device appears or disappears, or the default
//! input changes, instead of polling every 200 ms.

use log::trace;
use objc2_core_audio::{
    kAudioDevicePropertyMute, kAudioDevicePropertyScopeInput, kAudioDevicePropertyVolumeScalar,
    kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyDevices,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal, AudioDeviceID,
    AudioObjectAddPropertyListener, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectPropertySelector, AudioObjectRemovePropertyListener,
};
use std::collections::HashSet;
use std::ffi::c_void;
use std::ptr::{null_mut, NonNull};
use std::sync::OnceLock;

const SYSTEM_OBJECT_ID: AudioObjectID = 1;
/// kAudioHardwareServiceDeviceProperty_VirtualMainVolume ('vmvc')
const VIRTUAL_MAIN_VOLUME: AudioObjectPropertySelector = 0x766d7663;

type Notify = Box<dyn Fn() + Send + Sync>;
static NOTIFY: OnceLock<Notify> = OnceLock::new();

unsafe extern "C-unwind" fn on_change(
    _object: AudioObjectID,
    _count: u32,
    _addresses: NonNull<AudioObjectPropertyAddress>,
    _client: *mut c_void,
) -> i32 {
    if let Some(notify) = NOTIFY.get() {
        notify();
    }
    0
}

fn address(selector: AudioObjectPropertySelector, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn system_addresses() -> [AudioObjectPropertyAddress; 2] {
    [
        address(
            kAudioHardwarePropertyDevices,
            kAudioObjectPropertyScopeGlobal,
        ),
        address(
            kAudioHardwarePropertyDefaultInputDevice,
            kAudioObjectPropertyScopeGlobal,
        ),
    ]
}

fn device_addresses() -> [AudioObjectPropertyAddress; 3] {
    [
        address(kAudioDevicePropertyMute, kAudioDevicePropertyScopeInput),
        address(
            kAudioDevicePropertyVolumeScalar,
            kAudioDevicePropertyScopeInput,
        ),
        address(VIRTUAL_MAIN_VOLUME, kAudioDevicePropertyScopeInput),
    ]
}

/// Devices to subscribe to and to unsubscribe from, both sorted.
pub fn listener_changes(
    current: &HashSet<AudioDeviceID>,
    wanted: &[AudioDeviceID],
) -> (Vec<AudioDeviceID>, Vec<AudioDeviceID>) {
    let wanted: HashSet<AudioDeviceID> = wanted.iter().copied().collect();
    let mut add: Vec<_> = wanted.difference(current).copied().collect();
    let mut remove: Vec<_> = current.difference(&wanted).copied().collect();
    add.sort_unstable();
    remove.sort_unstable();
    (add, remove)
}

fn add(object: AudioObjectID, addr: &AudioObjectPropertyAddress) {
    let status = unsafe {
        AudioObjectAddPropertyListener(object, NonNull::from(addr), Some(on_change), null_mut())
    };
    if status != 0 {
        // A device without this property (e.g. no mute control) is expected.
        trace!(
            "No listener for {:#x} on audio object {}: status {}",
            addr.mSelector,
            object,
            status
        );
    }
}

fn remove(object: AudioObjectID, addr: &AudioObjectPropertyAddress) {
    unsafe {
        AudioObjectRemovePropertyListener(object, NonNull::from(addr), Some(on_change), null_mut());
    }
}

pub struct AudioListener {
    devices: HashSet<AudioDeviceID>,
}

impl AudioListener {
    /// Subscribes to device-list and default-input changes. `notify` runs on a
    /// CoreAudio thread: it must only hand the event over (e.g. to the event loop).
    pub fn start(notify: impl Fn() + Send + Sync + 'static) -> Self {
        if NOTIFY.set(Box::new(notify)).is_err() {
            log::error!("Audio listener already started");
        }
        for addr in &system_addresses() {
            add(SYSTEM_OBJECT_ID, addr);
        }
        Self {
            devices: HashSet::new(),
        }
    }

    /// Follows the current set of input devices: subscribes to new ones and
    /// drops the ones that are gone.
    pub fn sync_devices(&mut self, wanted: &[AudioDeviceID]) {
        let (to_add, to_remove) = listener_changes(&self.devices, wanted);
        for id in &to_remove {
            for addr in &device_addresses() {
                remove(*id, addr);
            }
            self.devices.remove(id);
        }
        for id in &to_add {
            for addr in &device_addresses() {
                add(*id, addr);
            }
            self.devices.insert(*id);
        }
        if !to_add.is_empty() || !to_remove.is_empty() {
            trace!("Audio listeners: +{:?} -{:?}", to_add, to_remove);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_changes_adds_new_and_removes_gone_devices() {
        let current: HashSet<_> = [1, 2, 3].into_iter().collect();
        let (add, remove) = listener_changes(&current, &[3, 4, 2, 5]);
        assert_eq!(add, vec![4, 5]);
        assert_eq!(remove, vec![1]);
    }

    #[test]
    fn listener_changes_is_empty_when_devices_are_unchanged() {
        let current: HashSet<_> = [7, 8].into_iter().collect();
        let (add, remove) = listener_changes(&current, &[8, 7]);
        assert!(add.is_empty());
        assert!(remove.is_empty());
    }

    #[test]
    fn device_listeners_cover_mute_and_both_volume_properties() {
        let selectors: Vec<_> = device_addresses().iter().map(|a| a.mSelector).collect();
        assert_eq!(
            selectors,
            vec![
                kAudioDevicePropertyMute,
                kAudioDevicePropertyVolumeScalar,
                VIRTUAL_MAIN_VOLUME
            ]
        );
        assert!(device_addresses()
            .iter()
            .all(|a| a.mScope == kAudioDevicePropertyScopeInput));
    }
}
