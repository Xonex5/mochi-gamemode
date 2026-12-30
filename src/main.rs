//! Game mode: while a game runs, do not disturb, the performance power
//! profile and keep awake are on, and for the games that ask, the
//! crosshair. When the last game closes, each goes back to what it was.
//!
//! The values belong to other modules: notifications, power and the
//! crosshair plugin. This plugin reads them from their published state and
//! changes them with their actions, and skips a module that isn't enabled.
//!
//! - `detect` says which games run, from windows and from `/proc`.
//! - `machine` decides what to turn on and what to put back. It does no
//!   I/O, and its tests are where the restoring is proven.
//! - `store` keeps what must survive a restart, and says where and why.
//! - This file does the talking: mochid's events in, calls out.
//!
//! Games are looked for when the compositor says something changed, a
//! focus or a workspace, and when a game's process ends, which a pidfd
//! reports. There is no timer, except for a game known only by a window
//! with no process to wait on: every 30 seconds while it's there.

mod detect;
mod machine;
mod store;

use std::collections::{BTreeMap, HashMap};
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::Duration;

use mochi_sdk::{
    Area, BubbleId, BubbleSpec, CallError, ModuleCommand, ModuleCtx, ModuleEvent, Value, json,
};
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::detect::{Found, Library, Rules, Window};
use crate::machine::{Config, Effect, Failure, Machine, Overrides, Setting, Status, Wants};
use crate::store::Store;

/// How long after the compositor's change the games are looked for: a
/// burst of changes, like going through workspaces, makes one look.
const LOOK_DELAY: Duration = Duration::from_millis(250);
/// The same after a game's process ended, for the rest of it to go.
const EXIT_DELAY: Duration = Duration::from_millis(150);
/// How often to look while a game has no process to wait on.
const BLIND_LOOK: Duration = Duration::from_secs(30);
/// How long the compositor has to list its windows.
const WINDOWS_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a module has to answer a call.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the card's title can be, in characters: a JSON view doesn't cut
/// long text, and a game known by its window can have a long title.
const TITLE_CHARS: usize = 44;
/// How long values saved before the last boot wait for their module.
const STALE_MS: u64 = 30_000;

fn main() -> std::process::ExitCode {
    mochi_sdk::run(|ctx| async move {
        let Some(lasting) = store::lasting_path() else {
            return Err(
                "neither XDG_STATE_HOME nor HOME is set: nowhere to keep what game mode changed"
                    .into(),
            );
        };
        let places = Places {
            lasting,
            proc: PathBuf::from("/proc"),
            hyprland: detect::hyprland_socket(),
            library: Library::usual(),
            boot: store::boot_id(),
        };
        run(ctx, places).await
    })
}

/// Where the plugin looks and writes; tests point these at their own.
struct Places {
    lasting: PathBuf,
    proc: PathBuf,
    hyprland: Option<PathBuf>,
    library: Library,
    boot: String,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    dnd: bool,
    performance: bool,
    awake: bool,
    crosshair: bool,
    grace_seconds: u64,
    bubble: bool,
    include: Vec<String>,
    exclude: Vec<String>,
    games: BTreeMap<String, GameSettings>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dnd: true,
            performance: true,
            awake: true,
            crosshair: false,
            grace_seconds: 5,
            bubble: true,
            include: Vec::new(),
            exclude: Vec::new(),
            games: BTreeMap::new(),
        }
    }
}

/// A `[module.gamemode.games.<key>]` table.
#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct GameSettings {
    dnd: Option<bool>,
    performance: Option<bool>,
    awake: Option<bool>,
    crosshair: Option<bool>,
}

impl Settings {
    fn config(&self) -> Config {
        Config {
            defaults: Wants {
                dnd: self.dnd,
                performance: self.performance,
                awake: self.awake,
                crosshair: self.crosshair,
            },
            games: self
                .games
                .iter()
                .map(|(key, game)| {
                    let overrides = Overrides {
                        dnd: game.dnd,
                        performance: game.performance,
                        awake: game.awake,
                        crosshair: game.crosshair,
                    };
                    (key.trim().to_lowercase(), overrides)
                })
                .collect(),
            grace_ms: self.grace_seconds.saturating_mul(1000),
        }
    }

    /// A game with a table of its own is a game: its key counts as a
    /// window class too.
    fn rules(&self) -> Rules {
        Rules::new(self.include.iter().chain(self.games.keys()), &self.exclude)
    }
}

/// How a setting reads on the card and in `status`.
fn label(setting: Setting) -> &'static str {
    match setting {
        Setting::Dnd => "Do not disturb",
        Setting::Performance => "Performance",
        Setting::Awake => "Keep awake",
        Setting::Crosshair => "Crosshair",
    }
}

