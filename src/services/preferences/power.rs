//! How much battery and mobile data syncing may use: the power mode chosen in Preferences on Android and what it means for the sync engine's [`Cadence`] given the screen, the charger and Android's battery saver, and on every platform whether to wait while the network is metered. Kept in `power.conf` in the data dir as `key=value` lines, together with whether to sync on metered networks and whether Syncative already asked to be exempted from battery optimization.

use std::{io, path::Path, time::Duration};

use crate::engine::Cadence;

const FILE_NAME: &str = "power.conf";

/// The shortest interval in Balanced with the screen off.
const SCREEN_OFF_FLOOR: Duration = Duration::from_secs(5 * 60);
/// The shortest interval in Power save with the screen on.
const POWER_SAVE_FLOOR: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PowerMode {
    PowerSave,
    #[default]
    Balanced,
    SyncSpeed,
}

impl PowerMode {
    pub const ALL: [PowerMode; 3] = [
        PowerMode::PowerSave,
        PowerMode::Balanced,
        PowerMode::SyncSpeed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PowerMode::PowerSave => "Power save",
            PowerMode::Balanced => "Balanced",
            PowerMode::SyncSpeed => "Fastest sync",
        }
    }

    /// What the mode does, as bullet points below the choice.
    pub fn points(self) -> &'static [&'static str] {
        match self {
            PowerMode::PowerSave => &[
                "Screen on: at most once a minute",
                "Screen off: no syncing; it catches up when the screen turns on",
                "While charging: as often as set for each remote",
            ],
            PowerMode::Balanced => &[
                "Screen on: as often as set for each remote",
                "Screen off: at most every 5 minutes",
                "Android's battery saver on: like “Power save”",
                "While charging: as often as set for each remote",
            ],
            PowerMode::SyncSpeed => &[
                "Always as often as set for each remote, even with the screen off",
                "Uses the most battery",
            ],
        }
    }

    /// The engine's cadence in this mode under `now`.
    pub fn cadence(self, now: Conditions) -> Cadence {
        let mode = if self == PowerMode::Balanced && now.battery_saver {
            PowerMode::PowerSave
        } else {
            self
        };
        match mode {
            _ if now.charging => Cadence::Full,
            PowerMode::SyncSpeed => Cadence::Full,
            PowerMode::Balanced if now.screen_off => Cadence::AtMost(SCREEN_OFF_FLOOR),
            PowerMode::Balanced => Cadence::Full,
            PowerMode::PowerSave if now.screen_off => Cadence::Held,
            PowerMode::PowerSave => Cadence::AtMost(POWER_SAVE_FLOOR),
        }
    }

    fn key(self) -> &'static str {
        match self {
            PowerMode::PowerSave => "power-save",
            PowerMode::Balanced => "balanced",
            PowerMode::SyncSpeed => "sync-speed",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.key() == value.trim())
    }
}

/// The device's state as far as the power mode cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Conditions {
    pub screen_off: bool,
    /// Plugged in, whether or not the battery is full.
    pub charging: bool,
    pub battery_saver: bool,
    /// The network is charged by the amount of data, e.g. mobile data or a hotspot, as Android or the desktop portal judges it.
    pub metered: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerSettings {
    pub mode: PowerMode,
    /// Sync on metered networks too; when off, scheduled passes wait for another network, but "Sync now" still syncs.
    pub sync_metered: bool,
    /// Syncative asked once to be exempted from battery optimization, whatever the answer.
    pub asked_battery: bool,
    /// "Adaptive sync intervals": remotes fall due on the clock's grid of their interval, so they sync together (see [`crate::engine::until_grid`]).
    pub adaptive_intervals: bool,
}

impl Default for PowerSettings {
    fn default() -> Self {
        Self {
            mode: PowerMode::default(),
            sync_metered: true,
            asked_battery: false,
            adaptive_intervals: true,
        }
    }
}

impl PowerSettings {
    pub fn load(data_dir: &Path) -> Self {
        std::fs::read_to_string(data_dir.join(FILE_NAME))
            .map_or_else(|_| Self::default(), |content| Self::parse(&content))
    }

