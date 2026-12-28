// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native host adapter based on the ShinkiEMU SDK example.
#![deny(unsafe_op_in_unsafe_fn)]

mod effects;
mod game;
mod gpu;
mod session;
mod surfaces;

mod font;
mod handheld;
mod history;
mod map;
mod matte;
mod message;
mod tracks;
mod vfs;

use session::{Command, Session};
use shinki_emu_abi as abi;
use shinki_emu_sdk::native::NativeFailure as Failure;
use std::{
    cell::RefCell,
    ffi::c_void,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    ptr,
};

// All pointers reference immutable tables resident for the module lifetime.
struct Resident<T>(T);
unsafe impl Sync for Resident<[abi::ImplementationV1; 2]> {}
unsafe impl Sync for Resident<abi::MultiCoreV1> {}
static DIRECTORY: Resident<abi::MultiCoreV1> = Resident(abi::MultiCoreV1 {
    header: abi::MultiCoreV1::HEADER,
    package_id: abi::Bytes::from_static(b"shinki.emu.kid-engine"),
    entries: ENTRIES.0.as_ptr(),
    count: ENTRIES.0.len(),
    #[cfg(not(target_os = "emscripten"))]
    select_game: None,
    #[cfg(target_os = "emscripten")]
    select_game: Some(select_web_game),
});
#[cfg(target_os = "emscripten")]
unsafe extern "C" fn select_web_game(
    path: abi::Bytes,
    output: *mut *const abi::CoreApi,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        if output.is_null() || !output.is_aligned() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        unsafe { output.write(ptr::null()) };
        let root = Path::new(unsafe { path.text(PATH_LIMIT) }.map_err(invalid)?);
        let psp = ["", "USRDIR", "PSP_GAME/USRDIR"].iter().any(|dir| {
            let base = root.join(dir);
            base.join("file.dir").is_file() && base.join("mac.afs").is_file()
        });
        // The selected implementation still validates the archive and game on open.
        unsafe { output.write(if psp { &BIP_API } else { &API }) };
        Ok(())
    })
}
static ENTRIES: Resident<[abi::ImplementationV1; 2]> = Resident([
    abi::ImplementationV1 {
        plugin_id: abi::Bytes::from_static(b"shinki.emu.kid-sc3"),
        family_id: abi::Bytes::from_static(b"kid-sc3"),
        api: &API,
    },
    abi::ImplementationV1 {
        plugin_id: abi::Bytes::from_static(b"shinki.emu.kid-bip"),
        family_id: abi::Bytes::from_static(b"kid-bip"),
        api: &BIP_API,
    },
]);
const FORMATS: &[abi::Bytes; 2] = &[
    abi::Bytes::from_static(b"kid-sc3.lnk"),
    abi::Bytes::from_static(b"kid-bip.bip"),
];
const PATH_LIMIT: usize = 32_768;
const INPUT_LIMIT: usize = 256;

static API: abi::CoreApi = api::<false>();
static BIP_API: abi::CoreApi = api::<true>();
const fn api<const BIP: bool>() -> abi::CoreApi {
    abi::CoreApi {
        header: abi::Header::of::<abi::CoreApi>(),
        layout: abi::CORE_LAYOUT,
        describe: Some(describe::<BIP>),
        open: Some(open::<BIP>),
        input: Some(input),
        state: Some(state),
        cancel: Some(cancel),
        close: Some(close),
        extension: Some(extension::<BIP>),
    }
}

/// Query entry for a statically linked host.
///
/// # Safety
/// A non-null `output` must be writable for one table pointer.
pub unsafe extern "C" fn kid_query(version: u32, output: *mut *const abi::CoreApi) -> abi::Status {
    if output.is_null() {
        return abi::INVALID_ARGUMENT;
    }
    unsafe { output.write(ptr::null()) };
    if version != abi::ABI_VERSION {
        return abi::UNSUPPORTED;
    }
    unsafe { output.write(&API) };
    abi::OK
}

/// Query entry for a dynamically loaded core package.
///
/// # Safety
/// A non-null `output` must be writable for one table pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn shinki_emu_query(
    version: u32,
    output: *mut *const abi::CoreApi,
) -> abi::Status {
    unsafe { kid_query(version, output) }
}

