//! The plugin's conversation, with the test playing mochid and the modules
//! game mode changes: over a socket pair, with a `/proc`, a Steam folder
//! and a state folder of the test's own, and a paused clock.

use std::path::{Path, PathBuf};

use mochi_sdk::protocol::plugin::{CompositorState, FromPlugin, ToPlugin};
use mochi_sdk::protocol::{decode, encode};
use mochi_sdk::{ArgValue, Args};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use super::*;

const TERRARIA: &str = "105600";

/// The folders one test owns, removed when it ends.
struct Desk(PathBuf);

impl Desk {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("gamemode-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let apps = dir.join("Steam/steamapps");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::create_dir_all(dir.join("proc")).unwrap();
        std::fs::write(
            apps.join(format!("appmanifest_{TERRARIA}.acf")),
            "\"AppState\"\n{\n\t\"name\"\t\t\"Terraria\"\n}\n",
        )
        .unwrap();
        Self(dir)
    }

    fn lasting(&self) -> PathBuf {
        self.0.join("state/mochi/gamemode.json")
    }

    fn held(&self) -> Value {
        let text = std::fs::read_to_string(self.lasting()).unwrap_or_default();
        serde_json::from_str::<Value>(&text).unwrap_or_default()["held"].clone()
    }

    /// Steam starts a game: its reaper is in `/proc`.
    fn start_game(&self, pid: u32, app: &str) {
        let process = self.0.join("proc").join(pid.to_string());
        std::fs::create_dir_all(&process).unwrap();
        let line = format!("/steam/ubuntu12_32/reaper\0SteamLaunch\0AppId={app}\0--\0game\0");
        std::fs::write(process.join("cmdline"), line).unwrap();
    }

