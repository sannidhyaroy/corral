//! `corral awake`: runs while Corral is armed and, with `stay_awake = yes`, keeps the machine from suspending, so other
//! devices can keep using the models with the lid closed or the desktop idle.
//!
//! - **On external power, or without a battery:** holds logind's inhibitor for the lid switch, sleep and idle.
//! - **On battery:** one notification, then the inhibitor is released after `battery_grace`, or at once at
//!   `battery_floor` percent or less, so the machine follows its normal rules again (and sleeps if the lid is
//!   closed). The model stays in memory while it sleeps. Power coming back takes the inhibitor again.
//!
//! The inhibitor is a `systemd-inhibit` child process. Stopping Corral, or this process ending for any reason, stops
//! the unit, and systemd ends the child with it, so the inhibitor never outlives Corral.
//!
//! `corral on --awake` or `--no-awake` overrides `stay_awake` for one arming; the choice and what the watcher is
//! doing live in `$XDG_RUNTIME_DIR/corral/`, so `corral status` can show it and nothing survives a reboot.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::config::Config;
use crate::notify;

const CHECK_EVERY: Duration = Duration::from_secs(10);
const POWER_SUPPLIES: &str = "/sys/class/power_supply";
/// This arming's choice, from `corral on --awake` (`yes`) or `--no-awake` (`no`).
const CHOICE_FILE: &str = "awake-choice";
/// What the watcher is doing, for `corral status`.
const STATE_FILE: &str = "awake-state";

/// What the watcher is doing, as `corral status` shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// Holding the inhibitor.
    Awake,
    /// On battery, holding until this time (seconds since the Unix epoch).
    OnBattery { until: u64 },
    /// Not holding it: on battery past the grace period or at the floor.
    MaySleep,
}

/// Corral's folder in the user's runtime directory (in memory, cleared at logout and reboot).
fn runtime_dir() -> Option<PathBuf> {
    env::var_os("XDG_RUNTIME_DIR").map(|dir| PathBuf::from(dir).join("corral"))
}

/// Sets this arming's choice: `Some(true)` stays awake, `Some(false)` doesn't, `None` follows `stay_awake`.
pub fn set_choice(choice: Option<bool>) {
    let Some(dir) = runtime_dir() else { return };
    let path = dir.join(CHOICE_FILE);
    match choice {
        Some(awake) => {
            let _ = fs::create_dir_all(&dir).and_then(|()| fs::write(path, if awake { "yes\n" } else { "no\n" }));
        }
        None => {
            let _ = fs::remove_file(path);
        }
    }
}

/// Whether Corral should keep the machine awake while armed: this arming's choice, or else `stay_awake`.
pub fn wanted(config: &Config) -> bool {
    let choice = runtime_dir().and_then(|dir| fs::read_to_string(dir.join(CHOICE_FILE)).ok());
    match choice.as_deref().map(str::trim) {
        Some("yes") => true,
        Some("no") => false,
        _ => config.stay_awake(),
    }
}

fn write_state(shown: Shown) {
    let Some(dir) = runtime_dir() else { return };
    let text = match shown {
        Shown::Awake => "awake\n".to_owned(),
        Shown::OnBattery { until } => format!("battery {until}\n"),
        Shown::MaySleep => "sleep\n".to_owned(),
    };
    let _ = fs::create_dir_all(&dir).and_then(|()| fs::write(dir.join(STATE_FILE), text));
}

/// Forgets what the watcher was doing, so a stopped watcher never shows as holding.
pub fn clear_state() {
    if let Some(dir) = runtime_dir() {
        let _ = fs::remove_file(dir.join(STATE_FILE));
    }
}

/// What the watcher last said it was doing; none if it isn't keeping the machine awake at all.
pub fn read_state() -> Option<Shown> {
    let text = fs::read_to_string(runtime_dir()?.join(STATE_FILE)).ok()?;
    parse_state(&text)
}