fn invalid(status: abi::Status) -> Failure {
    Failure::new(status, "KID_REQUEST", "invalid KID ABI request")
}

fn boundary(error: *mut abi::Error, run: impl FnOnce() -> Result<(), Failure>) -> abi::Status {
    let result = catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|_| {
        Err(Failure::new(
            abi::PANICKED,
            "KID_PANICKED",
            "KID callback panicked",
        ))
    });
    let (status, diagnostic) = match result {
        Ok(()) => (abi::OK, abi::Error::default()),
        Err(cause) if cause.status == abi::NO_MATCH => (abi::NO_MATCH, abi::Error::default()),
        Err(cause) => (cause.status, cause.diagnostic()),
    };
    if !error.is_null() {
        unsafe { error.write(diagnostic) };
    }
    status
}

unsafe extern "C" fn initialize(
    diagnostics: *const abi::Diagnostics,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let sink = unsafe { diagnostics.as_ref() }.ok_or_else(|| invalid(abi::INVALID_ARGUMENT))?;
        if !sink.header.accepts::<abi::Diagnostics>() || sink.emit.is_none() || sink.flush.is_none()
        {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        // KID emits no logs; errors are returned directly to the caller.
        Ok(())
    })
}

#[cfg(not(target_arch = "wasm32"))]
const RENDER: abi::RenderExtentSupport = abi::RenderExtentSupport {
    min: abi::Extent {
        width: 320,
        height: 180,
    },
    max: abi::Extent {
        width: 4096,
        height: 4096,
    },
    default: abi::Extent {
        width: 0,
        height: 0,
    },
    flags: abi::RENDER_PRESERVE_ASPECT,
    reserved: 0,
};

unsafe extern "C" fn describe<const BIP: bool>(
    output: *mut abi::Descriptor,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        if output.is_null() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        unsafe {
            let entry = ENTRIES.0[BIP as usize];
            let name = abi::Bytes::from_static(if BIP { b"KID BIP" } else { b"KID SC3" });
            output.write(abi::Descriptor {
                header: abi::Header::of::<abi::Descriptor>(),
                family_id: entry.family_id,
                plugin_id: entry.plugin_id,
                version: abi::Bytes::from_static(env!("CARGO_PKG_VERSION").as_bytes()),
                #[cfg(target_arch = "wasm32")]
                behavior: Some(abi::behaviors!(abi::CAP_CPU_SURFACE => 1)),
                #[cfg(not(target_arch = "wasm32"))]
                behavior: Some(abi::behaviors!(
                    abi::CAP_CPU_SURFACE => 1,
                    abi::CAP_RENDER_EXTENT => 1,
                    abi::GPU_SCENE_SERVICE => 1,
                    abi::ASSET_UPSCALE_SERVICE => 1,
                )),
                formats: &FORMATS[BIP as usize],
                format_count: 1,
                configuration: ptr::null(),
                configuration_count: 0,
                display_name: name,
                family_name: name,
                #[cfg(target_arch = "wasm32")]
                render: abi::RenderExtentSupport::default(),
                #[cfg(not(target_arch = "wasm32"))]
                render: RENDER,
            });
        }
        Ok(())
    })
}

fn load_game<const BIP: bool>(path: &Path) -> Result<Game, Failure> {
    if path.as_os_str().is_empty() {
        return Err(invalid(abi::INVALID_ARGUMENT));
    }
    let loaded = if BIP {
        handheld::Player::load(path).map(|v| v.map(|g| Game::Handheld(Box::new(g))))
    } else {
        game::Game::load(path).map(|v| v.map(|g| Game::Pc(Box::new(g))))
    };
    match loaded {
        Ok(Some(game)) => Ok(game),
        Ok(None) => Err(Failure::new(abi::NO_MATCH, "", "")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err(Failure::new(abi::NO_MATCH, "", ""))
        }
        Err(_) => Err(Failure::new(
            abi::CORE_ERROR,
            "KID_RESOURCE_IO",
            "could not read KID resource",
        )),
    }
}

thread_local! {
    static GAME_ID: RefCell<String> = const { RefCell::new(String::new()) };
}

