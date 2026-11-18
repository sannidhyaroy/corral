use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::Shell;
use corral::config::Config;
use corral::helpers::{self, Helper};
use corral::status::Status;
use corral::{install, keys};
use corral::{router, systemd};

/// Herd and serve your llama.cpp models, on demand and behind one gate.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Arm: open the gate; servers start on their first request and stop after idle
    On {
        /// Also arm these helpers this time (comma-separated)
        #[arg(long, value_delimiter = ',', value_name = "HELPERS")]
        with: Vec<String>,
        /// Leave these helpers out this time (comma-separated)
        #[arg(long, value_delimiter = ',', value_name = "HELPERS")]
        without: Vec<String>,
        /// Keep the machine awake this time (lid closed or idle), whatever `stay_awake` says
        #[arg(long, conflicts_with = "no_awake")]
        awake: bool,
        /// Let the machine sleep as usual this time, whatever `stay_awake` says
        #[arg(long)]
        no_awake: bool,
        /// Keep the machine awake this time, on battery too, until the battery reaches this level (implies --awake)
        #[arg(long, value_name = "PERCENT", conflicts_with = "no_awake")]
        battery_floor: Option<u8>,
    },
    /// Disarm: close the gate and stop anything running
    Off,
    /// Armed or not, what is running, which model is loaded, GPU memory (default)
    #[command(visible_alias = "st")]
    Status {
        /// Print the status as JSON, for scripts and status bars
        #[arg(long, conflicts_with = "watch")]
        json: bool,
        /// Keep the status on screen, redrawn every 2 seconds, until q or Ctrl+C
        #[arg(long, short)]
        watch: bool,
    },
    /// Follow the servers' logs
    #[command(visible_alias = "lg")]
    Logs,
    /// List the presets in models.ini with how each one thinks
    Models,
    /// Print the completion script for a shell
    Completions { shell: Shell },
    /// Install or upgrade Corral: this program, its systemd units and starter settings
    Install {
        /// Show what would change, and change nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove Corral; your settings, certificate and backups stay unless you purge
    Uninstall {
        /// Also remove your settings, certificate and Corral's backups (model files are never touched)
        #[arg(long)]
        purge: bool,
    },
    /// API keys for your other devices
    #[command(subcommand)]
    Key(KeyCommand),
}

#[derive(Subcommand)]
enum KeyCommand {
    /// Make a key for a device; it's shown once
    Add {
        /// A name for the device, such as `phone`
        device: String,
        /// Also allow the router's built-in tools (they act on this machine)
        #[arg(long, value_name = "WHAT", value_parser = ["tools"])]
        allow: Option<String>,
    },
    /// List the devices that have a key
    List,
    /// Give a device's key a new name; the key itself stays the same
    Rename {
        /// The device's current name
        device: String,
        /// Its new name
        new_name: String,
    },
    /// Revoke a device's key; it stops working on its next request
    Revoke {
        /// The device's name
        device: String,
    },
}

fn main() -> ExitCode {
    // Run by systemd, not typed, so these stay out of help and completions
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("guard") => return corral::guard::run(),
        Some("awake") => return corral::awake::run(),
        Some("web") => return corral::web::run(),
        Some("ready") => return ready(&args[2..]),
        _ => {}
    }

    // Rust ignores SIGPIPE, so `corral models | head` would panic on the closed pipe; commands end quietly instead
    // SAFETY: setting a signal's disposition before any threads exist
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    let cli = Cli::parse();
    match cli.command.unwrap_or(Command::Status {
        json: false,
        watch: false,
    }) {
        Command::On {
            with,
            without,
            awake,
            no_awake,
            battery_floor,
        } => {
            let config = Config::load();
            let lowest = config.battery_floor_min();
            match battery_floor {
                Some(floor) if floor > 100 => {
                    eprintln!("corral: --battery-floor is a percentage, 100 at most");
                    return ExitCode::FAILURE;
                }
                Some(floor) if floor < lowest => {
                    eprintln!(
                        "corral: --battery-floor {floor} is below `battery_floor_min` ({lowest}%); letting the machine \
                         sleep that low risks the battery running out while it sleeps"
                    );
                    return ExitCode::FAILURE;
                }
                _ => {}
            }
            let choice = (awake || no_awake || battery_floor.is_some()).then_some(!no_awake);
            on(&config, &with, &without, choice, battery_floor)
        }
        Command::Off => off(),
        Command::Status { json, watch } => status(json, watch),
        Command::Logs => logs(),
        Command::Models => models(),
        Command::Completions { shell } => {
            clap_complete::generate(shell, &mut Cli::command(), "corral", &mut io::stdout());
            ExitCode::SUCCESS
        }
        Command::Install { dry_run } => install(dry_run),
        Command::Uninstall { purge } => uninstall(purge),
        Command::Key(command) => key(command),
    }
}