    /// From `key=value` lines; unknown keys and values fall back to the defaults.
    pub fn parse(content: &str) -> Self {
        let mut settings = Self::default();
        for (key, value) in crate::util::conf_entries(content) {
            match key {
                "mode" => settings.mode = PowerMode::parse(value).unwrap_or_default(),
                "sync_metered" => settings.sync_metered = value.trim() != "no",
                "asked_battery" => settings.asked_battery = value.trim() == "yes",
                "adaptive_intervals" => settings.adaptive_intervals = value.trim() != "no",
                _ => {}
            }
        }
        settings
    }

    pub fn save(&self, data_dir: &Path) -> io::Result<()> {
        crate::util::save_file(data_dir, FILE_NAME, &self.to_conf())
    }

    /// As `key=value` lines, the form [`parse`](Self::parse) reads.
    pub fn to_conf(&self) -> String {
        let yes_no = |on: bool| if on { "yes" } else { "no" };
        format!(
            "mode={}\nsync_metered={}\nasked_battery={}\nadaptive_intervals={}\n",
            self.mode.key(),
            yes_no(self.sync_metered),
            yes_no(self.asked_battery),
            yes_no(self.adaptive_intervals)
        )
    }

    /// The engine's cadence under `now`: held on a metered network if so chosen, otherwise as the power mode says.
    pub fn cadence(self, now: Conditions) -> Cadence {
        if self.held_on_metered(now) {
            Cadence::HeldOnMetered
        } else {
            self.mode.cadence(now)
        }
    }

    /// Scheduled passes wait because the network is metered.
    fn held_on_metered(self, now: Conditions) -> bool {
        !self.sync_metered && now.metered
    }
}

/// The screen, the charger and the battery saver, as Android's `SyncService` last reported them; whether the network is metered is kept in [`crate::services::network`].
static DEVICE: std::sync::Mutex<Conditions> = std::sync::Mutex::new(Conditions {
    screen_off: false,
    charging: false,
    battery_saver: false,
    metered: false,
});

/// Record what Android reports about the screen, the charger and the battery saver, and apply it to the engine's cadence.
pub fn set_device(screen_off: bool, charging: bool, battery_saver: bool) {
    if let Ok(mut device) = DEVICE.lock() {
        *device = Conditions {
            screen_off,
            charging,
            battery_saver,
            ..*device
        };
    }
    apply();
}

/// What the cadence goes by right now: on Android the screen, the charger and the battery saver, everywhere whether the network is metered.
pub fn conditions() -> Conditions {
    let now = DEVICE.lock().map(|c| *c).unwrap_or_default();
    Conditions {
        metered: crate::services::network::metered(),
        screen_off: now.screen_off || screen_off_test(),
        ..now
    }
}

/// Test hook for `scripts/test-sleep.sh`: with `SYNCATIVE_TEST_SCREEN_OFF` set, the desktop follows Android's power rules as on a phone whose screen is off.
fn screen_off_test() -> bool {
    std::env::var_os("SYNCATIVE_TEST_SCREEN_OFF").is_some()
}

/// The engine's cadence under the saved settings and the current conditions. The power mode exists only on Android; the desktop syncs at each remote's interval unless it waits for an unmetered network.
pub fn current_cadence() -> Cadence {
    let settings = PowerSettings::load(&crate::util::get_data_dir());
    let now = conditions();
    if cfg!(target_os = "android") || screen_off_test() {
        settings.cadence(now)
    } else if settings.held_on_metered(now) {
        Cadence::HeldOnMetered
    } else {
        Cadence::Full
    }
}

/// Where "Run in background" is switched off: Syncative then syncs on Android only while it is open. Android's sync service and boot receiver check the same file.
fn background_off_path() -> std::path::PathBuf {
    crate::util::get_data_dir().join("background-off")
}

/// Whether Syncative keeps syncing on Android after leaving it.
pub fn background_enabled() -> bool {
    !background_off_path().exists()
}