unsafe extern "C" fn probe<const BIP: bool>(
    path: abi::Bytes,
    output: *mut abi::ProbeResult,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        if output.is_null() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        let path = Path::new(unsafe { path.text(PATH_LIMIT) }.map_err(invalid)?);
        let game = load_game::<BIP>(path)?;
        // The host copies this borrowed ID before calling the module again.
        let game_id = GAME_ID.with(|storage| {
            let mut id = storage.borrow_mut();
            *id = game.game_id(path);
            abi::Bytes::new(id.as_bytes())
        });
        unsafe {
            output.write(abi::ProbeResult {
                game_id,
                format: FORMATS[BIP as usize],
                confidence_permyriad: 10_000,
                reserved: 0,
            });
        }
        Ok(())
    })
}

unsafe extern "C" fn open<const BIP: bool>(
    request: *const abi::OpenRequest,
    output: *mut abi::OpenResult,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        if output.is_null() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        // Leave no owned handle on any failed open, even without a successful result.
        unsafe { (&raw mut (*output).session).write(ptr::null_mut()) };
        let request = unsafe { request.as_ref() }.ok_or_else(|| invalid(abi::INVALID_ARGUMENT))?;
        if !request.header.accepts::<abi::OpenRequest>()
            || !request.host.header.accepts::<abi::HostServices>()
            || request.host.cancellation.is_cancelled.is_none()
            || request.session_epoch == 0
            || request.configuration_count != 0
            || (cfg!(target_arch = "wasm32") && request.render_extent != abi::Extent::default())
        {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        let path = Path::new(unsafe { request.game_path.text(PATH_LIMIT) }.map_err(invalid)?);
        #[cfg(not(target_arch = "wasm32"))]
        let presentation = {
            RENDER
                .validate_request(true, request.render_extent)
                .map_err(invalid)?;
            let host = unsafe { gpu::Host::from_request(request) }.map_err(invalid)?;
            (host, request.render_extent)
        };
        let mut services = Session::services(request.session_epoch, request.host.cancellation);
        session::check_cancelled(&services)?;
        let mut game = load_game::<BIP>(path).map_err(|error| {
            if BIP && error.status == abi::NO_MATCH && [path.to_owned(), path.join("File")].iter().any(|dir| {
                dir.join("file.dir").is_file() && dir.join("bgmpc.afs").is_file()
                    && dir.join("mac.afs").metadata().is_ok_and(|m| m.is_file() && m.len() == 0)
            }) {
                Failure::new(abi::UNSUPPORTED, "KID_PC_SCRIPT_UNAVAILABLE",
                    "PC resources are readable but mac.afs is empty. This core needs a standalone startup script.")
            } else {
                error
            }
        })?;
        // Session::stop joins the game worker. Dropping its mixer joins the
        // audio worker before the host releases the request service context.
        let sink = unsafe { shinki_emu_sdk::host_audio::HostAudioSink::from_request(request) }
            .map_err(invalid)?
            .map(std::sync::Arc::new);
        match &mut game {
            Game::Pc(g) => g.audio.sink = sink,
            Game::Handheld(g) => g.audio.sink = sink,
        }
        if matches!(&game,Game::Pc(pc) if pc.supports_display())
            && request.host.window.request.is_some()
            && request.host.window.invalidate.is_some()
        {
            services.window = Some(request.host.window);
        }
        if let Some(table) =
            unsafe { request.service::<abi::HostDirectoriesV1>(abi::DIRECTORIES_SERVICE, 1) }
                .map_err(invalid)?
        {
            let data = unsafe { (*table).data_directory.text(abi::MAX_HOST_DIRECTORY_BYTES) }
                .map_err(invalid)?;
            if !data.is_empty() {
                let base = Path::new(data);
                if !base.is_absolute() {
                    return Err(invalid(abi::INVALID_ARGUMENT));
                }
                let root = base.join("kid-engine");
                match &mut game {
                    Game::Pc(pc) => {
                        if let Err(e) = pc.attach_progress(&root) {
                            eprintln!("KID SC3 system progress unavailable: {}", e.kind());
                        }
                    }
                    Game::Handheld(player) => {
                        if let Err(e) = player.attach_progress(&root) {
                            // Invalid or unreadable system data must not be overwritten.
                            eprintln!("KID system progress disabled: {:?}", e.kind());
                        }
                    }
                }
            }
        }
        session::check_cancelled(&services)?;
        let surface = game.surface();
        let (session, surface) = Session::start(
            services,
            game,
            surface,
            #[cfg(not(target_arch = "wasm32"))]
            presentation,
        )?;
        if let Err(cause) = session.check_cancelled() {
            session.stop()?;
            return Err(cause);
        }
        unsafe {
            output.write(abi::OpenResult {
                session: Box::into_raw(Box::new(session)).cast(),
                context_epoch: session::INITIAL_CONTEXT,
                output_epoch: session::OUTPUT_EPOCH,
                surface,
            });
        }
        Ok(())
    })
}