fn install(dry_run: bool) -> ExitCode {
    let mut completion = Vec::new();
    clap_complete::generate(Shell::Bash, &mut Cli::command(), "corral", &mut completion);
    let places = install::Places::of_this_user();
    let plan = install::plan(&places, completion);
    print!("{}", install::describe(&plan));
    if !plan.blockers.is_empty() {
        return ExitCode::FAILURE;
    }
    if dry_run {
        println!("Nothing was changed (--dry-run).");
        return ExitCode::SUCCESS;
    }
    if plan.actions.iter().all(|action| action.change == install::Change::Keep) {
        println!("Corral is already up to date.");
        return ExitCode::SUCCESS;
    }

    print!("Go ahead? [y/N] ");
    let _ = io::Write::flush(&mut io::stdout());
    let mut answer = String::new();
    let _ = io::stdin().read_line(&mut answer);
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        println!("Nothing was changed.");
        return ExitCode::SUCCESS;
    }

    match install::apply(&plan, &places, install::Purpose::Install) {
        Ok(backups) => {
            println!("Corral is installed.");
            if let Some(backups) = backups {
                println!("  Replaced files are backed up in {}", backups.display());
            }
            let [armed] = systemd::active(&[systemd::TARGET])[..] else {
                unreachable!("systemd::active returns one state per unit")
            };
            if armed {
                println!("  Corral is armed with the programs from before; `corral off && corral on` switches.");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("corral install: {error}");
            eprintln!(
                "Files changed before this point are backed up in {}",
                places.data.join("backups").display()
            );
            ExitCode::FAILURE
        }
    }
}