    fn end_game(&self, pid: u32) {
        std::fs::remove_dir_all(self.0.join("proc").join(pid.to_string())).unwrap();
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// mochid and the modules, as the plugin sees them.
struct Mochid {
    lines: Lines<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    plugin: JoinHandle<Result<(), mochi_sdk::Error>>,
    /// The modules that are enabled, with their state.
    modules: BTreeMap<&'static str, Value>,
    windows: Value,
    /// Every call the plugin made, as `power profile performance`.
    calls: Vec<String>,
    /// What was on disk when each call came.
    held_at_call: Vec<Value>,
    state: Value,
    /// The tooltip of the bubble that shows.
    bubble: Option<String>,
    replies: Vec<(u64, Option<String>, Option<String>)>,
    lasting: PathBuf,
    focus: u32,
}

impl Mochid {
    async fn start(desk: &Desk, settings: Value) -> Self {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (reader, mut writer) = ours.into_split();
        let hello = ToPlugin::Hello {
            api: mochi_sdk::API,
            version: "test".into(),
            module: "gamemode".into(),
            settings,
            data_dir: desk.0.join("data"),
            session_dir: desk.0.join("session"),
            compositor: CompositorState::default(),
        };
        writer.write_all(&encode(&hello).unwrap()).await.unwrap();
        let ctx = ModuleCtx::over(theirs).await.unwrap();
        let places = Places {
            lasting: desk.lasting(),
            proc: desk.0.join("proc"),
            hyprland: None,
            library: Library::new(vec![desk.0.join("Steam")]),
            boot: "boot-1".into(),
        };
        let mut modules = BTreeMap::new();
        modules.insert("notifications", json!({ "dnd": false, "notes": [] }));
        modules.insert(
            "power",
            json!({
                "profiles": ["power-saver", "balanced", "performance"],
                "profile": "balanced",
                "awake": false,
            }),
        );
        modules.insert("crosshair", json!({ "available": true, "visible": false }));
        let mut mochid = Self {
            lines: BufReader::new(reader).lines(),
            writer,
            plugin: tokio::spawn(run(ctx, places)),
            modules,
            windows: json!([]),
            calls: Vec::new(),
            held_at_call: Vec::new(),
            state: Value::Null,
            bubble: None,
            replies: Vec::new(),
            lasting: desk.lasting(),
            focus: 0,
        };
        let line = mochid.lines.next_line().await.unwrap().unwrap();
        let hello: FromPlugin = decode(&line).unwrap();
        assert_eq!(
            hello,
            FromPlugin::Hello {
                api: mochi_sdk::API
            }
        );
        mochid
    }

    async fn send(&mut self, message: ToPlugin) {
        self.writer
            .write_all(&encode(&message).unwrap())
            .await
            .unwrap();
    }

    /// A module publishes its state.
    async fn publish(&mut self, module: &'static str) {
        let state = self.modules.get(module).cloned().unwrap_or_default();
        let module = module.to_owned();
        self.send(ToPlugin::State { module, state }).await;
    }

    async fn publish_all(&mut self) {
        for module in ["notifications", "power", "crosshair"] {
            if self.modules.contains_key(module) {
                self.publish(module).await;
            }
        }
    }

    /// The user changes a module's value by hand.
    async fn set(&mut self, module: &'static str, key: &str, value: Value) {
        self.modules.get_mut(module).unwrap()[key] = value;
        self.publish(module).await;
    }

    /// The compositor says something changed, like the focus.
    async fn change(&mut self) {
        self.focus += 1;
        let state = CompositorState {
            focused_app: Some(format!("app-{}", self.focus)),
            ..CompositorState::default()
        };
        self.send(ToPlugin::Compositor { state }).await;
    }

    async fn command(&mut self, id: u64, action: &str, state: Option<&str>) {
        let args: Args = state
            .map(|state| ("state".to_owned(), ArgValue::String(state.to_owned())))
            .into_iter()
            .collect();
        let action = action.to_owned();
        self.send(ToPlugin::Command { id, action, args }).await;
    }

    /// Runs the conversation until the plugin has said nothing for `quiet`
    /// of its own time: answers its questions, and plays the modules.
    async fn talk(&mut self, quiet: Duration) {
        // Asking for the windows isn't saying something: a plugin that
        // looks now and then would never be quiet.
        let mut until = Instant::now() + quiet;
        while let Ok(line) = tokio::time::timeout_at(until, self.lines.next_line()).await {
            let message: FromPlugin = decode(&line.unwrap().expect("the plugin left")).unwrap();
            if !matches!(message, FromPlugin::Windows { .. }) {
                until = Instant::now() + quiet;
            }
            match message {
                FromPlugin::Windows { id } => {
                    let value = self.windows.clone();
                    let error = None;
                    self.send(ToPlugin::CompositorResult { id, value, error })
                        .await;
                }
                FromPlugin::Call {
                    id,
                    module,
                    action,
                    args,
                } => {
                    self.calls.push(
                        format!("{module} {action} {}", args.join(" "))
                            .trim()
                            .to_owned(),
                    );
                    let text = std::fs::read_to_string(&self.lasting).unwrap_or_default();
                    let saved: Value = serde_json::from_str(&text).unwrap_or_default();
                    self.held_at_call.push(saved["held"].clone());
                    let known = self.modules.keys().find(|name| **name == module).copied();
                    let Some(name) = known else {
                        let error = Some(CallError::NotEnabled(module));
                        let output = None;
                        self.send(ToPlugin::CallResult { id, error, output }).await;
                        continue;
                    };
                    let state = self.modules.get_mut(name).unwrap();
                    match (action.as_str(), args.first().map(String::as_str)) {
                        ("dnd", Some(on)) => state["dnd"] = (on == "on").into(),
                        ("awake", Some(on)) => state["awake"] = (on == "on").into(),
                        ("profile", Some(profile)) => state["profile"] = profile.into(),
                        ("show", None) => state["visible"] = true.into(),
                        ("hide", None) => state["visible"] = false.into(),
                        other => panic!("unexpected call {module} {other:?}"),
                    }
                    self.publish(name).await;
                    let (error, output) = (None, None);
                    self.send(ToPlugin::CallResult { id, error, output }).await;
                }
                FromPlugin::PublishState { state } => self.state = state,
                FromPlugin::ShowBubble { spec, .. } => {
                    assert_eq!(spec.key.as_deref(), Some("game"));
                    self.bubble = spec.tooltip;
                }
                FromPlugin::HideBubble { .. } => self.bubble = None,
                FromPlugin::Reply { id, output, error } => self.replies.push((id, output, error)),
                other => panic!("unexpected message {other:?}"),
            }
        }
    }

    fn take_calls(&mut self) -> Vec<String> {
        let mut calls = std::mem::take(&mut self.calls);
        calls.sort();
        calls
    }

    /// mochid closes the connection, and the plugin ends.
    async fn stop(self) {
        drop(self.writer);
        drop(self.lines);
        self.plugin.await.unwrap().unwrap();
    }
}

const SOON: Duration = Duration::from_millis(900);

fn settings() -> Value {
    json!({
        "grace_seconds": 3,
        "games": { TERRARIA: { "crosshair": true } },
    })
}

#[tokio::test(start_paused = true)]
async fn a_game_turns_things_on_and_closing_it_puts_them_back() {
    let desk = Desk::new("game");
    let mut mochid = Mochid::start(&desk, settings()).await;
    mochid.publish_all().await;
    mochid.talk(SOON).await;
    assert_eq!(mochid.state["active"], false);
    assert_eq!(mochid.state["auto"], true);
    assert_eq!(mochid.state["title"], "No game running");
    assert_eq!(mochid.bubble, None);
    assert!(mochid.calls.is_empty());

    // Terraria starts: a native game, known by Steam's reaper alone.
    desk.start_game(4_000_001, TERRARIA);
    mochid.change().await;
    mochid.talk(SOON).await;
    assert_eq!(
        mochid.take_calls(),
        [
            "crosshair show",
            "notifications dnd on",
            "power awake on",
            "power profile performance"
        ]
    );
    // Each original was on disk before its call went out.
    for (held, key) in mochid
        .held_at_call
        .iter()
        .zip(["dnd", "performance", "awake", "crosshair"])
    {
        assert!(held[key]["original"].is_string(), "{key} in {held}");
    }
    assert_eq!(desk.held()["performance"]["original"], "balanced");
    assert_eq!(mochid.state["active"], true);
    assert_eq!(mochid.state["title"], "Terraria");
    assert_eq!(
        mochid.state["detail"],
        "Do not disturb, performance, keep awake, crosshair"
    );
    assert_eq!(mochid.state["dnd"], json!({ "on": true, "status": "on" }));
    assert_eq!(mochid.state["games"][0]["key"], TERRARIA);
    assert_eq!(
        mochid.bubble.as_deref(),
        Some("Game mode · Terraria · Do not disturb, performance, keep awake, crosshair")
    );

    // The user turns do not disturb off by hand: it stays off.
    mochid.set("notifications", "dnd", false.into()).await;
    mochid.talk(Duration::from_secs(20)).await;
    assert!(mochid.calls.is_empty());
    assert_eq!(
        mochid.state["dnd"],
        json!({ "on": false, "status": "yours" })
    );
    assert_eq!(
        mochid.bubble.as_deref(),
        Some("Game mode · Terraria · Performance, keep awake, crosshair")
    );
    assert_eq!(desk.held()["dnd"], Value::Null);

    // The game closes: nothing for the grace delay, then all but do not
    // disturb goes back.
    desk.end_game(4_000_001);
    mochid.change().await;
    mochid.talk(Duration::from_millis(2_500)).await;
    assert!(mochid.calls.is_empty());
    assert_eq!(mochid.state["active"], true);
    mochid.talk(Duration::from_secs(2)).await;
    assert_eq!(
        mochid.take_calls(),
        [
            "crosshair hide",
            "power awake off",
            "power profile balanced"
        ]
    );
    assert_eq!(mochid.state["active"], false);
    assert_eq!(mochid.bubble, None);
    assert_eq!(desk.held(), json!({}));
    assert_eq!(mochid.modules["power"]["profile"], "balanced");
    mochid.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_restart_mid_game_keeps_the_originals() {
    let desk = Desk::new("restart");
    let mut mochid = Mochid::start(&desk, settings()).await;
    mochid.modules.get_mut("power").unwrap()["profile"] = "power-saver".into();
    mochid.publish_all().await;
    desk.start_game(4_000_002, TERRARIA);
    mochid.change().await;
    mochid.talk(SOON).await;
    assert_eq!(mochid.take_calls().len(), 4);
    let modules = mochid.modules.clone();
    mochid.stop().await;

    // The plugin starts again with the game still open, and the modules
    // say the game-time values.
    let mut mochid = Mochid::start(&desk, settings()).await;
    mochid.modules = modules;
    mochid.publish_all().await;
    mochid.talk(Duration::from_secs(10)).await;
    assert!(mochid.calls.is_empty(), "{:?}", mochid.calls);
    assert_eq!(mochid.state["active"], true);
    assert_eq!(mochid.state["title"], "Terraria");
    assert_eq!(desk.held()["performance"]["original"], "power-saver");

    desk.end_game(4_000_002);
    mochid.change().await;
    mochid.talk(Duration::from_secs(5)).await;
    assert_eq!(
        mochid.take_calls(),
        [
            "crosshair hide",
            "notifications dnd off",
            "power awake off",
            "power profile power-saver"
        ]
    );
    assert_eq!(desk.held(), json!({}));
    mochid.stop().await;
}

#[tokio::test(start_paused = true)]
async fn the_actions_turn_it_on_and_off_by_hand() {
    let desk = Desk::new("actions");
    let mut mochid = Mochid::start(&desk, json!({})).await;
    // The crosshair plugin isn't installed here.
    mochid.modules.remove("crosshair");
    mochid.publish_all().await;

    mochid.command(1, "on", None).await;
    mochid.talk(SOON).await;
    assert_eq!(
        mochid.take_calls(),
        [
            "notifications dnd on",
            "power awake on",
            "power profile performance"
        ]
    );
    assert_eq!(mochid.state["title"], "On by hand");
    assert_eq!(mochid.state["manual"], true);
    assert!(mochid.bubble.is_some());

    mochid.command(2, "status", None).await;
    mochid.talk(SOON).await;
    let status = mochid.replies[1].1.clone().unwrap();
    assert!(status.starts_with("Game mode: on, by hand\n"), "{status}");
    assert!(
        status.contains("Do not disturb: on, by game mode"),
        "{status}"
    );
    assert!(status.contains("Crosshair: off"), "{status}");

    mochid.command(3, "off", None).await;
    mochid.talk(SOON).await;
    assert_eq!(
        mochid.take_calls(),
        [
            "notifications dnd off",
            "power awake off",
            "power profile balanced"
        ]
    );
    assert_eq!(mochid.state["active"], false);

    // With the automatic mode off a game changes nothing, and `off` during
    // a game lasts until it closes.
    mochid.command(4, "auto", Some("off")).await;
    desk.start_game(4_000_003, TERRARIA);
    mochid.change().await;
    mochid.talk(SOON).await;
    assert!(mochid.calls.is_empty());
    assert_eq!(mochid.state["auto"], false);
    assert_eq!(mochid.state["title"], "Terraria");
    assert_eq!(mochid.state["detail"], "Automatic mode is off");

    mochid.command(5, "auto", Some("toggle")).await;
    mochid.talk(SOON).await;
    assert_eq!(mochid.take_calls().len(), 3);
    mochid.command(6, "off", None).await;
    mochid.talk(Duration::from_secs(60)).await;
    assert_eq!(mochid.take_calls().len(), 3);
    assert_eq!(mochid.state["active"], false);
    assert_eq!(mochid.state["detail"], "Game mode is off for this game");

    mochid.command(8, "status", None).await;
    mochid.talk(SOON).await;
    let status = mochid.replies.pop().unwrap().1.unwrap();
    assert!(status.starts_with("Game mode: off\n"), "{status}");
    assert!(
        status.contains("Game: Terraria [105600], game mode turned off for it"),
        "{status}"
    );

    mochid.command(7, "explode", None).await;
    mochid.talk(SOON).await;
    let errors: Vec<bool> = mochid
        .replies
        .iter()
        .map(|reply| reply.2.is_some())
        .collect();
    assert_eq!(errors, [false, false, false, false, false, false, true]);
    assert!(mochid.replies[6].2.as_ref().unwrap().contains("try status"));
    mochid.stop().await;
}

#[tokio::test(start_paused = true)]
async fn windows_count_too_and_a_missing_module_is_skipped() {
    let desk = Desk::new("windows");
    let settings = json!({ "include": ["osu!"], "exclude": ["322170"], "performance": false });
    let mut mochid = Mochid::start(&desk, settings).await;
    // Only notifications is enabled; power answers "not enabled".
    mochid.modules.remove("power");
    mochid.modules.remove("crosshair");
    mochid.publish_all().await;
    mochid.windows = json!([
        { "title": "Geometry Dash", "app_id": "steam_app_322170", "x": 0, "y": 0, "width": 1, "height": 1, "floating": false },
        { "title": "Steam", "app_id": "steam", "x": 0, "y": 0, "width": 1, "height": 1, "floating": false },
    ]);
    mochid.change().await;
    mochid.talk(SOON).await;
    assert_eq!(mochid.state["active"], false);

    mochid.windows = json!([
        { "title": "osu! - a song", "app_id": "osu!", "x": 0, "y": 0, "width": 1, "height": 1, "floating": false },
    ]);
    mochid.change().await;
    mochid.talk(SOON).await;
    assert_eq!(mochid.take_calls(), ["notifications dnd on"]);
    assert_eq!(mochid.state["title"], "osu! - a song");
    assert_eq!(mochid.state["awake"]["status"], "waiting");

    // No process to wait on: the game is looked for now and then, and
    // found gone without the compositor saying so.
    mochid.windows = json!([]);
    mochid.talk(Duration::from_secs(40)).await;
    assert_eq!(mochid.take_calls(), ["notifications dnd off"]);
    assert_eq!(mochid.state["active"], false);
    mochid.stop().await;
}

#[test]
fn the_settings_example_is_the_defaults() {
    let example = include_str!("../settings.toml");
    let mut defaults = serde_json::Map::new();
    let mut section = false;
    for line in example.lines() {
        if line == "[module.gamemode]" {
            section = true;
        }
        let Some((key, value)) = line
            .strip_prefix("# ")
            .and_then(|rest| rest.split_once(" = "))
        else {
            continue;
        };
        if key.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
            let value = match value {
                "{}" => json!({}),
                other => serde_json::from_str(other).unwrap_or_else(|_| panic!("{line}")),
            };
            assert!(
                defaults.insert(key.to_owned(), value).is_none(),
                "{key} twice"
            );
        }
    }
    assert!(section, "the example needs its [module.gamemode] line");
    let listed: Vec<String> = defaults.keys().cloned().collect();
    let parsed: Settings = serde_json::from_value(Value::Object(defaults)).unwrap();
    assert_eq!(parsed, Settings::default());
    // Every setting is in the example.
    let all = [
        "awake",
        "bubble",
        "crosshair",
        "dnd",
        "exclude",
        "games",
        "grace_seconds",
        "include",
        "performance",
    ];
    assert_eq!(listed, all);
}

#[test]
fn a_long_title_is_cut() {
    assert_eq!(shortened("Terraria", 8), "Terraria");
    assert_eq!(shortened("Dead by Daylight", 9), "Dead by…");
    assert_eq!(shortened("éééé", 4), "éééé");
    assert_eq!(shortened("éééé", 3), "éé…");
}

#[test]
fn a_typo_in_a_games_table_is_an_error() {
    let wrong = json!({ "games": { "105600": { "crosshiar": true } } });
    let error = serde_json::from_value::<Settings>(wrong).unwrap_err();
    assert!(error.to_string().contains("crosshiar"), "{error}");
    let fine = json!({ "games": { "Sober": { "performance": false } } });
    let settings: Settings = serde_json::from_value(fine).unwrap();
    assert_eq!(
        settings.config().games["sober"].performance,
        Some(false),
        "keys are matched in lowercase"
    );
}

/// `/proc` and Steam's folder as they are on this machine: nothing here is
/// a game unless one runs, and reading them never fails.
#[test]
fn the_real_proc_reads_without_trouble() {
    let processes = detect::processes(Path::new("/proc"));
    let games = detect::detect(&Rules::default(), &[], &processes);
    for (key, game) in games {
        assert!(!game.pids.is_empty(), "{key}");
    }
}

/// Hyprland's own list, read only, when the session is Hyprland's: every
/// window has a class or a title, and a process.
#[tokio::test]
async fn hyprland_lists_its_windows_when_it_runs() {
    let Some(socket) = detect::hyprland_socket() else {
        return;
    };
    let windows = detect::hyprland_windows(&socket).await.unwrap();
    for window in &windows {
        assert!(window.pid.is_some(), "{window:?}");
    }
    // Whatever is open, none of it is a game by mistake: a game here has
    // a window class that says so.
    let games = detect::detect(&Rules::default(), &windows, &[]);
    for key in games.keys() {
        assert!(
            key.bytes().all(|byte| byte.is_ascii_digit())
                || ["sober", "minecraft"].contains(&key.as_str())
                || key.starts_with("steam_app_"),
            "{key}"
        );
    }
}

/// With nowhere to write the originals, nothing is changed.
#[tokio::test(start_paused = true)]
async fn nothing_is_turned_on_when_the_original_cant_be_saved() {
    let desk = Desk::new("unsaved");
    // A file where the state folder should be.
    std::fs::write(desk.0.join("state"), "").unwrap();
    let mut mochid = Mochid::start(&desk, json!({})).await;
    mochid.publish_all().await;
    desk.start_game(4_000_004, TERRARIA);
    mochid.change().await;
    mochid.talk(SOON).await;
    assert!(mochid.calls.is_empty(), "{:?}", mochid.calls);
    assert_eq!(mochid.state["active"], true);
    assert_eq!(mochid.state["dnd"]["status"], "failed");
    assert_eq!(mochid.modules["notifications"]["dnd"], false);
    mochid.stop().await;
}