/// The host serializes ordinary callbacks, and close waits for cancel to finish.
unsafe fn session_ref<'a>(handle: abi::Session) -> Result<&'a Session, Failure> {
    unsafe { handle.cast::<Session>().as_ref() }.ok_or_else(|| invalid(abi::INVALID_ARGUMENT))
}

unsafe extern "C" fn input(
    handle: abi::Session,
    events: *const abi::InputEvent,
    count: usize,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let session = unsafe { session_ref(handle) }?;
        let events = unsafe { abi::borrowed_array(events, count, INPUT_LIMIT) }.map_err(invalid)?;
        for event in events {
            let pointer = matches!(
                event.kind,
                abi::INPUT_POINTER_BUTTON | abi::INPUT_POINTER_MOVE
            );
            let point = if pointer {
                session.point(event.x, event.y)
            } else {
                None
            };
            if pointer && event.pressed == 1 && point.is_none() {
                continue;
            }
            let (x, y) = point.unwrap_or((2000, 2000));
            if session.pc {
                let scan = match event.kind {
                    abi::INPUT_KEY if event.repeat == 0 => {
                        game::keys::scan(unsafe { event.physical_key.text(64) }.map_err(invalid)?)
                    }
                    abi::INPUT_POINTER_BUTTON => match event.button {
                        abi::BUTTON_PRIMARY
                            if event.pressed == 0
                                || (event.x.is_finite() && event.y.is_finite()) =>
                        {
                            Some(0x101)
                        }
                        abi::BUTTON_SECONDARY => Some(0x102),
                        abi::BUTTON_MIDDLE => Some(0x104),
                        _ => None,
                    },
                    abi::INPUT_POINTER_CANCEL => {
                        session.motion(2000, 2000);
                        Some(0)
                    }
                    _ => None,
                };
                if let Some(code) = scan {
                    session.enqueue(Command::PcButton(
                        code,
                        code != 0 && event.pressed == 1,
                        x,
                        y,
                    ))?;
                    continue;
                }
            }
            let key = match event.kind {
                abi::INPUT_POINTER_MOVE if event.x.is_finite() && event.y.is_finite() => {
                    session.motion(x, y);
                    None
                }
                abi::INPUT_POINTER_CANCEL => {
                    session.motion(2000, 2000);
                    None
                }
                abi::INPUT_POINTER_BUTTON if event.pressed == 1 => match event.button {
                    abi::BUTTON_PRIMARY if event.x.is_finite() && event.y.is_finite() => {
                        Some(Command::Click(x, y))
                    }
                    abi::BUTTON_SECONDARY => Some(Command::Cancel),
                    abi::BUTTON_MIDDLE => Some(Command::Page(-1)),
                    _ => None,
                },
                abi::INPUT_WHEEL if event.y.is_finite() && event.y != 0. => {
                    Some(Command::Page(if event.y > 0. { -1 } else { 1 }))
                }
                abi::INPUT_KEY if event.repeat == 0 => {
                    match unsafe { event.physical_key.text(64) }.map_err(invalid)? {
                        "ControlLeft" | "ControlRight" => Some(Command::Hold(event.pressed == 1)),
                        "Insert" | "Delete" if event.pressed == 0 => Some(Command::Icon(0)),
                        _ if event.pressed != 1 => None,
                        "Space" => Some(Command::Space),
                        "Enter" | "NumpadEnter" => Some(Command::Advance),
                        "Escape" => Some(Command::Cancel),
                        "ArrowLeft" => Some(Command::Horizontal(-1)),
                        "ArrowRight" => Some(Command::Horizontal(1)),
                        "ArrowUp" => Some(Command::Move(-1)),
                        "ArrowDown" => Some(Command::Move(1)),
                        "PageUp" => Some(Command::Page(-1)),
                        "PageDown" => Some(Command::Page(1)),
                        "Insert" => Some(Command::Icon(1)),
                        "Delete" => Some(Command::Icon(-1)),
                        "F2" => Some(Command::Hide),
                        "F3" => Some(Command::ToggleSkip),
                        "F4" => Some(Command::Start),
                        "F5" => Some(Command::Auto),
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some(command) = key {
                session.enqueue(command)?;
            }
        }
        Ok(())
    })
}

unsafe extern "C" fn control(_: abi::Session, _: u32, _: *mut abi::Error) -> abi::Status {
    abi::UNSUPPORTED
}

unsafe extern "C" fn set_paused(
    handle: abi::Session,
    paused: u32,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        if paused > 1 {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        unsafe { session_ref(handle) }?.enqueue(Command::SetPaused(paused != 0))
    })
}