fn on(
    config: &Config,
    with: &[String],
    without: &[String],
    awake_choice: Option<bool>,
    battery_floor: Option<u8>,
) -> ExitCode {
    let (helpers, problems) = helpers::load();
    for problem in &problems {
        eprintln!("corral: helpers.ini {problem}");
    }
    let chosen = match helpers::choose(&helpers, with, without) {
        Ok(chosen) => chosen,
        Err(error) => {
            eprintln!("corral: {error}");
            return ExitCode::FAILURE;
        }
    };

    // A loaded preset that needs the whole GPU keeps yielding helpers out
    let exclusive = config.list("exclusive");
    let blocker = router::active_models(config.router_port())
        .unwrap_or_default()
        .into_iter()
        .find(|model| exclusive.contains(&model.id));
    let (armed, held_back): (Vec<&Helper>, Vec<&Helper>) = chosen
        .into_iter()
        .partition(|helper| blocker.is_none() || !helper.yields);

    // Arming states the whole setup, so helpers not chosen this time are closed
    let installed = systemd::corral_units();
    let is_installed = |unit: &String| installed.contains(unit);
    let mut start = vec![systemd::TARGET.to_owned()];
    start.extend(armed.iter().map(|helper| helper.socket_unit()).filter(is_installed));
    let stop: Vec<String> = helpers
        .iter()
        .filter(|helper| !armed.iter().any(|a| a.name == helper.name))
        .flat_map(Helper::units)
        .filter(is_installed)
        .collect();
    // Arming states the whole setup: without --awake, --no-awake or --battery-floor, the settings decide again
    corral::awake::set_choice(awake_choice, battery_floor);
    if let Err(error) = systemd::start(&start) {
        eprintln!("corral: couldn't arm: {error}");
        return ExitCode::FAILURE;
    }
    // Restarted so the choice applies even when Corral was already armed
    if is_installed(&systemd::AWAKE.to_owned())
        && let Err(error) = systemd::restart(&[systemd::AWAKE])
    {
        eprintln!("corral: couldn't start staying awake: {error}");
    }
    if !stop.is_empty()
        && let Err(error) = systemd::stop(&stop)
    {
        eprintln!("corral: couldn't close a helper: {error}");
    }

    let gate = format!("http://ai.localhost:{}", config.gate_port());
    println!("Corral armed. Models start on their first request and stop after idle.");
    println!("  Web UI:  {}", config.web_address());
    println!("  API:     {gate}/v1");
    let awake = match awake_choice {
        _ if !is_installed(&systemd::AWAKE.to_owned()) => "can't keep the machine awake yet (run corral install)",
        Some(true) => "keeps the machine awake this time, lid closed or idle",
        Some(false) => "the machine sleeps as usual this time",
        None if config.stay_awake() => "keeps the machine awake, lid closed or idle (stay_awake)",
        None => "the machine sleeps as usual (corral on --awake keeps it awake)",
    };
    println!("  Awake:   {awake}");
    for helper in &helpers {
        let line = if armed.iter().any(|a| a.name == helper.name) {
            if is_installed(&helper.socket_unit()) {
                format!("http://{}.localhost:{}/v1", helper.name, helper.port)
            } else {
                format!("no units yet ({} is missing)", helper.socket_unit())
            }
        } else if held_back.iter().any(|h| h.name == helper.name) {
            let model = blocker.as_ref().map_or("a preset", |model| model.name());
            format!(
                "held back: {model} needs the whole GPU (corral on --with {} once it's unloaded)",
                helper.name
            )
        } else {
            format!("not armed (corral on --with {})", helper.name)
        };
        println!("  {:<8} {line}", format!("{}:", helper.name));
    }
    ExitCode::SUCCESS
}

fn off() -> ExitCode {
    // Every unit by name, so systemctl waits until each one's processes are gone; stopping only the target can
    // return while a large model is still exiting. The web front stays, so the gate answers "off" instead of refusing.
    let units: Vec<String> = systemd::corral_units()
        .into_iter()
        .filter(|unit| !unit.starts_with("corral-web."))
        .collect();
    if units.is_empty() {
        eprintln!("corral: no Corral units are installed");
        return ExitCode::FAILURE;
    }
    if let Err(error) = systemd::stop(&units) {
        eprintln!("corral: couldn't disarm: {error}");
        return ExitCode::FAILURE;
    }
    corral::awake::set_choice(None, None);
    corral::awake::clear_state();
    println!("Corral disarmed. Nothing is listening and nothing will start.");
    ExitCode::SUCCESS
}

fn models() -> ExitCode {
    let config = Config::load();
    let presets = corral::presets::load();
    if presets.is_empty() {
        println!("No presets in models.ini yet.");
        return ExitCode::SUCCESS;
    }
    let width = presets
        .iter()
        .map(|preset| preset.id.chars().count())
        .max()
        .unwrap_or(0);
    let alias_width = presets
        .iter()
        .map(|preset| preset.alias.as_deref().map_or(0, |alias| alias.chars().count()))
        .max()
        .unwrap_or(0);
    for preset in &presets {
        let mut thinking = preset.abilities(&config).map_or_else(
            |error| format!("? ({error})"),
            |abilities| abilities.describe().to_owned(),
        );
        if let Some(levels) = preset.effort_levels(&config) {
            thinking = format!("{thinking}: {}", levels.join(", "));
            if preset.template_names_none_of(&levels) {
                thinking.push_str(" (none of them appear in the model's template: check `effort-levels`)");
            }
        }
        let alias = preset.alias.as_deref().unwrap_or("");
        let pad = |text: &str, columns: usize| format!("{text}{}", " ".repeat(columns - text.chars().count()));
        println!("  {}  {}  {thinking}", pad(&preset.id, width), pad(alias, alias_width));
    }
    ExitCode::SUCCESS
}