/// The module's value for `setting` in its published state, as the machine
/// reads values: `on`, `off`, or a power profile's name. `None` when the
/// module stopped, or can't do what game mode would ask.
fn value_in(setting: Setting, state: &Value) -> Option<String> {
    let switch = |key: &str| {
        state[key]
            .as_bool()
            .map(|on| if on { "on" } else { "off" }.to_owned())
    };
    match setting {
        Setting::Dnd => switch("dnd"),
        Setting::Awake => switch("awake"),
        Setting::Crosshair => switch("visible"),
        // Without the profiles service there is no profile, and a machine
        // may not have a performance one.
        Setting::Performance => {
            let offered = state["profiles"]
                .as_array()
                .is_some_and(|profiles| profiles.iter().any(|name| name == setting.target()));
            state["profile"]
                .as_str()
                .filter(|_| offered)
                .map(str::to_owned)
        }
    }
}

/// The settings a module's state speaks for.
fn settings_of(module: &str) -> &'static [Setting] {
    match module {
        "notifications" => &[Setting::Dnd],
        "power" => &[Setting::Performance, Setting::Awake],
        "crosshair" => &[Setting::Crosshair],
        _ => &[],
    }
}

/// The action that sets `setting` to `value`.
fn action(setting: Setting, value: &str) -> (&'static str, &'static str, Vec<&str>) {
    match setting {
        Setting::Dnd => ("notifications", "dnd", vec![value]),
        Setting::Awake => ("power", "awake", vec![value]),
        Setting::Performance => ("power", "profile", vec![value]),
        Setting::Crosshair if value == "on" => ("crosshair", "show", Vec::new()),
        Setting::Crosshair => ("crosshair", "hide", Vec::new()),
    }
}

/// A handle that turns readable when process `pid` ends.
fn pidfd(pid: i32) -> Option<tokio::io::unix::AsyncFd<OwnedFd>> {
    // SAFETY: pidfd_open takes a pid and flags, and returns a new file
    // descriptor or -1; nothing else owns the descriptor it returns.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    let fd = i32::try_from(fd).ok().filter(|fd| *fd >= 0)?;
    // SAFETY: as above, `fd` is open and ours alone.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: an `OwnedFd` is one open descriptor from its making to its
    // drop, which is all the registration needs.
    unsafe {
        tokio::io::unix::AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE).ok()
    }
}

type Answer = (Setting, Result<(), Failure>);

struct App {
    machine: Machine,
    store: Store,
    rules: Rules,
    places: Places,
    show_bubble: bool,
    started: Instant,
    answers: mpsc::UnboundedSender<Answer>,
    exits: mpsc::UnboundedSender<()>,
    /// The game processes waited on, by pid.
    watched: HashMap<i32, JoinHandle<()>>,
    /// Some game has no process to wait on.
    blind: bool,
    /// When to look for games next.
    look_at: Option<Instant>,
    /// The machine's deadline didn't move after its tick, which shouldn't
    /// happen: not before this, so a mistake there can't spin the loop.
    hold_until: Option<Instant>,
    /// The last windows the compositor listed, for when it doesn't answer.
    windows: Vec<Window>,
    /// The best name found for each game, with how good: Steam's or a
    /// known one, then a window title, then the key.
    names: HashMap<String, (u8, String)>,
    published: Value,
    /// The bubble while it shows, with its tooltip.
    bubble: Option<(BubbleId, String)>,
}