static PAUSE: abi::SessionPauseV1 = abi::SessionPauseV1 {
    header: abi::SessionPauseV1::HEADER,
    set_paused: Some(set_paused),
};

unsafe extern "C" fn state(
    handle: abi::Session,
    output: *mut abi::SessionState,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let session = unsafe { session_ref(handle) }?;
        if output.is_null() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        unsafe { output.write(session.state()) };
        Ok(())
    })
}

unsafe extern "C" fn frame(
    handle: abi::Session,
    previous: abi::FrameIdentity,
    output: *mut abi::FrameSurface,
    error: *mut abi::Error,
) -> abi::Status {
    boundary(error, || {
        let session = unsafe { session_ref(handle) }?;
        if output.is_null() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        unsafe { output.write(session.frame(previous)?) };
        Ok(())
    })
}

unsafe extern "C" fn cancel(handle: abi::Session) {
    if let Some(session) = unsafe { handle.cast::<Session>().as_ref() } {
        session.cancel();
    }
}

unsafe extern "C" fn close(handle: abi::Session, error: *mut abi::Error) -> abi::Status {
    boundary(error, || {
        if handle.is_null() {
            return Err(invalid(abi::INVALID_ARGUMENT));
        }
        unsafe { Box::from_raw(handle.cast::<Session>()) }.stop()
    })
}

unsafe extern "C" fn extension<const BIP: bool>(
    name: abi::Bytes,
    version: u32,
    output: *mut *const c_void,
) -> abi::Status {
    unsafe { abi::extensions_v1(resolve_v1::<BIP>, name, version, output) }
}

unsafe extern "C" fn resolve_v1<const BIP: bool>(
    name: abi::Bytes,
    version: u32,
    output: *mut *const c_void,
) -> abi::Status {
    if version == abi::VFS_VERSION && unsafe { name.as_slice(128) } == Ok(abi::VFS_EXTENSION) {
        let table = if BIP { &vfs::BIP } else { &vfs::SC3 };
        unsafe { output.write(ptr::from_ref(table).cast()) };
        return abi::OK;
    }
    if version == 1 && unsafe { name.as_slice(128) } == Ok(abi::MULTI_CORE_EXTENSION) {
        unsafe { output.write(ptr::from_ref(&DIRECTORY.0).cast()) };
        return abi::OK;
    }
    const STANDARD: [abi::StandardExtensions; 2] = [
        abi::standard_extensions!(
            Some(initialize),
            Some(probe::<false>),
            Some(control),
            Some(frame)
        ),
        abi::standard_extensions!(
            Some(initialize),
            Some(probe::<true>),
            Some(control),
            Some(frame)
        ),
    ];
    if let Some(table) =
        STANDARD[BIP as usize].resolve(unsafe { name.as_slice(128) }.unwrap_or_default(), version)
    {
        unsafe { output.write(table) };
        return abi::OK;
    }
    if version == abi::AUDIO_OUTPUT_VERSION
        && unsafe { name.as_slice(128) } == Ok(abi::AUDIO_OUTPUT_EXTENSION)
    {
        unsafe { output.write(ptr::from_ref(&abi::AUDIO_OUTPUT_MARKER).cast()) };
        return abi::OK;
    }
    if version == abi::SESSION_PAUSE_VERSION
        && unsafe { name.as_slice(128) } == Ok(abi::SESSION_PAUSE_EXTENSION)
    {
        unsafe { output.write(ptr::from_ref(&PAUSE).cast()) };
        return abi::OK;
    }
    abi::UNSUPPORTED
}

