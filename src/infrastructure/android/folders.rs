//! The folder picker: `Bridge.pickFolder` opens Android's document picker on the activity and answers through `nativeFolderPicked` with a file path, or `null` when cancelled or when the choice has no path (e.g. a cloud provider's folder). Without "All files access" it opens that setting instead and answers `null`.

use std::sync::{Mutex, mpsc};
use std::time::Duration;

use jni::{
    EnvUnowned,
    errors::LogErrorAndDefault,
    jni_sig, jni_str,
    objects::{JClass, JString},
};

use super::{bridge, with_context};

/// Where the pending pick's answer goes.
static ANSWER: Mutex<Option<mpsc::Sender<Option<String>>>> = Mutex::new(None);

/// Blocks until the user picked a folder or cancelled.
pub fn pick() -> Option<String> {
    let (sender, receiver) = mpsc::channel();
    *ANSWER.lock().ok()? = Some(sender);

    let started = with_context(|env, context| {
        let class = bridge(env, context)?;
        env.call_static_method(class, jni_str!("pickFolder"), jni_sig!("()Z"), &[])?
            .z()
    });
    if started != Some(true) {
        return None;
    }

    receiver
        .recv_timeout(Duration::from_secs(30 * 60))
        .ok()
        .flatten()
}

#[unsafe(no_mangle)]
extern "system" fn Java_io_github_santuzius_syncative_Bridge_nativeFolderPicked<'local>(
    mut env: EnvUnowned<'local>,
    _: JClass<'local>,
    path: JString<'local>,
) {
    let path = env
        .with_env(|env| -> jni::errors::Result<_> {
            if path.is_null() {
                return Ok(None);
            }
            Ok(Some(path.try_to_string(env)?))
        })
        .resolve::<LogErrorAndDefault>();
    if let Some(sender) = ANSWER.lock().ok().and_then(|mut answer| answer.take()) {
        let _ = sender.send(path);
    }
}
