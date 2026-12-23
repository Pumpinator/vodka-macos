// SPDX-License-Identifier: GPL-3.0-or-later
//! Silences this process alone (its default Windows audio session), so an
//! unattended run makes no sound and the machine's own volume stays as it is.
//! The title still mixes and submits every buffer. Only for a recorded run
//! (`RUSH_HOUR_OUT`), and `RUSH_HOUR_SOUND=1` keeps the sound there too.
use std::ffi::c_void;
use std::ptr::{null, null_mut};

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);
const ENUMERATOR: Guid = Guid(0xBCDE_0395, 0xE52F, 0x467C, [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E]);
const I_ENUMERATOR: Guid = Guid(0xA956_64D2, 0x9614, 0x4F35, [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6]);
const I_SESSIONS: Guid = Guid(0xBFA9_71F1, 0x4D5E, 0x40BB, [0x93, 0x5E, 0x96, 0x70, 0x39, 0xBF, 0xBE, 0xE4]);

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *const c_void, mode: u32) -> i32;
    fn CoCreateInstance(class: *const Guid, outer: *mut c_void, context: u32, iid: *const Guid, out: *mut *mut c_void) -> i32;
}

/// Entry `index` of a COM object's vtable.
unsafe fn method(object: *mut c_void, index: usize) -> usize {
    // SAFETY: the caller's live COM object.
    unsafe { *(*object.cast::<*const usize>()).add(index) }
}

fn silence() -> Result<(), i32> {
    let ok = |hr: i32| if hr < 0 { Err(hr) } else { Ok(()) };
    let (mut devices, mut device, mut sessions, mut volume) = (null_mut(), null_mut(), null_mut(), null_mut());
    // SAFETY: documented COM calls on this thread, each object checked before
    // its use. The four interfaces are kept until the process ends.
    unsafe {
        ok(CoInitializeEx(null(), 0))?;
        ok(CoCreateInstance(&ENUMERATOR, null_mut(), 23, &I_ENUMERATOR, &mut devices))?;
        type Endpoint = unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32;
        ok(std::mem::transmute::<usize, Endpoint>(method(devices, 4))(devices, 0, 0, &mut device))?;
        type Activate = unsafe extern "system" fn(*mut c_void, *const Guid, u32, *mut c_void, *mut *mut c_void) -> i32;
        ok(std::mem::transmute::<usize, Activate>(method(device, 3))(device, &I_SESSIONS, 23, null_mut(), &mut sessions))?;
        type Volume = unsafe extern "system" fn(*mut c_void, *const Guid, u32, *mut *mut c_void) -> i32;
        ok(std::mem::transmute::<usize, Volume>(method(sessions, 4))(sessions, null(), 0, &mut volume))?;
        type Mute = unsafe extern "system" fn(*mut c_void, i32, *const Guid) -> i32;
        ok(std::mem::transmute::<usize, Mute>(method(volume, 5))(volume, 1, null()))
    }
}

pub fn start() {
    if std::env::var_os("RUSH_HOUR_OUT").is_none() || std::env::var("RUSH_HOUR_SOUND").as_deref() == Ok("1") {
        return;
    }
    let _ = std::thread::Builder::new().name("rush-mute".into()).spawn(|| match silence() {
        Ok(()) => tracing::info!("Rush Hour: this process is muted"),
        Err(hr) => tracing::warn!("Rush Hour: could not mute this process: {hr:#x}"),
    });
}