/// Switch "Run in background" and start or stop the sync service accordingly.
pub fn set_background(enabled: bool) -> io::Result<()> {
    let path = background_off_path();
    if enabled {
        match std::fs::remove_file(&path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    } else {
        std::fs::write(&path, "")?;
    }
    #[cfg(target_os = "android")]
    crate::infrastructure::android::run_in_background(enabled);
    Ok(())
}

/// Whether Android leaves Syncative out of battery optimization; always elsewhere.
pub fn background_allowed() -> bool {
    #[cfg(target_os = "android")]
    return crate::infrastructure::android::ignores_battery_optimizations();
    #[cfg(not(target_os = "android"))]
    true
}

/// Opens Android's question whether Syncative may always run in the background.
pub fn allow_background() {
    #[cfg(target_os = "android")]
    crate::infrastructure::android::ask_to_ignore_battery_optimizations();
}

/// Whether "Adaptive sync intervals" is on.
pub fn adaptive_intervals() -> bool {
    PowerSettings::load(&crate::util::get_data_dir()).adaptive_intervals
}

/// Hands [`current_cadence`] and [`adaptive_intervals`] to the engine, if it runs yet, after the settings or the conditions changed; the engine reads them itself when it starts.
pub fn apply() {
    let cadence = current_cadence();
    if let Some(engine) = crate::engine::get() {
        engine.send(crate::engine::Command::Cadence(cadence));
        engine.send(crate::engine::Command::AdaptiveIntervals(
            adaptive_intervals(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_stretch_or_hold_with_the_screen_off_and_charging_lifts_them() {
        let on = Conditions::default();
        let off = Conditions {
            screen_off: true,
            ..on
        };
        assert_eq!(PowerMode::SyncSpeed.cadence(off), Cadence::Full);
        assert_eq!(PowerMode::Balanced.cadence(on), Cadence::Full);
        assert_eq!(
            PowerMode::Balanced.cadence(off),
            Cadence::AtMost(SCREEN_OFF_FLOOR)
        );
        assert_eq!(
            PowerMode::Balanced.cadence(Conditions {
                battery_saver: true,
                ..off
            }),
            Cadence::Held
        );
        assert_eq!(
            PowerMode::PowerSave.cadence(on),
            Cadence::AtMost(POWER_SAVE_FLOOR)
        );
        assert_eq!(PowerMode::PowerSave.cadence(off), Cadence::Held);
        assert_eq!(
            PowerMode::PowerSave.cadence(Conditions {
                charging: true,
                ..off
            }),
            Cadence::Full
        );
    }

    #[test]
    fn a_metered_network_holds_syncing_only_when_chosen_even_while_charging() {
        let metered = Conditions {
            metered: true,
            charging: true,
            ..Conditions::default()
        };
        let everywhere = PowerSettings {
            mode: PowerMode::SyncSpeed,
            ..PowerSettings::default()
        };
        assert_eq!(everywhere.cadence(metered), Cadence::Full);
        let unmetered_only = PowerSettings {
            sync_metered: false,
            ..everywhere
        };
        assert_eq!(unmetered_only.cadence(metered), Cadence::HeldOnMetered);
        assert_eq!(
            unmetered_only.cadence(Conditions {
                metered: false,
                ..metered
            }),
            Cadence::Full
        );
    }

    #[test]
    fn older_files_without_the_metered_choice_sync_on_metered_networks() {
        assert!(PowerSettings::parse("mode=balanced\nasked_battery=yes\n").sync_metered);
    }

    #[test]
    fn older_files_get_adaptive_intervals() {
        assert!(PowerSettings::parse("mode=balanced\n").adaptive_intervals);
    }

    #[test]
    fn missing_file_is_balanced_and_saved_settings_load_back() {
        let dir = std::env::temp_dir().join(format!("syncative-power-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(PowerSettings::load(&dir), PowerSettings::default());
        let chosen = PowerSettings {
            mode: PowerMode::PowerSave,
            sync_metered: false,
            asked_battery: true,
            adaptive_intervals: false,
        };
        chosen.save(&dir).unwrap();
        assert_eq!(PowerSettings::load(&dir), chosen);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