fn logs() -> ExitCode {
    let units = systemd::corral_units();
    if units.is_empty() {
        eprintln!("corral: no Corral units are installed");
        return ExitCode::FAILURE;
    }
    // journalctl can't match a wildcard against user units, so each one is named
    let mut journalctl = std::process::Command::new("journalctl");
    journalctl.args(["--user", "--follow"]);
    for unit in &units {
        journalctl.args(["--unit", unit]);
    }
    // Replaces this process, so Ctrl+C and the exit code are journalctl's own
    let error = journalctl.exec();
    eprintln!("corral: couldn't run journalctl: {error}");
    ExitCode::FAILURE
}

fn key(command: KeyCommand) -> ExitCode {
    match command {
        KeyCommand::Add { device, allow } => match keys::add(&device, allow.is_some()) {
            Ok(key) => {
                println!("{key}");
                println!(
                    "The key for `{device}`. It isn't stored, so copy it now; `corral key revoke {device}` ends it."
                );
                if allow.is_some() {
                    println!("It may use the router's tools, which act on this machine.");
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("corral: {error}");
                ExitCode::FAILURE
            }
        },
        KeyCommand::List => {
            let entries = keys::load();
            if entries.is_empty() {
                println!("No device has a key. `corral key add <device>` makes one.");
            }
            for entry in entries {
                let tools = if entry.allow_tools { "  (tools allowed)" } else { "" };
                println!("{}{tools}", entry.device);
            }
            ExitCode::SUCCESS
        }
        KeyCommand::Rename { device, new_name } => match keys::rename(&device, &new_name) {
            Ok(()) => {
                println!("`{device}` is now `{new_name}`; its key stays the same.");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("corral: {error}");
                ExitCode::FAILURE
            }
        },
        KeyCommand::Revoke { device } => match keys::revoke(&device) {
            Ok(true) => {
                println!("`{device}`'s key is revoked.");
                ExitCode::SUCCESS
            }
            Ok(false) => {
                eprintln!("corral: `{device}` has no key");
                ExitCode::FAILURE
            }
            Err(error) => {
                eprintln!("corral: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

fn uninstall(purge: bool) -> ExitCode {
    let places = install::Places::of_this_user();
    let plan = install::plan_uninstall(&places, purge);
    if plan.actions.is_empty() && plan.folders.is_empty() {
        println!("Corral isn't installed.");
        return ExitCode::SUCCESS;
    }
    print!("{}", install::describe(&plan));
    println!("Model files are never touched.");
    let expected = if purge {
        println!("This removes your settings and certificate for good. Type `purge` to go ahead:");
        "purge"
    } else {
        println!("Type `yes` to uninstall:");
        "yes"
    };
    let mut answer = String::new();
    let _ = io::stdin().read_line(&mut answer);
    if answer.trim() != expected {
        println!("Nothing was changed.");
        return ExitCode::SUCCESS;
    }

    // Stop everything first, so no program runs from a file that's about to go
    let units = systemd::corral_units();
    if !units.is_empty()
        && let Err(error) = systemd::stop(&units)
    {
        eprintln!("corral uninstall: couldn't stop Corral: {error}");
        return ExitCode::FAILURE;
    }
    let purpose = if purge {
        install::Purpose::Purge
    } else {
        install::Purpose::Uninstall
    };
    match install::apply(&plan, &places, purpose) {
        Ok(backups) => {
            println!("Corral is uninstalled.");
            if let Some(backups) = backups {
                println!("  Removed files are backed up in {}", backups.display());
            }
            if !plan.afterwards.is_empty() {
                println!("Left for you:");
                for item in &plan.afterwards {
                    println!("  - {item}");
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("corral uninstall: {error}");
            ExitCode::FAILURE
        }
    }
}

/// `corral ready <port> [--connect]`: waits up to a minute until a server on this machine answers its health check
/// (or, with `--connect`, accepts connections), so systemd reports it started only once it can serve.
fn ready(args: &[String]) -> ExitCode {
    let Some(port) = args.first().and_then(|port| port.parse::<u16>().ok()) else {
        eprintln!("usage: corral ready <port> [--connect]");
        return ExitCode::FAILURE;
    };
    let connect_only = args.iter().any(|arg| arg == "--connect");
    for _ in 0..120 {
        let up = if connect_only {
            std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
        } else {
            corral::http::request(port, "GET", "/health", None, corral::http::SHORT, |_| true)
                .is_ok_and(|status| status == 200)
        };
        if up {
            return ExitCode::SUCCESS;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    eprintln!("corral: nothing answered on port {port} within a minute");
    ExitCode::FAILURE
}

fn status(json: bool, watch: bool) -> ExitCode {
    if json {
        println!("{:#}", Status::gather(&Config::load()).to_json());
        return ExitCode::SUCCESS;
    }
    if !watch {
        print!("{}", rendered_status());
        return ExitCode::SUCCESS;
    }
    // Redraw in place until q or Ctrl+C: clear the screen and start from the top each time, so the page doesn't
    // scroll. The settings are read again on every round, so edits show up without restarting the watch. The last
    // page stays on screen after quitting.
    let keys = KeyReader::new();
    let mut out = io::stdout();
    loop {
        let page = rendered_status();
        let _ = write!(
            out,
            "\x1b[H\x1b[2J{page}\nRedrawn every 2 seconds; q or Ctrl+C to stop.\n"
        );
        let _ = out.flush();
        if keys.quit_within(std::time::Duration::from_secs(2)) {
            return ExitCode::SUCCESS;
        }
    }
}

/// Keys typed during `corral status --watch`, read one at a time without Enter. The terminal's previous mode comes
/// back when this is dropped; Ctrl+C is read as a key rather than a signal, so the program always gets to restore
/// it. Without a terminal on stdin (a pipe, a script), nothing changes and the watch only waits.
struct KeyReader {
    saved: Option<libc::termios>,
}

impl KeyReader {
    fn new() -> Self {
        // SAFETY: isatty, tcgetattr and tcsetattr on stdin, with a termios that tcgetattr fills in before use
        unsafe {
            if libc::isatty(libc::STDIN_FILENO) != 1 {
                return Self { saved: None };
            }
            let mut mode: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &raw mut mode) != 0 {
                return Self { saved: None };
            }
            let saved = mode;
            mode.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
            mode.c_cc[libc::VMIN] = 0;
            mode.c_cc[libc::VTIME] = 0;
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw const mode) != 0 {
                return Self { saved: None };
            }
            Self { saved: Some(saved) }
        }
    }

    /// Waits up to `timeout` for a key: true for q or Ctrl+C. Any other key ends the wait early (an immediate redraw).
    fn quit_within(&self, timeout: std::time::Duration) -> bool {
        if self.saved.is_none() {
            std::thread::sleep(timeout);
            return false;
        }
        let mut stdin = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: one valid pollfd for stdin
        if unsafe { libc::poll(&raw mut stdin, 1, millis) } <= 0 {
            return false;
        }
        let mut key = 0u8;
        // SAFETY: reads at most one byte into a local
        let read = unsafe { libc::read(libc::STDIN_FILENO, (&raw mut key).cast(), 1) };
        read == 1 && matches!(key, b'q' | b'Q' | 3)
    }
}

impl Drop for KeyReader {
    fn drop(&mut self) {
        if let Some(saved) = self.saved {
            // SAFETY: restores the mode tcgetattr saved for stdin
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw const saved);
            }
        }
    }
}

fn rendered_status() -> String {
    let status = Status::gather(&Config::load());
    if corral::look::fancy() {
        status.render_fancy()
    } else {
        status.render_plain()
    }
}