#[test]
fn logical_implementations() {
    unsafe {
        let entries = DIRECTORY.0.implementations().unwrap();
        assert_eq!(entries.len(), 2);
        assert!(DIRECTORY.0.select_game.is_none());
        for (entry, family) in entries.iter().zip(["kid-sc3", "kid-bip"]) {
            let mut out = std::mem::MaybeUninit::uninit();
            assert_eq!(
                ((*entry.api).describe.unwrap())(out.as_mut_ptr(), ptr::null_mut()),
                abi::OK
            );
            let d = out.assume_init();
            assert_eq!(d.family_id.text(128).unwrap(), family);
            assert_eq!(
                d.plugin_id.text(128).unwrap(),
                entry.plugin_id.text(128).unwrap()
            );
            assert_eq!(d.format_count, 1);
            assert!((*d.formats).text(128).unwrap().starts_with(family));
        }
    }
}

#[test]
fn manager_pcm_contract() {
    let mut table = ptr::null();
    let name = abi::Bytes::new(abi::AUDIO_OUTPUT_EXTENSION);
    unsafe {
        assert_eq!(
            extension::<false>(name, abi::AUDIO_OUTPUT_VERSION, &mut table),
            abi::OK
        );
        assert_eq!(table, ptr::from_ref(&abi::AUDIO_OUTPUT_MARKER).cast());
    }
}

#[test]
fn both_implementations_negotiate_hosted_layers_on_native_targets() {
    for describe in [describe::<false>, describe::<true>] {
        let mut desc = std::mem::MaybeUninit::uninit();
        // SAFETY: these descriptors and their behavior queries belong to this module.
        unsafe {
            assert_eq!(describe(desc.as_mut_ptr(), ptr::null_mut()), abi::OK);
            let d = desc.assume_init();
            d.validate().unwrap();
            assert!(d.supports(abi::CAP_CPU_SURFACE, 1).unwrap());
            for cap in [
                abi::GPU_SCENE_SERVICE,
                abi::CAP_RENDER_EXTENT,
                abi::ASSET_UPSCALE_SERVICE,
            ] {
                assert_eq!(d.supports(cap, 1).unwrap(), !cfg!(target_arch = "wasm32"));
            }
        }
    }
}

#[test]
fn named_cpu_surface_contract() {
    assert_eq!(API.layout, 0x53484b4900040002);
    let mut api = ptr::null();
    let mut out = std::mem::MaybeUninit::uninit();
    unsafe {
        assert_eq!(kid_query(4, &mut api), abi::OK);
        assert_eq!(api, &raw const API);
        assert_eq!(
            describe::<false>(out.as_mut_ptr(), ptr::null_mut()),
            abi::OK
        );
        let query = out.assume_init().behavior.unwrap();
        let cpu = abi::Bytes::new(abi::CAP_CPU_SURFACE);
        assert_eq!(query(cpu, 1), abi::OK);
        assert_eq!(query(cpu, 2), abi::INCOMPATIBLE);
        assert_eq!(query(cpu, 0), abi::INVALID_ARGUMENT);
        assert_eq!(query(abi::Bytes::new(b"unknown"), 1), abi::UNSUPPORTED);
        assert_eq!(kid_query(3, &mut api), abi::UNSUPPORTED);
        assert!(api.is_null());
    }
}

#[test]
fn pause_extension_is_versioned_and_rejects_invalid_flags() {
    let mut table = ptr::null();
    let name = abi::Bytes::new(abi::SESSION_PAUSE_EXTENSION);
    unsafe {
        assert_eq!(extension::<false>(name, 1, &mut table), abi::OK);
        let pause = &*table.cast::<abi::SessionPauseV1>();
        assert_eq!(pause.header.version, 1);
        let mut error = abi::Error::default();
        assert_eq!(
            pause.set_paused.unwrap()(ptr::null_mut(), 2, &mut error),
            abi::INVALID_ARGUMENT
        );
        assert_eq!(extension::<false>(name, 2, &mut table), abi::INCOMPATIBLE);
        assert!(table.is_null());
        assert_eq!(
            extension::<false>(name, 0, &mut table),
            abi::INVALID_ARGUMENT
        );
        assert_eq!(
            extension::<false>(abi::Bytes::new(b"unknown"), 1, &mut table),
            abi::UNSUPPORTED
        );
        assert!(table.is_null());
    }
}
mod audio;
mod cri;
mod image;
mod media;