impl App {
    fn now(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// The moment the machine calls `ms`, and a millisecond: `now` rounds
    /// down, and must have reached `ms` by then.
    fn at(&self, ms: u64) -> Instant {
        self.started + Duration::from_millis(ms.saturating_add(1))
    }

    /// Does what the machine asks, in its order: the save before the call.
    fn run(&mut self, ctx: &ModuleCtx, effects: Vec<Effect>) {
        let mut unsaved = false;
        for effect in effects {
            match effect {
                Effect::Save => {
                    unsaved = false;
                    if let Err(error) = self.store.save(&self.machine.saved()) {
                        eprintln!("could not save what game mode changed: {error}");
                        unsaved = true;
                    }
                }
                // An original that isn't on disk could be lost: better to
                // leave the value as it is.
                Effect::Call { setting, value } if unsaved && value == setting.target() => {
                    let _ = self.answers.send((setting, Err(Failure::Refused)));
                }
                Effect::Call { setting, value } => {
                    let (module, name, args) = action(setting, &value);
                    let call = ctx.call(module, name, &args);
                    let answers = self.answers.clone();
                    tokio::spawn(async move {
                        let result = match tokio::time::timeout(CALL_TIMEOUT, call).await {
                            Ok(Ok(())) => Ok(()),
                            Ok(Err(CallError::NotEnabled(_))) => Err(Failure::NotEnabled),
                            Ok(Err(error)) => {
                                eprintln!("{module} {name} failed: {error}");
                                Err(Failure::Refused)
                            }
                            Err(_) => {
                                eprintln!("{module} {name} got no answer");
                                Err(Failure::Unknown)
                            }
                        };
                        let _ = answers.send((setting, result));
                    });
                }
            }
        }
    }

    /// Every window, from Hyprland itself when it's there: its list has
    /// hidden workspaces and each window's process. Otherwise the SDK's,
    /// which has neither.
    async fn list_windows(&mut self, ctx: &ModuleCtx) {
        if let Some(socket) = &self.places.hyprland {
            let asked = detect::hyprland_windows(socket);
            if let Ok(Ok(windows)) = tokio::time::timeout(WINDOWS_TIMEOUT, asked).await {
                self.windows = windows;
                return;
            }
        }
        match tokio::time::timeout(WINDOWS_TIMEOUT, ctx.windows()).await {
            Ok(Ok(windows)) => {
                self.windows = windows
                    .into_iter()
                    .map(|window| Window {
                        class: window.app_id,
                        title: window.title,
                        pid: None,
                    })
                    .collect();
            }
            // No compositor that lists windows: processes are all there is.
            Ok(Err(_)) => self.windows.clear(),
            // No answer: go by the last list, and ask again soon.
            Err(_) => self.look_in(WINDOWS_TIMEOUT),
        }
    }

    fn look_in(&mut self, delay: Duration) {
        let at = Instant::now() + delay;
        if self.look_at.is_none_or(|planned| at < planned) {
            self.look_at = Some(at);
        }
    }

    /// Looks for games and tells the machine.
    async fn look(&mut self, ctx: &ModuleCtx) {
        self.look_at = None;
        self.list_windows(ctx).await;
        let processes = detect::processes(&self.places.proc);
        let found = detect::detect(&self.rules, &self.windows, &processes);
        let games: Vec<(String, String)> = found
            .iter()
            .map(|(key, game)| (key.clone(), self.name(key, game)))
            .collect();
        self.watch(&found);
        let effects = self.machine.seen(self.now(), &games);
        self.run(ctx, effects);
        let counted = self.machine.games();
        self.names
            .retain(|key, _| counted.iter().any(|game| game.key == *key));
        if self.blind {
            self.look_in(BLIND_LOOK);
        }
    }

    /// The game's name: Steam's, a known one, its window's title, or its
    /// key. A better one replaces a worse one, never the reverse, so a
    /// title that changes all the time doesn't rename the game.
    fn name(&mut self, key: &str, game: &Found) -> String {
        let steam = game
            .steam
            .as_deref()
            .and_then(|id| self.places.library.name(id));
        let (rank, name) = match (steam.or_else(|| game.name.clone()), &game.title) {
            (Some(name), _) => (2, name),
            (None, Some(title)) => (1, title.clone()),
            (None, None) => match &game.steam {
                Some(id) => (0, format!("Steam app {id}")),
                None => (0, key.to_owned()),
            },
        };
        let best = self
            .names
            .entry(key.to_owned())
            .or_insert_with(|| (rank, name.clone()));
        if rank > best.0 {
            *best = (rank, name);
        }
        best.1.clone()
    }

    /// Waits on the games' processes, so the end of one is an event.
    fn watch(&mut self, found: &BTreeMap<String, Found>) {
        self.watched.retain(|pid, task| {
            let wanted = found.values().any(|game| game.pids.contains(pid));
            if !wanted {
                task.abort();
            }
            wanted && !task.is_finished()
        });
        self.blind = false;
        for game in found.values() {
            for pid in game.pids.iter().take(8) {
                if self.watched.contains_key(pid) {
                    continue;
                }
                let Some(handle) = pidfd(*pid) else {
                    continue;
                };
                let exits = self.exits.clone();
                let task = tokio::spawn(async move {
                    let _ = handle.readable().await;
                    let _ = exits.send(());
                });
                self.watched.insert(*pid, task);
            }
            if !game.pids.iter().any(|pid| self.watched.contains_key(pid)) {
                self.blind = true;
            }
        }
    }

    /// The earlier of the next look and the machine's next deadline.
    fn wake_at(&self) -> Option<Instant> {
        let deadline = self.machine.deadline().map(|ms| {
            let at = self.at(ms);
            self.hold_until.map_or(at, |hold| at.max(hold))
        });
        match (self.look_at, deadline) {
            (Some(look), Some(deadline)) => Some(look.min(deadline)),
            (look, deadline) => look.or(deadline),
        }
    }

    async fn on_time(&mut self, ctx: &ModuleCtx) {
        let look = self.look_at.is_some_and(|at| at <= Instant::now());
        // A game about to stop counting gets one more look: it may be back
        // without the compositor having said a thing.
        let leaving = self.machine.games().iter().any(|game| game.leaving);
        if look || leaving {
            self.look(ctx).await;
        }
        let now = self.now();
        let effects = self.machine.tick(now);
        self.run(ctx, effects);
        let stuck = self.machine.deadline().is_some_and(|ms| ms <= now);
        self.hold_until = stuck.then(|| Instant::now() + Duration::from_secs(1));
    }

    fn on_event(&mut self, ctx: &ModuleCtx, event: ModuleEvent) {
        match event {
            ModuleEvent::State { module, state } => {
                for setting in settings_of(&module) {
                    let value = value_in(*setting, &state);
                    let effects = self.machine.module_state(self.now(), *setting, value);
                    self.run(ctx, effects);
                }
            }
            ModuleEvent::Command(command) => self.on_command(ctx, command),
            ModuleEvent::BubbleClicked(_) => {
                // The card is in the control center.
                drop(tokio::spawn(ctx.call("control-center", "toggle", &[])));
            }
            _ => {}
        }
    }

    fn on_command(&mut self, ctx: &ModuleCtx, command: ModuleCommand) {
        let now = self.now();
        let effects = match command.action.as_str() {
            "status" => return command.answer(Ok(self.status())),
            "on" => self.machine.turn_on(now),
            "off" => self.machine.turn_off(now),
            "auto" => {
                let auto = match command.args.str("state") {
                    Some("on") => true,
                    Some("off") => false,
                    _ => !self.machine.auto(),
                };
                self.machine.set_auto(now, auto)
            }
            other => {
                let message =
                    format!("gamemode has no action {other}: try status, on, off or auto");
                return command.reply(Err(message));
            }
        };
        self.run(ctx, effects);
        command.reply(Ok(()));
    }

    /// What `mochi ipc gamemode status` prints.
    fn status(&self) -> String {
        let games = self.machine.games();
        let on = match (self.machine.active(), self.headline().0.as_str()) {
            (false, _) => "off".to_owned(),
            (true, "On by hand") => "on, by hand".to_owned(),
            (true, games) => format!("on, for {games}"),
        };
        let mut lines = vec![
            format!("Game mode: {on}"),
            format!(
                "Automatic: {}",
                if self.machine.auto() { "on" } else { "off" }
            ),
        ];
        for game in &games {
            let note = match (game.dismissed, game.leaving) {
                (true, _) => ", game mode turned off for it",
                (false, true) => ", closing",
                (false, false) => "",
            };
            lines.push(format!("Game: {} [{}]{note}", game.name, game.key));
        }
        if games.is_empty() {
            lines.push("Game: none".into());
        }
        for setting in Setting::ALL {
            let on = self.machine.is_on(setting);
            let note = match self.machine.status(setting) {
                Status::On if on => "on, by game mode",
                Status::On => "being turned on",
                Status::Kept => "on, as it was before",
                Status::Yours if on => "on, changed by hand: left alone",
                Status::Yours => "off, changed by hand: left alone",
                Status::Waiting => "not available: its module isn't enabled or hasn't said",
                Status::Failed => "its module refused",
                Status::Restoring => "being put back",
                Status::Off if on => "on, not by game mode",
                Status::Off => "off",
            };
            lines.push(format!("{}: {note}", label(setting)));
        }
        lines.join("\n")
    }

    /// The card's two lines.
    fn headline(&self) -> (String, String) {
        let games = self.machine.games();
        let counted: Vec<&str> = games
            .iter()
            .filter(|game| !game.dismissed && self.machine.auto())
            .map(|game| game.name.as_str())
            .collect();
        let auto = match self.machine.auto() {
            true => "Starts with a game",
            false => "Automatic mode is off",
        };
        if self.machine.active() {
            let on: Vec<&str> = Setting::ALL
                .into_iter()
                .filter(|setting| {
                    matches!(self.machine.status(*setting), Status::On | Status::Kept)
                })
                .map(label)
                .collect();
            let title = match counted.as_slice() {
                [] => "On by hand".to_owned(),
                [one] => (*one).to_owned(),
                [first, rest @ ..] => format!("{first} and {} more", rest.len()),
            };
            let detail = match on.is_empty() {
                true => "Nothing to turn on".to_owned(),
                false => sentence(&on),
            };
            return (title, detail);
        }
        match games.first() {
            Some(game) if !self.machine.auto() => (game.name.clone(), auto.to_owned()),
            Some(game) => (game.name.clone(), "Game mode is off for this game".into()),
            None => ("No game running".into(), auto.to_owned()),
        }
    }

    fn view(&self) -> Value {
        let (title, detail) = self.headline();
        let setting = |setting: Setting| {
            json!({
                "on": self.machine.is_on(setting),
                "status": self.machine.status(setting).name(),
            })
        };
        json!({
            "active": self.machine.active(),
            "auto": self.machine.auto(),
            "manual": self.machine.manual(),
            "title": shortened(&title, TITLE_CHARS),
            "detail": detail,
            "games": self.machine.games().iter().map(|game| json!({
                "key": game.key,
                "name": game.name,
                "dismissed": game.dismissed,
            })).collect::<Vec<_>>(),
            "dnd": setting(Setting::Dnd),
            "performance": setting(Setting::Performance),
            "awake": setting(Setting::Awake),
            "crosshair": setting(Setting::Crosshair),
        })
    }

    /// Publishes the state and shows the bubble, when either changed.
    fn publish(&mut self, ctx: &ModuleCtx) {
        let view = self.view();
        if view != self.published {
            ctx.publish_state(view.clone());
            self.published = view;
        }
        let tooltip = (self.show_bubble && self.machine.active()).then(|| {
            let (title, detail) = self.headline();
            format!("Game mode · {title} · {detail}")
        });
        match (tooltip, &self.bubble) {
            // The first one, or a new tooltip: the same key replaces the
            // bubble in place, and an update would change only its payload.
            (Some(tooltip), shown) if shown.as_ref().is_none_or(|(_, old)| *old != tooltip) => {
                let spec = BubbleSpec::new("Bubble")
                    .key("game")
                    .area(Area::Right)
                    .group("status")
                    .order(-2)
                    .tooltip(tooltip.clone());
                self.bubble = Some((ctx.show_bubble(spec), tooltip));
            }
            (None, Some((id, _))) => {
                ctx.hide_bubble(*id);
                self.bubble = None;
            }
            _ => {}
        }
    }
}

/// `text`, cut to `most` characters with an ellipsis when it's longer.
fn shortened(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let kept: String = text.chars().take(most.saturating_sub(1)).collect();
    format!("{}…", kept.trim_end())
}

/// `["Do not disturb", "Performance"]` as "Do not disturb, performance".
fn sentence(labels: &[&str]) -> String {
    let mut text = String::new();
    for (index, label) in labels.iter().enumerate() {
        match index {
            0 => text.push_str(label),
            _ => {
                text.push_str(", ");
                text.push_str(&label.to_lowercase());
            }
        }
    }
    text
}

async fn run(mut ctx: ModuleCtx, places: Places) -> Result<(), mochi_sdk::Error> {
    let settings: Settings = ctx.settings()?;
    let store = Store::new(
        places.lasting.clone(),
        ctx.session_dir().join("session.json"),
        places.boot.clone(),
    );
    let (answers, mut answered) = mpsc::unbounded_channel();
    let (exits, mut exited) = mpsc::unbounded_channel();
    let mut app = App {
        machine: Machine::new(settings.config(), store.load(), 0, STALE_MS),
        store,
        rules: settings.rules(),
        places,
        show_bubble: settings.bubble,
        started: Instant::now(),
        answers,
        exits,
        watched: HashMap::new(),
        blind: false,
        look_at: None,
        hold_until: None,
        windows: Vec::new(),
        names: HashMap::new(),
        published: Value::Null,
        bubble: None,
    };
    let mut compositor = ctx.compositor_changes();
    let mut compositor_open = true;

    app.look(&ctx).await;
    app.publish(&ctx);
    loop {
        let wake_at = app.wake_at();
        tokio::select! {
            event = ctx.next_event() => match event {
                None => return Ok(()),
                Some(event) => app.on_event(&ctx, event),
            },
            changed = compositor.changed(), if compositor_open => match changed {
                Ok(()) => app.look_in(LOOK_DELAY),
                Err(_) => compositor_open = false,
            },
            Some((setting, result)) = answered.recv() => {
                let effects = app.machine.call_done(app.now(), setting, result);
                app.run(&ctx, effects);
            }
            Some(()) = exited.recv() => app.look_in(EXIT_DELAY),
            () = async {
                match wake_at {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => app.on_time(&ctx).await,
        }
        app.publish(&ctx);
    }
}

#[cfg(test)]
mod tests;
