//! The JNI entry points through which Android's Java side reports to Syncative or asks it to act: the sync service, the network watch, files shared from other apps and the document provider's list of network drives. Each hands what it receives to the service or the engine that handles it. Entry points that only answer a call Syncative made (a picked folder or document) or only reach the Go library stay with their adapters in [`crate::infrastructure::android`].

use std::path::PathBuf;

use jni::{
    EnvUnowned,
    errors::LogErrorAndDefault,
    objects::{IntoAuto as _, JClass, JObjectArray, JString},
    sys::{jboolean, jint},
};

use crate::{
    infrastructure::android::provider,
    services::share::{self, Incoming},
};

/// Called by `SyncService.onCreate`: starts the sync engine without a GUI, unless it already runs.
#[unsafe(no_mangle)]
extern "system" fn Java_io_github_santuzius_syncative_SyncService_nativeStartEngine(
    _: EnvUnowned,
    _: JClass,
) {
    // Setting up opens the database and resumes sessions over the network; keep that off the service's main thread.
    std::thread::spawn(crate::start_engine);
}

/// Called by `SyncService` when "Sync all now" in its notification is tapped.
#[unsafe(no_mangle)]
extern "system" fn Java_io_github_santuzius_syncative_SyncService_nativeSyncAll(
    _: EnvUnowned,
    _: JClass,
) {
    if let Some(engine) = crate::engine::get() {
        engine.send(crate::engine::Command::SyncAll);
    }
}

/// Called by `SyncService` when "Pause all now" or "Resume all now" in its notification is tapped.
#[unsafe(no_mangle)]
extern "system" fn Java_io_github_santuzius_syncative_SyncService_nativeSetAllPaused(
    _: EnvUnowned,
    _: JClass,
    paused: jboolean,
) {
    // The database calls block; keep them off the service's main thread.
    std::thread::spawn(move || {
        let Some(repo) = crate::repository() else {
            return;
        };
        if let Err(err) =
            crate::util::await_future(crate::services::pause::set_all_paused(&*repo, paused))
        {
            eprintln!("syncative: couldn't pause or resume the remotes: {err}");
        }
    });
}

/// Called by `SyncService` when the screen goes off or on, the charger is plugged in or out, or Android's battery saver toggles: the power mode decides how often to sync (see [`crate::services::preferences::power`]).
#[unsafe(no_mangle)]
extern "system" fn Java_io_github_santuzius_syncative_SyncService_nativeConditions(
    _: EnvUnowned,
    _: JClass,
    screen_off: jboolean,
    charging: jboolean,
    battery_saver: jboolean,
) {
    crate::services::preferences::power::set_device(screen_off, charging, battery_saver);
}

/// Called by `Bridge.watchNetwork` in every process when the default network changes and whether it is metered: Preferences may hold syncing on metered networks.
#[unsafe(no_mangle)]
extern "system" fn Java_io_github_santuzius_syncative_Bridge_nativeMetered(
    _: EnvUnowned,
    _: JClass,
    metered: jboolean,
) {
    crate::services::network::set_metered(metered);
}

/// Called by `Bridge.watchNetwork` in every process when the device gets or loses a network below any VPN.
#[unsafe(no_mangle)]
extern "system" fn Java_io_github_santuzius_syncative_Bridge_nativeOnline(
    _: EnvUnowned,
    _: JClass,
    online: jboolean,
) {
    crate::services::network::set_online(online);
}

/// Called by `Bridge.receiveShare` once it starts copying `count` shared files to the cache folder `folder`.
#[unsafe(no_mangle)]
extern "system" fn Java_io_github_santuzius_syncative_Bridge_nativeShareStarted<'local>(
    mut env: EnvUnowned<'local>,
    _: JClass<'local>,
    folder: JString<'local>,
    count: jint,
) {
    let Some(folder) = env
        .with_env(|env| -> jni::errors::Result<_> { Ok(Some(folder.try_to_string(env)?)) })
        .resolve::<LogErrorAndDefault>()
    else {
        return;
    };
    share::push(Incoming::Started {
        folder: PathBuf::from(folder),
        count: count.max(0) as usize,
        copies: true,
    });
}

/// Called by `Bridge.receiveShare` when the files are copied, or with `error` when copying failed.
#[unsafe(no_mangle)]
extern "system" fn Java_io_github_santuzius_syncative_Bridge_nativeShareReady<'local>(
    mut env: EnvUnowned<'local>,
    _: JClass<'local>,
    folder: JString<'local>,
    paths: JObjectArray<'local, JString<'local>>,
    error: JString<'local>,
) {
    let Some((folder, files, error)) = env
        .with_env(|env| -> jni::errors::Result<_> {
            let folder = folder.try_to_string(env)?;
            let mut files = Vec::new();
            for i in 0..paths.len(env)? {
                // Freed after each path, so many shared files don't fill the local reference table.
                let Ok(path) = paths.get_element(env, i).map(|p| p.auto()) else {
                    continue;
                };
                if let Ok(path) = path.try_to_string(env) {
                    files.push(PathBuf::from(path));
                }
            }
            let error = if error.is_null() {
                None
            } else {
                error.try_to_string(env).ok()
            };
            Ok(Some((folder, files, error)))
        })
        .resolve::<LogErrorAndDefault>()
    else {
        return;
    };
    share::push(Incoming::Ready {
        folder: PathBuf::from(folder),
        files,
        error,
    });
}

/// The network drives as JSON, `[{id, title, summary}]`. A process that the provider started has no engine yet; it starts here and announces the drives through `roots_changed` once it has read them.
#[unsafe(no_mangle)]
extern "system" fn Java_io_github_santuzius_syncative_NetworkDriveProvider_nativeRootsNow<
    'local,
>(
    mut env: EnvUnowned<'local>,
    _: JClass<'local>,
) -> JString<'local> {
    if crate::engine::get().is_none() {
        std::thread::spawn(crate::start_engine);
    }
    env.with_env(|env| env.new_string(provider::roots_json()))
        .resolve::<LogErrorAndDefault>()
}