fn parse_state(text: &str) -> Option<Shown> {
    let mut words = text.split_whitespace();
    match (words.next()?, words.next()) {
        ("awake", None) => Some(Shown::Awake),
        ("battery", Some(until)) => until.parse().ok().map(|until| Shown::OnBattery { until }),
        ("sleep", None) => Some(Shown::MaySleep),
        _ => None,
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// What the machine runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Power {
    /// A charger or other external supply is connected.
    pub external: bool,
    /// The battery level in percent; none on a machine without a battery.
    pub battery: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Hold,
    /// On battery, holding until the grace period ends.
    HoldOnBattery,
    Release,
}

/// Whether to keep the machine awake, given the power, how long it has been on battery, and the settings.
pub fn decide(power: Power, on_battery_for: Duration, grace: Duration, floor: u8) -> Decision {
    match power.battery {
        _ if power.external => Decision::Hold,
        None => Decision::Hold,
        Some(level) if level <= floor || on_battery_for >= grace => Decision::Release,
        Some(_) => Decision::HoldOnBattery,
    }
}

/// Reads every power supply the kernel lists: external power is any mains or USB supply that's online; the battery
/// level is the lowest of the batteries present.
pub fn read_power(root: &Path) -> Power {
    let read = |path: &Path| {
        fs::read_to_string(path)
            .map(|text| text.trim().to_owned())
            .unwrap_or_default()
    };
    let mut power = Power {
        external: false,
        battery: None,
    };
    for supply in fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
    {
        match read(&supply.join("type")).as_str() {
            "Mains" | "USB" if read(&supply.join("online")) == "1" => power.external = true,
            "Battery" if read(&supply.join("present")) != "0" => {
                if let Ok(level) = read(&supply.join("capacity")).parse::<u8>() {
                    power.battery = Some(power.battery.map_or(level, |lowest| lowest.min(level)));
                }
            }
            _ => {}
        }
    }
    power
}

/// Takes logind's inhibitor for the lid switch, sleep and idle; held until the child is ended.
fn hold() -> Option<Child> {
    let child = Command::new("systemd-inhibit")
        .args([
            "--what=handle-lid-switch:sleep:idle",
            "--who=Corral",
            "--why=Corral is on and serving models (stay_awake)",
            "--mode=block",
            "sleep",
            "infinity",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn();
    match child {
        Ok(child) => Some(child),
        Err(error) => {
            eprintln!("couldn't take the inhibitor: {error}");
            None
        }
    }
}

fn release(child: &mut Option<Child>) {
    if let Some(mut child) = child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn minutes(duration: Duration) -> String {
    let minutes = duration.as_secs().div_ceil(60);
    if minutes == 1 {
        "1 minute".to_owned()
    } else {
        format!("{minutes} minutes")
    }
}

pub fn run() -> ExitCode {
    clear_state();
    if !wanted(&Config::load()) {
        println!("not keeping the machine awake this time: it follows its normal sleep rules");
        return ExitCode::SUCCESS;
    }
    let mut inhibitor: Option<Child> = None;
    let mut battery_since: Option<Instant> = None;
    let mut last = None;
    loop {
        let config = Config::load();
        let power = read_power(Path::new(POWER_SUPPLIES));
        let on_battery_for = if power.external || power.battery.is_none() {
            battery_since = None;
            Duration::ZERO
        } else {
            battery_since.get_or_insert_with(Instant::now).elapsed()
        };
        let decision = decide(power, on_battery_for, config.battery_grace(), config.battery_floor());

        match decision {
            Decision::Hold | Decision::HoldOnBattery => {
                // A child that ended by itself (killed by hand, logind restarted) is replaced
                if inhibitor
                    .as_mut()
                    .is_none_or(|child| child.try_wait().ok().flatten().is_some())
                {
                    inhibitor = hold();
                }
            }
            Decision::Release => release(&mut inhibitor),
        }

        if last != Some(decision) {
            write_state(match decision {
                Decision::Hold => Shown::Awake,
                Decision::HoldOnBattery => Shown::OnBattery {
                    until: unix_now() + config.battery_grace().saturating_sub(on_battery_for).as_secs(),
                },
                Decision::Release => Shown::MaySleep,
            });
            let level = power.battery.map_or_else(String::new, |level| format!(" ({level}%)"));
            match (last, decision) {
                (None, Decision::Hold) => println!("staying awake while Corral is on"),
                (_, Decision::HoldOnBattery) => {
                    let left = config.battery_grace().saturating_sub(on_battery_for);
                    println!("on battery{level}: staying awake for {} more", minutes(left));
                    notify::send(
                        "Corral is on battery",
                        &format!("The machine may sleep in {} unless power comes back.", minutes(left)),
                    );
                }
                (_, Decision::Release) => {
                    println!("on battery{level}: no longer keeping the machine awake");
                    notify::send(
                        "Corral lets the machine sleep",
                        "It's on battery, so the usual sleep rules apply again. The model stays loaded while it sleeps.",
                    );
                }
                (Some(_), Decision::Hold) => {
                    println!("power is back: staying awake again");
                    if last == Some(Decision::Release) {
                        notify::send("Power is back", "Corral keeps the machine awake again.");
                    }
                }
            }
            last = Some(decision);
        }
        sleep(CHECK_EVERY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRACE: Duration = Duration::from_secs(300);
    const FLOOR: u8 = 20;

    fn power(external: bool, battery: Option<u8>) -> Power {
        Power { external, battery }
    }

    #[test]
    fn external_power_or_no_battery_keeps_it_awake() {
        let long = Duration::from_secs(3600);
        assert_eq!(decide(power(true, Some(5)), long, GRACE, FLOOR), Decision::Hold);
        assert_eq!(decide(power(false, None), long, GRACE, FLOOR), Decision::Hold);
    }

    #[test]
    fn on_battery_it_stays_awake_for_the_grace_period() {
        assert_eq!(
            decide(power(false, Some(80)), Duration::ZERO, GRACE, FLOOR),
            Decision::HoldOnBattery
        );
        assert_eq!(
            decide(power(false, Some(80)), Duration::from_secs(299), GRACE, FLOOR),
            Decision::HoldOnBattery
        );
        assert_eq!(decide(power(false, Some(80)), GRACE, GRACE, FLOOR), Decision::Release);
    }

    #[test]
    fn at_the_floor_it_may_sleep_at_once() {
        assert_eq!(
            decide(power(false, Some(20)), Duration::ZERO, GRACE, FLOOR),
            Decision::Release
        );
        assert_eq!(
            decide(power(false, Some(21)), Duration::ZERO, GRACE, FLOOR),
            Decision::HoldOnBattery
        );
    }

    #[test]
    fn the_state_file_round_trips() {
        assert_eq!(parse_state("awake\n"), Some(Shown::Awake));
        assert_eq!(
            parse_state("battery 1800000000\n"),
            Some(Shown::OnBattery { until: 1_800_000_000 })
        );
        assert_eq!(parse_state("sleep"), Some(Shown::MaySleep));
        assert_eq!(parse_state("battery soon"), None);
        assert_eq!(parse_state(""), None);
    }

    #[test]
    fn reads_power_supplies() {
        let root = std::env::temp_dir().join(format!("corral-power-{}", std::process::id()));
        let supply = |name: &str, files: &[(&str, &str)]| {
            let dir = root.join(name);
            fs::create_dir_all(&dir).unwrap();
            for (file, value) in files {
                fs::write(dir.join(file), format!("{value}\n")).unwrap();
            }
        };
        supply("AC", &[("type", "Mains"), ("online", "0")]);
        supply("BAT0", &[("type", "Battery"), ("present", "1"), ("capacity", "64")]);
        supply("BAT1", &[("type", "Battery"), ("present", "1"), ("capacity", "41")]);
        assert_eq!(read_power(&root), power(false, Some(41)));
        supply("ucsi-source-psy-1", &[("type", "USB"), ("online", "1")]);
        assert_eq!(read_power(&root), power(true, Some(41)));
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(read_power(&root), power(false, None));
    }
}