/// Never count a decoded instruction as applied. Report unresolved service
/// requests once per session, without logging private game content.
#[derive(Default)]
struct Missing(std::collections::BTreeSet<(u16, Option<i32>)>);
impl Missing {
    fn record(&mut self, dialect: &str, op: u16, variant: Option<i32>) {
        if self.0.len() < 1024 && self.0.insert((op, variant)) {
            eprintln!("KID unimplemented {dialect} opcode {op:04X} mode {variant:?}");
        }
    }
}
enum Game {
    Pc(Box<game::Game>),
    Handheld(Box<handheld::Player>),
}
impl Game {
    fn pause(&mut self, v: bool) {
        match self {
            Self::Pc(g) => g.pause(v),
            Self::Handheld(g) => {
                g.audio.pause(v);
                g.pause_timing(v);
                g.play_time.pause(v);
                if !v && g.tracing() {
                    g.audio.pause_channel(2, true);
                }
                if let Some(movie) = g.movie.as_mut() {
                    movie.pause(v)
                }
            }
        }
    }
    fn ended(&self) -> bool {
        match self {
            Self::Pc(g) => g.ended,
            Self::Handheld(g) => g.ended,
        }
    }
    fn accepts_wait_input(&self, cmd: &Command) -> bool {
        match self {
            Self::Pc(g) => g.accepts_input(),
            Self::Handheld(g) => {
                g.screen_open()
                    || g.slots_open()
                    || g.panel_open()
                    || g.tracing()
                    || g.on_title()
                    || g.movie.is_some()
                    || matches!(cmd, Command::Hide)
                    || g.choice_pulse()
                    || g.auto_choice_pending()
                    || g.accepts_timer_input(cmd)
                    || (g.concurrent() && g.waiting == 0)
            }
        }
    }
    fn waiting(&self) -> bool {
        match self {
            Self::Pc(g) => g.waiting || g.skipping() || g.dialogue_ticks() || g.pad.pending_edge(),
            Self::Handheld(g) if g.screen_open() => g.screen_animating(),
            Self::Handheld(g) if g.slots_open() => g.slots_animating(),
            Self::Handheld(g) => {
                g.tracing()
                    || g.title_animating()
                    || g.panel_animating()
                    || !g.panel_open()
                        && (g.waiting > 0
                            || g.choice_transition()
                            || g.choice_pulse()
                            || g.auto_choice_pending()
                            || g.skip_active()
                            || g.concurrent())
            }
        }
    }
    fn render(
        &mut self,
        action: Option<Command>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<std::sync::Arc<Vec<u8>>> {
        match self {
            Self::Pc(g) => g.render(action, cancel),
            Self::Handheld(g) => g
                .render(
                    match action {
                        Some(Command::Horizontal(d))
                            if g.screen_open() || g.function_open() || g.tracing() =>
                        {
                            Some(Command::Horizontal(d))
                        }
                        Some(Command::Horizontal(d)) if g.slots_open() => Some(Command::Page(d)),
                        Some(Command::Horizontal(d)) => Some(Command::Move(d)),
                        Some(Command::Space) => Some(Command::Advance),
                        Some(Command::Icon(_))
                            if g.screen_open() || (g.on_title() && !g.slots_open()) =>
                        {
                            Some(Command::Move(0))
                        }
                        other => other,
                    },
                    cancel,
                )
                .map(std::sync::Arc::new),
        }
    }
    fn game_id(&self, d: &Path) -> String {
        d.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn layers(&mut self) -> &mut Option<gpu::Layers> {
        match self {
            Self::Pc(g) => &mut g.gpu_layers,
            Self::Handheld(g) => &mut g.gpu_layers,
        }
    }
    fn surface(&self) -> abi::SurfaceInfo {
        let size = match self {
            Self::Pc(_) => abi::Extent {
                width: 800,
                height: 600,
            },
            Self::Handheld(_) => abi::Extent {
                width: 480,
                height: 272,
            },
        };
        abi::SurfaceInfo {
            kind: abi::SURFACE_CPU,
            pixel_format: abi::PIXEL_RGBA8,
            color: abi::COLOR_SRGB,
            alpha: abi::ALPHA_OPAQUE,
            rows: abi::ROWS_TOP_DOWN,
            logical: size,
            raster: size,
            stride: size.width as u64 * 4,
        }
    }
}
fn placement(width: i32, height: i32, count: usize) -> (i32, i32, i32) {
    let small = width < 640;
    let (size, pad) = if small { (16, 18) } else { (23, 32) };
    let top = (height - if small { 96 } else { 160 })
        .min((height - pad - (size + 5) * (count as i32 + 1)).max(0));
    (size, pad, top)
}
fn pick(width: i32, height: i32, count: usize, x: i32, y: i32) -> Option<usize> {
    let (size, pad, top) = placement(width, height, count);
    if x < pad || x >= width - pad {
        return None;
    }
    let start = top + pad + 5;
    let index = usize::try_from(y.checked_sub(start)?).ok()? / (size + 5) as usize;
    (index < count).then_some(index)
}
fn paint(
    pixels: &mut [u8],
    stride: i32,
    font: &mut font::Face,
    message: &str,
    options: &[String],
    choice: usize,
) -> io::Result<()> {
    let height = pixels.len() as i32 / 4 / stride;
    let (size, pad, top) = placement(stride, height, options.len());
    let size = if font.scale > 0 && options.is_empty() {
        (size * i32::from(font.scale) / 100).clamp(8, 64)
    } else {
        size
    };
    let mut body = message.to_owned();
    for (i, line) in options.iter().enumerate() {
        body.push_str(if i == choice { "\n▶ " } else { "\n  " });
        body.push_str(line)
    }
    if !body.is_empty() {
        for v in pixels[top as usize * stride as usize * 4..]
            .as_chunks_mut::<4>()
            .0
        {
            for c in &mut v[..3] {
                *c /= 3;
            }
        }
        let (left, y, spacing) = (pad, top + pad, size + 5);
        let left = if font.centered && options.is_empty() {
            let widest = body
                .lines()
                .map(|line| line.chars().count())
                .max()
                .unwrap_or(0);
            ((stride - size * widest.min(stride as usize) as i32) / 2).max(left)
        } else {
            left
        };
        paint_lines(pixels, stride, font, &body, [left, y, spacing, pad, size])?;
    }

    Ok(())
}

fn paint_lines(
    pixels: &mut [u8],
    stride: i32,
    font: &mut font::Face,
    body: &str,
    layout: [i32; 5],
) -> io::Result<()> {
    paint_lines_with_alpha(pixels, stride, font, body, layout, |_| 128).map(|_| ())
}
fn paint_lines_with_alpha(
    pixels: &mut [u8],
    stride: i32,
    font: &mut font::Face,
    body: &str,
    [left, mut y, spacing, pad, size]: [i32; 5],
    opacity: impl Fn(usize) -> u8,
) -> io::Result<i32> {
    let height = pixels.len() as i32 / 4 / stride;
    let mut x = left;
    for (at, ch) in body.char_indices() {
        if ch == '\n' || x > stride - pad - size {
            x = left;
            y += spacing;
            if ch == '\n' {
                continue;
            }
        }
        let (m, alpha) = font.glyph(ch, size)?;
        let level = u16::from(opacity(at));
        for (j, &a) in alpha.iter().enumerate() {
            let a = ((u16::from(a) * level) >> 7) as u8;
            let px = x + m.xmin + (j % m.width) as i32;
            let py = y - m.ymin - m.height as i32 + (j / m.width) as i32;
            if (0..stride).contains(&px) && (0..height).contains(&py) {
                let i = (py * stride + px) as usize * 4;
                for c in &mut pixels[i..i + 3] {
                    *c += (((255 - *c) as u16 * a as u16) / 255) as u8;
                }
            }
        }
        x += m.advance_width.round() as i32;
    }
    Ok(x)
}
