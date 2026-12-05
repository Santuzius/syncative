//! What Syncative needs from Android's Java side: the Keystore for credentials, the folder picker, notifications and the sync service that keeps the process alive. The Java half is android/app/src/main/java/io/github/santuzius/syncative/.
//!
//! `SyncativeApplication` hands over the Java VM and the Application when the process starts, before any activity or service, so calls also work while no activity exists, e.g. when the sync service started the engine after a reboot. They go through the Application's class loader.

pub mod documents;
pub mod folders;
pub mod provider;
pub mod secrets;
pub mod share;

use std::sync::OnceLock;

use jni::{
    Env, EnvUnowned, JavaVM,
    errors::LogErrorAndDefault,
    jni_sig, jni_str,
    objects::{Global, JClass, JObject, JValue, LoaderContext},
};

/// The process's Java VM and its Application, from [`SyncativeApplication.nativeInit`](Java_io_github_santuzius_syncative_SyncativeApplication_nativeInit).
static CONTEXT: OnceLock<(JavaVM, Global<JObject<'static>>)> = OnceLock::new();

/// Called by `SyncativeApplication.onCreate`, first thing in every process, after it has pointed the XDG and temp directories at the app's private storage (from Java, so the Go runtime sees them too).
#[unsafe(no_mangle)]
extern "system" fn Java_io_github_santuzius_syncative_SyncativeApplication_nativeInit<'local>(
    mut env: EnvUnowned<'local>,
    _: JClass<'local>,
    application: JObject<'local>,
) {
    // sqlx logs every query and wgpu its whole adapter at info level.
    let filter = android_logger::FilterBuilder::new()
        .parse("info,sqlx=warn,wgpu_core=error,wgpu_hal=error,iced_wgpu=warn,iced_winit=warn")
        .build();
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("syncative")
            .with_filter(filter),
    );
    std::panic::set_hook(Box::new(|info| log::error!("{info}")));
    env.with_env(|env| -> jni::errors::Result<()> {
        let vm = env.get_java_vm()?;
        let application = env.new_global_ref(&application)?;
        let _ = CONTEXT.set((vm, application));
        Ok(())
    })
    .resolve::<LogErrorAndDefault>();
}

/// Called by `Bridge.watchNetwork` in every process when the default network switches: connections opened over the old one may hang without ever failing.
#[unsafe(no_mangle)]
extern "system" fn Java_io_github_santuzius_syncative_Bridge_nativeNetworkChanged(
    _: EnvUnowned,
    _: JClass,
) {
    log::info!("network changed");
    syncative_go::proton::reset_connections();
}

/// Whether Android leaves Syncative out of battery optimization, so it may keep running in the background.
pub fn ignores_battery_optimizations() -> bool {
    with_context(|env, context| {
        let class = bridge(env, context)?;
        env.call_static_method(
            class,
            jni_str!("ignoresBatteryOptimizations"),
            jni_sig!("(Landroid/content/Context;)Z"),
            &[JValue::Object(context)],
        )?
        .z()
    })
    .unwrap_or(true)
}

/// Opens Android's question whether Syncative may always run in the background, or the battery optimization list where that is missing.
pub fn ask_to_ignore_battery_optimizations() {
    with_context(|env, context| {
        let class = bridge(env, context)?;
        env.call_static_method(
            class,
            jni_str!("askToIgnoreBatteryOptimizations"),
            jni_sig!("(Landroid/content/Context;)V"),
            &[JValue::Object(context)],
        )?;
        Ok(())
    });
}

/// Whether Syncative may read and write anywhere in shared storage ("All files access"), which syncing folders there needs.
pub fn has_storage_access() -> bool {
    with_context(|env, context| {
        let class = bridge(env, context)?;
        env.call_static_method(
            class,
            jni_str!("hasStorageAccess"),
            jni_sig!("(Landroid/content/Context;)Z"),
            &[JValue::Object(context)],
        )?
        .z()
    })
    .unwrap_or(true)
}

/// Opens Android's setting for All files access.
pub fn ask_for_storage_access() {
    with_context(|env, context| {
        let class = bridge(env, context)?;
        env.call_static_method(
            class,
            jni_str!("askForStorageAccessFrom"),
            jni_sig!("(Landroid/content/Context;)V"),
            &[JValue::Object(context)],
        )?;
        Ok(())
    });
}

