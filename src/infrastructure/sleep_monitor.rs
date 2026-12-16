//! When the computer goes to sleep and wakes, from systemd's logind (`org.freedesktop.login1`, elogind included). A "delay" lock makes logind wait up to its `InhibitDelayMaxSec` (5 seconds by default) until Syncative has reacted. Without logind, or where a sandbox keeps it away, nothing is reported.

use std::time::Duration;

use dbus::{
    Message, arg::OwnedFd, blocking::Connection, channel::MatchingReceiver, message::MatchRule,
};

const DESTINATION: &str = "org.freedesktop.login1";
const PATH: &str = "/org/freedesktop/login1";
const INTERFACE: &str = "org.freedesktop.login1.Manager";

/// How often to ask logind whether it still prepares for sleep while asleep, in case its signal for waking didn't come, e.g. as logind restarted.
const RECHECK: Duration = Duration::from_secs(10);

/// Follow logind on a thread of its own: `report` gets `true` before the computer sleeps, which waits until it returns, and `false` once it woke or the sleep failed.
pub fn start(report: fn(bool)) {
    let spawned = std::thread::Builder::new()
        .name("syncative-sleep".to_owned())
        .spawn(move || {
            if let Err(err) = follow(report) {
                eprintln!("syncative: can't follow the computer's sleep ({err}).");
            }
        });
    if let Err(err) = spawned {
        eprintln!("syncative: can't start the sleep monitor ({err}).");
    }
}

fn follow(report: fn(bool)) -> Result<(), dbus::Error> {
    let conn = Connection::new_system()?;
    let rule = MatchRule::new_signal(INTERFACE, "PrepareForSleep").with_path(PATH);
    conn.add_match_no_cb(&rule.match_str())?;
    let (signals, received) = std::sync::mpsc::channel();
    conn.start_receive(
        rule,
        Box::new(move |message: Message, _: &Connection| {
            if let Ok(asleep) = message.read1::<bool>() {
                let _ = signals.send(asleep);
            }
            true
        }),
    );

    let mut lock = Some(delay_lock(&conn)?);
    let mut asleep = false;
    loop {
        conn.process(if asleep {
            RECHECK
        } else {
            Duration::from_secs(60)
        })?;
        let mut states: Vec<bool> = received.try_iter().collect();
        if states.is_empty() && asleep && !preparing(&conn) {
            states.push(false);
        }
        for state in states {
            asleep = state;
            report(asleep);
            if asleep {
                // Closing the lock lets the computer sleep.
                lock = None;
            } else if lock.is_none() {
                lock = delay_lock(&conn)
                    .inspect_err(|err| eprintln!("syncative: can't delay the next sleep ({err})."))
                    .ok();
            }
        }
    }
}

/// A lock that delays sleep until it is dropped.
fn delay_lock(conn: &Connection) -> Result<OwnedFd, dbus::Error> {
    let (lock,): (OwnedFd,) = conn
        .with_proxy(DESTINATION, PATH, Duration::from_secs(5))
        .method_call(
            INTERFACE,
            "Inhibit",
            (
                "sleep",
                "Syncative",
                "Network drives stop waiting for the network",
                "delay",
            ),
        )?;
    Ok(lock)
}

/// Whether logind is between announcing a sleep and waking; `false` without an answer, so the drives don't stay offline.
fn preparing(conn: &Connection) -> bool {
    use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
    conn.with_proxy(DESTINATION, PATH, Duration::from_secs(5))
        .get(INTERFACE, "PreparingForSleep")
        .unwrap_or(false)
}