/// Starts or stops the sync service after "Run in background" was switched.
pub fn run_in_background(on: bool) {
    with_context(|env, context| {
        let class = bridge(env, context)?;
        env.call_static_method(
            class,
            jni_str!("runInBackground"),
            jni_sig!("(Landroid/content/Context;Z)V"),
            &[JValue::Object(context), JValue::Bool(on)],
        )?;
        Ok(())
    });
}

/// Shows the folder at `path` in the default file manager; a network drive's stand-in path shows the drive.
pub fn open_folder(path: &str) {
    if let Some(root) = provider::root_at(path) {
        with_context(|env, context| {
            let class = bridge(env, context)?;
            env.call_static_method(
                class,
                jni_str!("openNetworkDrive"),
                jni_sig!("(Landroid/content/Context;I)V"),
                &[JValue::Object(context), JValue::Int(root)],
            )?;
            Ok(())
        });
        return;
    }
    with_context(|env, context| {
        let class = bridge(env, context)?;
        let path = env.new_string(path)?;
        env.call_static_method(
            class,
            jni_str!("openFolder"),
            jni_sig!("(Landroid/content/Context;Ljava/lang/String;)V"),
            &[JValue::Object(context), JValue::Object(&path)],
        )?;
        Ok(())
    });
}

/// Runs `f` with a JNI environment and the Application context, attaching the current thread to the Java VM first. Logs Java exceptions instead of leaving them pending.
pub fn with_context<T>(f: impl FnOnce(&mut Env, &JObject) -> jni::errors::Result<T>) -> Option<T> {
    let (vm, application) = CONTEXT.get()?;
    // The attachment stays until the thread ends; a Java exception comes back as `CaughtJavaException`.
    match vm.attach_current_thread(|env| f(env, application)) {
        Ok(value) => Some(value),
        Err(error) => {
            log::error!("Java call failed: {error}");
            None
        }
    }
}

/// Loads `Bridge`, the Java class with Syncative's static helpers, through the class loader of the Application `context`; `FindClass` on a native thread only sees system classes.
fn bridge<'local>(env: &mut Env<'local>, context: &JObject) -> jni::errors::Result<JClass<'local>> {
    LoaderContext::FromObject(context).load_class(
        env,
        jni_str!("io.github.santuzius.syncative.Bridge"),
        false,
    )
}

/// Shows a notification in Syncative's "Problems" channel, e.g. when an account needs signing in again.
pub fn notify(title: &str, text: &str) {
    with_context(|env, context| {
        let class = bridge(env, context)?;
        let title = env.new_string(title)?;
        let text = env.new_string(text)?;
        env.call_static_method(
            class,
            jni_str!("notify"),
            jni_sig!("(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)V"),
            &[
                JValue::Object(context),
                JValue::Object(&title),
                JValue::Object(&text),
            ],
        )?;
        Ok(())
    });
}

/// Holds (`true`) or releases a partial wakelock, which keeps the CPU running with the screen off.
pub fn keep_awake(awake: bool) {
    with_context(|env, context| {
        let class = bridge(env, context)?;
        env.call_static_method(
            class,
            jni_str!("keepAwake"),
            jni_sig!("(Landroid/content/Context;Z)V"),
            &[JValue::Object(context), JValue::Bool(awake)],
        )?;
        Ok(())
    });
}

/// Opens `url` in the default browser.
pub fn open_url(url: &str) {
    with_context(|env, context| {
        let class = bridge(env, context)?;
        let url = env.new_string(url)?;
        env.call_static_method(
            class,
            jni_str!("openUrl"),
            jni_sig!("(Landroid/content/Context;Ljava/lang/String;)V"),
            &[JValue::Object(context), JValue::Object(&url)],
        )?;
        Ok(())
    });
}

/// Starts the foreground service that keeps the process, and with it syncing, alive while Syncative is not on screen, or updates its notification text.
/// `since_millis` (Unix time, 0 for none) is shown as the age of the status, e.g. of the last sync. With `all_paused` the notification offers "Resume all now" instead of "Sync all now" and "Pause all now".
pub fn show_sync_status(text: &str, since_millis: i64, all_paused: bool) {
    with_context(|env, context| {
        let class = bridge(env, context)?;
        let text = env.new_string(text)?;
        env.call_static_method(
            class,
            jni_str!("showSyncStatus"),
            jni_sig!("(Landroid/content/Context;Ljava/lang/String;JZ)V"),
            &[
                JValue::Object(context),
                JValue::Object(&text),
                JValue::Long(since_millis),
                JValue::Bool(all_paused),
            ],
        )?;
        Ok(())
    });
}
