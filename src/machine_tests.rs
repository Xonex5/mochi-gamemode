//! The machine against a pretend desktop: modules that hold values and take
//! calls, a user who changes things by hand, and a disk.

use std::collections::VecDeque;

use super::*;

const GRACE: u64 = 5_000;
const STALE: u64 = 30_000;

use Setting::{Awake, Crosshair, Dnd, Performance};

/// What a module still has to tell the machine.
#[derive(Debug, Clone, PartialEq)]
enum Mail {
    Answer(Setting),
    State(Setting),
}

struct Rig {
    machine: Machine,
    config: Config,
    now: u64,
    /// The modules' real values; `None` for a module that isn't there.
    values: [Option<String>; 4],
    /// Calls sent and not yet taken by their module.
    out: VecDeque<(Setting, String)>,
    /// Calls an earlier run sent: they land, and nobody hears the answer.
    orphans: Vec<(Setting, String)>,
    mail: Vec<Mail>,
    /// Every call sent, as `dnd=on`, until [`Rig::calls`] takes them.
    log: Vec<String>,
    disk: Saved,
}

fn config() -> Config {
    Config {
        defaults: Wants {
            dnd: true,
            performance: true,
            awake: true,
            crosshair: false,
        },
        games: BTreeMap::new(),
        grace_ms: GRACE,
    }
}

impl Rig {
    fn new() -> Self {
        Self::with(config())
    }

    fn with(config: Config) -> Self {
        Self {
            machine: Machine::new(config.clone(), Saved::default(), 0, STALE),
            config,
            now: 0,
            values: [
                Some("off".into()),
                Some("balanced".into()),
                Some("off".into()),
                Some("off".into()),
            ],
            out: VecDeque::new(),
            orphans: Vec::new(),
            mail: Vec::new(),
            log: Vec::new(),
            disk: Saved::default(),
        }
    }

    /// A rig whose modules have all said where they stand, with no game.
    fn started() -> Self {
        let mut rig = Self::new();
        rig.seen(&[]);
        rig.states();
        rig
    }

    fn run(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Save => self.disk = self.machine.saved(),
                Effect::Call { setting, value } => {
                    // The original is on disk before the call that changes
                    // the value goes out, and until the one that puts it
                    // back is answered.
                    assert!(
                        self.disk.held.contains_key(&setting),
                        "{setting:?} was called before it was saved"
                    );
                    self.log.push(format!("{}={value}", setting.name()));
                    self.out.push_back((setting, value));
                }
            }
        }
    }

    fn value(&self, setting: Setting) -> &str {
        self.values[setting.index()].as_deref().unwrap_or("gone")
    }

    fn seen(&mut self, keys: &[&str]) {
        let games: Vec<(String, String)> = keys
            .iter()
            .map(|key| ((*key).to_owned(), format!("Game {key}")))
            .collect();
        let effects = self.machine.seen(self.now, &games);
        self.run(effects);
    }

    fn state(&mut self, setting: Setting) {
        let value = self.values[setting.index()].clone();
        let effects = self.machine.module_state(self.now, setting, value);
        self.run(effects);
    }

    fn states(&mut self) {
        for setting in Setting::ALL {
            self.state(setting);
        }
    }

    /// The module takes the oldest call: its value changes, and the answer
    /// and the new state are on their way.
    fn take(&mut self) -> bool {
        let Some((setting, value)) = self.out.pop_front() else {
            return false;
        };
        self.values[setting.index()] = Some(value);
        self.mail.push(Mail::Answer(setting));
        if !self.mail.contains(&Mail::State(setting)) {
            self.mail.push(Mail::State(setting));
        }
        true
    }

    fn deliver(&mut self, index: usize) {
        match self.mail.remove(index) {
            Mail::Answer(setting) => {
                let effects = self.machine.call_done(self.now, setting, Ok(()));
                self.run(effects);
            }
            Mail::State(setting) => self.state(setting),
        }
    }

    /// Every call lands and every message arrives, answers first.
    fn go(&mut self) {
        loop {
            for (setting, value) in std::mem::take(&mut self.orphans) {
                self.values[setting.index()] = Some(value);
                if !self.mail.contains(&Mail::State(setting)) {
                    self.mail.push(Mail::State(setting));
                }
            }
            if !self.mail.is_empty() {
                self.deliver(0);
            } else if !self.take() {
                return;
            }
        }
    }

    /// Time passes, with a tick at each deadline on the way.
    fn wait(&mut self, ms: u64) {
        let end = self.now + ms;
        while let Some(deadline) = self.machine.deadline().filter(|at| *at <= end) {
            self.now = self.now.max(deadline);
            let effects = self.machine.tick(self.now);
            self.run(effects);
            self.go();
            if self.machine.deadline() == Some(deadline) {
                panic!("the deadline at {deadline} never passes");
            }
        }
        self.now = end;
        let effects = self.machine.tick(self.now);
        self.run(effects);
        self.go();
    }

    /// The user changes a value by hand, and the module says so.
    fn user(&mut self, setting: Setting, value: &str) {
        self.values[setting.index()] = Some(value.to_owned());
        self.state(setting);
    }

    /// The plugin dies and starts again: it knows what's on disk, and the
    /// calls it had out land without it.
    fn restart(&mut self) {
        self.orphans.extend(self.out.drain(..));
        self.mail.clear();
        self.machine = Machine::new(self.config.clone(), self.disk.clone(), self.now, STALE);
    }

    /// mochid starts again: do not disturb and keep awake are off again,
    /// and calls on their way are lost with the modules.
    fn restart_mochid(&mut self) {
        self.out.clear();
        self.restart();
        self.orphans.clear();
        self.values[Dnd.index()] = Some("off".into());
        self.values[Awake.index()] = Some("off".into());
    }

    /// The machine starts again: as mochid, and what's kept until logout
    /// is gone, and what's kept for good is from another boot.
    fn reboot(&mut self) {
        self.disk.manual = false;
        self.disk.dismissed.clear();
        self.disk.left.clear();
        for held in self.disk.held.values_mut() {
            held.stale = true;
        }
        self.restart_mochid();
    }

    fn calls(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    fn status(&self, setting: Setting) -> Status {
        self.machine.status(setting)
    }
}

#[test]
fn a_game_turns_everything_on_and_its_end_puts_it_back() {
    let mut rig = Rig::started();
    assert!(rig.calls().is_empty());

    rig.seen(&["a"]);
    assert!(rig.machine.active());
    assert_eq!(
        rig.calls(),
        ["dnd=on", "performance=performance", "awake=on"]
    );
    rig.go();
    assert_eq!(rig.value(Dnd), "on");
    assert_eq!(rig.value(Performance), "performance");
    assert_eq!(rig.value(Crosshair), "off");
    assert_eq!(rig.status(Dnd), Status::On);
    assert_eq!(rig.status(Crosshair), Status::Off);
    assert_eq!(rig.disk.held[&Performance].original, "balanced");

    // Gone, but within the grace delay: nothing moves.
    rig.seen(&[]);
    rig.wait(GRACE - 1);
    assert!(rig.machine.active());
    assert!(rig.calls().is_empty());

    rig.wait(1);
    assert!(!rig.machine.active());
    assert_eq!(
        rig.calls(),
        ["dnd=off", "performance=balanced", "awake=off"]
    );
    assert_eq!(rig.value(Dnd), "off");
    assert_eq!(rig.value(Performance), "balanced");
    assert_eq!(rig.value(Awake), "off");
    assert!(rig.disk.held.is_empty());
    assert_eq!(rig.machine.deadline(), None);
}

#[test]
fn what_was_on_before_the_game_stays_on_after_it() {
    let mut rig = Rig::new();
    rig.values[Dnd.index()] = Some("on".into());
    rig.values[Performance.index()] = Some("performance".into());
    rig.seen(&[]);
    rig.states();

    rig.seen(&["a"]);
    rig.go();
    assert_eq!(rig.calls(), ["awake=on"]);
    assert_eq!(rig.status(Dnd), Status::Kept);
    assert!(!rig.disk.held.contains_key(&Dnd));

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.calls(), ["awake=off"]);
    assert_eq!(rig.value(Dnd), "on");
    assert_eq!(rig.value(Performance), "performance");
}

#[test]
fn a_value_the_user_turned_off_before_the_game_ends_is_theirs() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.calls();

    rig.user(Dnd, "off");
    assert_eq!(rig.status(Dnd), Status::Yours);
    assert!(rig.calls().is_empty(), "it isn't turned on again");
    assert!(!rig.disk.held.contains_key(&Dnd));
    assert!(rig.disk.left.contains(&Dnd));

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.calls(), ["performance=balanced", "awake=off"]);
    assert_eq!(rig.value(Dnd), "off");
    assert!(rig.disk.left.is_empty());
}

#[test]
fn a_value_the_user_turned_off_then_on_again_stays_on() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.user(Dnd, "off");
    rig.user(Dnd, "on");
    rig.calls();

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.value(Dnd), "on");
    assert_eq!(rig.calls(), ["performance=balanced", "awake=off"]);
}

#[test]
fn a_profile_the_user_picked_during_the_game_stays() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.user(Performance, "power-saver");
    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.value(Performance), "power-saver");
}

#[test]
fn a_value_on_before_the_game_that_the_user_turns_off_isnt_turned_on_again() {
    let mut rig = Rig::new();
    rig.values[Dnd.index()] = Some("on".into());
    rig.seen(&[]);
    rig.states();
    rig.seen(&["a"]);
    rig.go();
    rig.calls();

    rig.user(Dnd, "off");
    assert!(rig.calls().is_empty());
    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.value(Dnd), "off");
}

#[test]
fn a_crash_mid_game_keeps_the_originals() {
    let mut rig = Rig::started();
    rig.values[Performance.index()] = Some("power-saver".into());
    rig.state(Performance);
    rig.seen(&["a"]);
    rig.go();
    rig.calls();

    rig.restart();
    // The game-time values come first, then the game.
    rig.states();
    rig.seen(&["a"]);
    rig.go();
    rig.wait(SETTLE_MS);
    assert!(rig.calls().is_empty(), "nothing is set twice");
    assert_eq!(rig.disk.held[&Performance].original, "power-saver");
    assert_eq!(rig.disk.held[&Dnd].original, "off");
    assert_eq!(rig.status(Dnd), Status::On);

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.value(Performance), "power-saver");
    assert_eq!(rig.value(Dnd), "off");
    assert_eq!(rig.value(Awake), "off");
    assert!(rig.disk.held.is_empty());
}

#[test]
fn a_crash_with_the_calls_still_out_keeps_the_originals() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    // Saved, called, and dead before any module took the call.
    assert_eq!(rig.disk.held.len(), 3);
    rig.restart();
    rig.states();
    rig.seen(&["a"]);
    rig.go();
    rig.wait(SETTLE_MS);
    assert_eq!(rig.value(Dnd), "on");
    assert_eq!(rig.disk.held[&Dnd].original, "off");

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.value(Dnd), "off");
    assert_eq!(rig.value(Performance), "balanced");
    assert!(rig.disk.held.is_empty());
}

#[test]
fn a_crash_after_the_game_closed_puts_things_back_at_the_next_start() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.calls();

    rig.restart();
    rig.seen(&[]);
    assert!(rig.calls().is_empty(), "not before the modules say");
    rig.states();
    rig.go();
    assert_eq!(
        rig.calls(),
        ["dnd=off", "performance=balanced", "awake=off"]
    );
    assert!(rig.disk.held.is_empty());
}

#[test]
fn a_call_from_a_dead_run_landing_late_isnt_left_applied() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    // Dead with `dnd on` out; the game closes before the next start, which
    // sees do not disturb still off.
    rig.restart();
    rig.seen(&[]);
    rig.states();
    assert!(rig.disk.held.contains_key(&Dnd), "kept while it may land");
    rig.go();
    rig.wait(SETTLE_MS);
    assert_eq!(rig.value(Dnd), "off");
    assert_eq!(rig.value(Performance), "balanced");
    assert!(rig.disk.held.is_empty());
}

#[test]
fn mochid_restarting_mid_game_sets_what_it_lost_again() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.calls();

    rig.restart_mochid();
    rig.seen(&["a"]);
    rig.states();
    rig.go();
    assert_eq!(rig.calls(), ["dnd=on", "awake=on"]);
    assert_eq!(rig.disk.held[&Dnd].original, "off");
    assert_eq!(rig.disk.held[&Performance].original, "balanced");

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.value(Dnd), "off");
    assert_eq!(rig.value(Performance), "balanced");
    assert_eq!(rig.value(Awake), "off");
}

#[test]
fn mochid_restarting_mid_game_leaves_what_the_user_changed() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.user(Performance, "balanced");
    rig.calls();

    rig.restart_mochid();
    rig.states();
    rig.seen(&["a"]);
    rig.go();
    assert_eq!(rig.calls(), ["dnd=on", "awake=on"]);
    assert_eq!(rig.status(Performance), Status::Yours);
}

#[test]
fn a_reboot_mid_game_puts_back_what_survived_and_forgets_the_rest() {
    let mut config = config();
    config.defaults.crosshair = true;
    let mut rig = Rig::with(config);
    rig.seen(&[]);
    rig.states();
    rig.seen(&["a"]);
    rig.go();
    rig.calls();
    assert_eq!(rig.disk.held.len(), 4);

    // The profile and the crosshair outlive the reboot; the rest is off.
    rig.reboot();
    rig.seen(&[]);
    rig.states();
    rig.go();
    assert_eq!(rig.calls(), ["performance=balanced", "crosshair=off"]);
    rig.wait(SETTLE_MS);
    assert!(rig.disk.held.is_empty());
    assert_eq!(rig.value(Performance), "balanced");
    assert_eq!(rig.value(Crosshair), "off");

    // Turning do not disturb on later has nothing to do with the game.
    rig.user(Dnd, "on");
    rig.wait(60_000);
    assert!(rig.calls().is_empty());
    assert_eq!(rig.value(Dnd), "on");
}

#[test]
fn after_a_reboot_a_value_whose_module_never_shows_up_is_forgotten() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.calls();

    rig.reboot();
    rig.values[Performance.index()] = None;
    rig.values[Awake.index()] = None;
    rig.seen(&[]);
    rig.state(Dnd);
    rig.wait(STALE - 1);
    assert!(rig.disk.held.contains_key(&Performance));
    rig.wait(1);
    assert!(rig.disk.held.is_empty());

    // The power module coming back weeks later, on performance, is left.
    rig.user(Performance, "performance");
    rig.wait(60_000);
    assert!(rig.calls().is_empty());
}

#[test]
fn without_a_reboot_a_held_value_waits_for_its_module() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.calls();

    rig.restart();
    rig.seen(&[]);
    rig.state(Dnd);
    rig.state(Awake);
    rig.go();
    rig.wait(10 * STALE);
    assert!(rig.disk.held.contains_key(&Performance));
    rig.state(Performance);
    rig.go();
    assert_eq!(rig.value(Performance), "balanced");
    assert!(rig.disk.held.is_empty());
}

#[test]
fn two_games_keep_it_on_until_the_last_closes() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.seen(&["a", "b"]);
    rig.go();
    rig.calls();

    rig.seen(&["b"]);
    rig.wait(GRACE * 3);
    assert!(rig.machine.active());
    assert!(rig.calls().is_empty());

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.calls().len(), 3);
    assert_eq!(rig.value(Dnd), "off");
}

#[test]
fn a_game_that_restarts_within_the_grace_delay_changes_nothing() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.calls();

    for _ in 0..5 {
        rig.seen(&[]);
        rig.wait(GRACE - 1);
        rig.seen(&["a"]);
        rig.wait(GRACE * 2);
    }
    assert!(rig.calls().is_empty());
    assert_eq!(rig.value(Dnd), "on");
}

#[test]
fn a_launcher_that_gives_way_to_its_game_changes_nothing() {
    let mut rig = Rig::started();
    // The launcher, then nothing for a moment, then the game.
    rig.seen(&["launcher"]);
    rig.go();
    rig.calls();
    rig.seen(&[]);
    rig.wait(2_000);
    rig.seen(&["game"]);
    rig.wait(GRACE * 2);
    assert!(rig.calls().is_empty());
    assert!(rig.machine.active());
    assert_eq!(rig.machine.games().len(), 1);
}

#[test]
fn the_game_coming_back_while_things_go_back_turns_them_on_again() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.seen(&[]);
    rig.wait(GRACE - 1);
    rig.calls();

    // The restoring calls are out when the game shows up again.
    rig.now += 1;
    let effects = rig.machine.tick(rig.now);
    rig.run(effects);
    assert_eq!(rig.calls().len(), 3);
    rig.seen(&["a"]);
    assert!(rig.calls().is_empty(), "one call at a time");
    rig.go();
    assert_eq!(
        rig.calls(),
        ["dnd=on", "performance=performance", "awake=on"]
    );
    assert_eq!(rig.disk.held[&Performance].original, "balanced");

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.value(Performance), "balanced");
    assert_eq!(rig.value(Dnd), "off");
}

#[test]
fn each_game_has_its_own_set() {
    let mut config = config();
    config.games.insert(
        "shooter".into(),
        Overrides {
            crosshair: Some(true),
            ..Overrides::default()
        },
    );
    config.games.insert(
        "puzzle".into(),
        Overrides {
            dnd: Some(false),
            performance: Some(false),
            ..Overrides::default()
        },
    );
    let mut rig = Rig::with(config);
    rig.seen(&[]);
    rig.states();

    rig.seen(&["puzzle"]);
    rig.go();
    assert_eq!(rig.calls(), ["awake=on"]);

    rig.seen(&["puzzle", "shooter"]);
    rig.go();
    assert_eq!(
        rig.calls(),
        ["dnd=on", "performance=performance", "crosshair=on"]
    );

    // The shooter closes: what only it wanted goes back, the rest stays.
    rig.seen(&["puzzle"]);
    rig.wait(GRACE);
    assert_eq!(
        rig.calls(),
        ["dnd=off", "performance=balanced", "crosshair=off"]
    );
    assert_eq!(rig.value(Awake), "on");
    assert!(rig.machine.active());

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.calls(), ["awake=off"]);
}

#[test]
fn off_during_a_game_lasts_until_that_game_closes() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.calls();

    let effects = rig.machine.turn_off(rig.now);
    rig.run(effects);
    rig.go();
    assert!(!rig.machine.active());
    assert_eq!(
        rig.calls(),
        ["dnd=off", "performance=balanced", "awake=off"]
    );
    assert!(rig.machine.games()[0].dismissed);

    // Still off after a restart, and while the same game runs.
    rig.restart();
    rig.states();
    rig.seen(&["a"]);
    rig.wait(60_000);
    assert!(!rig.machine.active());
    assert!(rig.calls().is_empty());

    // A second game turns it on; the first closing changes nothing.
    rig.seen(&["a", "b"]);
    rig.go();
    assert!(rig.machine.active());
    assert_eq!(rig.calls().len(), 3);

    // Once both closed, the first one is a game like any other again.
    rig.seen(&[]);
    rig.wait(GRACE);
    rig.calls();
    assert!(rig.disk.dismissed.is_empty());
    rig.seen(&["a"]);
    rig.go();
    assert!(rig.machine.active());
}

#[test]
fn on_by_hand_needs_no_game_and_lasts_until_off() {
    let mut rig = Rig::started();
    let effects = rig.machine.turn_on(rig.now);
    rig.run(effects);
    rig.go();
    assert!(rig.machine.active());
    assert_eq!(
        rig.calls(),
        ["dnd=on", "performance=performance", "awake=on"]
    );
    assert!(rig.disk.manual);

    // A game coming and going doesn't end it.
    rig.seen(&["a"]);
    rig.seen(&[]);
    rig.wait(GRACE * 2);
    assert!(rig.machine.active());
    assert!(rig.calls().is_empty());

    // Nor does a restart.
    rig.restart();
    rig.states();
    rig.seen(&[]);
    rig.wait(SETTLE_MS);
    assert!(rig.machine.active());
    assert!(rig.calls().is_empty());

    let effects = rig.machine.turn_off(rig.now);
    rig.run(effects);
    rig.go();
    assert!(!rig.machine.active());
    assert_eq!(rig.value(Dnd), "off");
    assert_eq!(rig.value(Performance), "balanced");
    assert!(!rig.disk.manual);
}

#[test]
fn on_by_hand_ends_with_the_login_session() {
    let mut rig = Rig::started();
    let effects = rig.machine.turn_on(rig.now);
    rig.run(effects);
    rig.go();
    rig.calls();

    rig.reboot();
    rig.seen(&[]);
    rig.states();
    rig.go();
    assert!(!rig.machine.active());
    assert_eq!(rig.calls(), ["performance=balanced"]);
}

#[test]
fn the_automatic_mode_off_ignores_games() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.calls();

    let effects = rig.machine.set_auto(rig.now, false);
    rig.run(effects);
    rig.go();
    assert!(!rig.machine.active());
    assert_eq!(rig.calls().len(), 3);
    assert!(!rig.disk.auto);

    rig.seen(&["a", "b"]);
    rig.wait(60_000);
    assert!(rig.calls().is_empty());

    // On again with games open: on at once.
    let effects = rig.machine.set_auto(rig.now, true);
    rig.run(effects);
    rig.go();
    assert!(rig.machine.active());
    assert_eq!(rig.calls().len(), 3);
}

#[test]
fn a_module_that_isnt_enabled_is_skipped() {
    let mut rig = Rig::new();
    rig.values[Dnd.index()] = None;
    rig.seen(&[]);
    rig.states();
    rig.seen(&["a"]);
    rig.go();
    assert_eq!(rig.calls(), ["performance=performance", "awake=on"]);
    assert_eq!(rig.status(Dnd), Status::Waiting);

    // It says it's there, then turns out to be gone when called.
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.calls();
    let effects = rig
        .machine
        .call_done(rig.now, Dnd, Err(Failure::NotEnabled));
    rig.run(effects);
    assert!(!rig.disk.held.contains_key(&Dnd));
    assert_eq!(rig.status(Dnd), Status::Waiting);
    rig.out.retain(|(setting, _)| *setting != Dnd);
    rig.go();
    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.calls(), ["performance=balanced", "awake=off"]);
}

#[test]
fn a_module_that_refuses_is_left_alone_for_the_game() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.calls();
    rig.out.retain(|(setting, _)| *setting != Performance);
    let effects = rig
        .machine
        .call_done(rig.now, Performance, Err(Failure::Refused));
    rig.run(effects);
    rig.go();
    assert_eq!(rig.status(Performance), Status::Failed);
    assert!(!rig.disk.held.contains_key(&Performance));

    // Its state changing doesn't make another try.
    rig.state(Performance);
    rig.state(Performance);
    assert!(rig.calls().is_empty());

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.calls(), ["dnd=off", "awake=off"]);
    assert_eq!(rig.value(Performance), "balanced");
}

#[test]
fn a_call_with_no_answer_keeps_the_original_and_goes_by_the_state() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.calls();
    // No answer in time, and the call lands after all.
    let effects = rig.machine.call_done(rig.now, Dnd, Err(Failure::Unknown));
    rig.run(effects);
    assert!(rig.disk.held.contains_key(&Dnd));
    assert!(
        rig.calls().is_empty(),
        "no second call until the state says"
    );
    rig.go();
    assert_eq!(rig.value(Dnd), "on");
    assert_eq!(rig.status(Dnd), Status::On);

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.value(Dnd), "off");
    assert!(rig.disk.held.is_empty());
}

#[test]
fn a_restore_that_fails_is_tried_again_when_the_module_speaks() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.seen(&[]);
    rig.calls();
    rig.now += GRACE;
    let effects = rig.machine.tick(rig.now);
    rig.run(effects);
    assert_eq!(rig.calls().len(), 3);

    rig.out.retain(|(setting, _)| *setting != Performance);
    let effects = rig
        .machine
        .call_done(rig.now, Performance, Err(Failure::Refused));
    rig.run(effects);
    rig.go();
    assert!(rig.calls().is_empty(), "not in a loop");
    assert!(rig.disk.held.contains_key(&Performance));
    assert_eq!(rig.machine.deadline(), None);

    rig.state(Performance);
    rig.go();
    assert_eq!(rig.calls(), ["performance=balanced"]);
    assert!(rig.disk.held.is_empty());
}

#[test]
fn a_state_older_than_the_call_isnt_the_users_change() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.calls();
    // The power module publishes for keep awake before the profile moved.
    rig.state(Performance);
    rig.state(Dnd);
    assert_eq!(rig.status(Performance), Status::On);

    // The answers come before the states.
    while rig.take() {}
    for setting in [Dnd, Performance, Awake] {
        let effects = rig.machine.call_done(rig.now, setting, Ok(()));
        rig.run(effects);
    }
    rig.mail.clear();
    rig.wait(SETTLE_MS - 1);
    assert_eq!(rig.status(Performance), Status::On);
    rig.states();
    assert!(rig.calls().is_empty());

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.value(Performance), "balanced");
    assert_eq!(rig.value(Dnd), "off");
}

#[test]
fn a_value_changed_right_after_our_call_is_the_users() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.calls();
    while rig.take() {}
    // Turned off by hand before the state with our value arrived.
    rig.values[Dnd.index()] = Some("off".into());
    rig.go();
    assert_eq!(rig.status(Dnd), Status::On, "it may still be on its way");
    rig.wait(SETTLE_MS);
    assert_eq!(rig.status(Dnd), Status::Yours);
    assert!(rig.calls().is_empty());

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.value(Dnd), "off");
    assert_eq!(rig.calls(), ["performance=balanced", "awake=off"]);
}

#[test]
fn a_module_that_restarts_mid_game_gets_its_value_again() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.user(Performance, "balanced");
    rig.calls();

    // The power module stops, and comes back with keep awake off.
    for setting in [Performance, Awake] {
        let effects = rig.machine.module_state(rig.now, setting, None);
        rig.run(effects);
    }
    assert!(rig.calls().is_empty());
    rig.values[Awake.index()] = Some("off".into());
    rig.state(Performance);
    rig.state(Awake);
    rig.go();
    assert_eq!(rig.calls(), ["awake=on"]);
    assert_eq!(rig.status(Performance), Status::Yours);

    rig.seen(&[]);
    rig.wait(GRACE);
    assert_eq!(rig.value(Awake), "off");
    assert_eq!(rig.value(Performance), "balanced");
}

#[test]
fn nothing_is_decided_before_the_first_list_of_games() {
    let mut rig = Rig::started();
    rig.seen(&["a"]);
    rig.go();
    rig.calls();

    rig.restart();
    rig.states();
    rig.wait(60_000);
    assert!(rig.calls().is_empty());
    assert_eq!(rig.disk.held.len(), 3);
    let effects = rig.machine.turn_on(rig.now);
    rig.run(effects);
    assert!(rig.calls().is_empty());
}

/// Every order of `count` things.
fn orders(count: usize) -> Vec<Vec<usize>> {
    fn fill(rest: &mut Vec<usize>, order: &mut Vec<usize>, all: &mut Vec<Vec<usize>>) {
        if rest.is_empty() {
            all.push(order.clone());
            return;
        }
        for index in 0..rest.len() {
            let picked = rest.remove(index);
            order.push(picked);
            fill(rest, order, all);
            order.pop();
            rest.insert(index, picked);
        }
    }
    let mut all = Vec::new();
    fill(&mut (0..count).collect(), &mut Vec::new(), &mut all);
    all
}

/// The first list of games and the four modules' states, in `order`.
fn start_in(rig: &mut Rig, order: &[usize], games: &[&str]) {
    for step in order {
        match step {
            0 => rig.seen(games),
            index => rig.state(Setting::ALL[index - 1]),
        }
        // Calls land between two events, or all at the end.
        if order[0].is_multiple_of(2) {
            rig.go();
        }
    }
    rig.go();
    rig.wait(SETTLE_MS);
}

#[test]
fn a_start_with_a_game_open_ends_the_same_in_any_order() {
    for order in orders(5) {
        let mut rig = Rig::new();
        rig.values[Awake.index()] = Some("on".into());
        start_in(&mut rig, &order, &["a"]);
        let mut calls = rig.calls();
        calls.sort();
        assert_eq!(calls, ["dnd=on", "performance=performance"], "{order:?}");
        assert_eq!(rig.status(Awake), Status::Kept, "{order:?}");
        assert_eq!(rig.disk.held[&Performance].original, "balanced");

        rig.seen(&[]);
        rig.wait(GRACE);
        assert_eq!(rig.value(Dnd), "off", "{order:?}");
        assert_eq!(rig.value(Performance), "balanced", "{order:?}");
        assert_eq!(rig.value(Awake), "on", "{order:?}");
    }
}

#[test]
fn a_restart_mid_game_ends_the_same_in_any_order() {
    for order in orders(5) {
        let mut rig = Rig::started();
        rig.seen(&["a"]);
        rig.go();
        rig.user(Awake, "off");
        rig.calls();

        rig.restart();
        start_in(&mut rig, &order, &["a"]);
        assert!(rig.calls().is_empty(), "{order:?}");
        assert_eq!(rig.disk.held.len(), 2, "{order:?}");
        assert_eq!(rig.status(Awake), Status::Yours, "{order:?}");

        rig.seen(&[]);
        rig.wait(GRACE);
        assert_eq!(rig.value(Dnd), "off", "{order:?}");
        assert_eq!(rig.value(Performance), "balanced", "{order:?}");
        assert!(rig.disk.held.is_empty(), "{order:?}");
    }
}

#[test]
fn a_restart_after_the_game_ends_the_same_in_any_order() {
    for order in orders(5) {
        let mut rig = Rig::started();
        rig.seen(&["a"]);
        rig.go();
        rig.calls();

        rig.restart_mochid();
        start_in(&mut rig, &order, &[]);
        assert_eq!(rig.calls(), ["performance=balanced"], "{order:?}");
        assert!(rig.disk.held.is_empty(), "{order:?}");
        assert_eq!(rig.value(Dnd), "off", "{order:?}");
    }
}

/// A small repeatable random source.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }
}

/// What each value would be had game mode never touched it: what the user
/// last picked, or what a restart left.
struct Truth([String; 4]);

fn other_value(dice: &mut Dice, setting: Setting, current: &str) -> String {
    let choices: &[&str] = match setting {
        Performance => &["balanced", "power-saver", "performance"],
        _ => &["off", "on"],
    };
    loop {
        let pick = choices[dice.roll(choices.len() as u64) as usize];
        if pick != current {
            return pick.to_owned();
        }
    }
}

/// Games, restarts, the user's hand and slow modules in any mix: once all
/// is closed, every value is what it would be without game mode, and
/// nothing is left on disk.
#[test]
fn random_runs_always_end_with_everything_put_back() {
    for seed in 1..=400u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut config = config();
        config.games.insert(
            "b".into(),
            Overrides {
                crosshair: Some(true),
                dnd: Some(dice.roll(2) == 0),
                ..Overrides::default()
            },
        );
        let mut rig = Rig::with(config);
        let mut truth = Truth(Setting::ALL.map(|setting| rig.value(setting).to_owned()));
        let mut games: Vec<&str> = Vec::new();
        rig.seen(&[]);
        rig.states();
        let mut trail = Vec::new();

        for _ in 0..60 {
            let step = dice.roll(14);
            trail.push(step);
            match step {
                0 | 1 => {
                    let game = ["a", "b"][dice.roll(2) as usize];
                    match games.iter().position(|open| *open == game) {
                        Some(index) => {
                            games.remove(index);
                        }
                        None => games.push(game),
                    }
                    rig.seen(&games);
                }
                2 | 3 => {
                    // A module takes a call; its answer and state wait.
                    rig.take();
                }
                4 | 5 => {
                    if !rig.mail.is_empty() {
                        let index = dice.roll(rig.mail.len() as u64) as usize;
                        rig.deliver(index);
                    }
                }
                6 | 7 => {
                    rig.go();
                    rig.wait(dice.roll(7_000));
                }
                8 => {
                    // The user's hand, on a value that is at rest.
                    rig.go();
                    rig.wait(SETTLE_MS);
                    let setting = Setting::ALL[dice.roll(4) as usize];
                    let value = other_value(&mut dice, setting, rig.value(setting));
                    truth.0[setting.index()].clone_from(&value);
                    rig.user(setting, &value);
                }
                9 => {
                    let effects = rig.machine.turn_on(rig.now);
                    rig.run(effects);
                }
                10 => {
                    let effects = rig.machine.turn_off(rig.now);
                    rig.run(effects);
                }
                11 => {
                    let auto = !rig.machine.auto();
                    let effects = rig.machine.set_auto(rig.now, auto);
                    rig.run(effects);
                }
                12 => {
                    // The plugin alone restarts, mid-call or not.
                    rig.restart();
                    let order = &orders(5)[dice.roll(120) as usize];
                    for step in order {
                        match step {
                            0 => rig.seen(&games),
                            index => rig.state(Setting::ALL[index - 1]),
                        }
                    }
                }
                _ => {
                    // mochid restarts, or the machine does.
                    if dice.roll(2) == 0 {
                        rig.restart_mochid();
                    } else {
                        rig.reboot();
                        games.clear();
                    }
                    truth.0[Dnd.index()] = "off".into();
                    truth.0[Awake.index()] = "off".into();
                    let order = &orders(5)[dice.roll(120) as usize];
                    for step in order {
                        match step {
                            0 => rig.seen(&games),
                            index => rig.state(Setting::ALL[index - 1]),
                        }
                    }
                }
            }
        }

        // Everything closes.
        rig.seen(&[]);
        let effects = rig.machine.turn_off(rig.now);
        rig.run(effects);
        rig.go();
        rig.wait(GRACE + SETTLE_MS + STALE);

        assert!(!rig.machine.active(), "seed {seed}: {trail:?}");
        assert!(rig.disk.held.is_empty(), "seed {seed}: {trail:?}");
        assert_eq!(rig.machine.saved(), rig.disk, "seed {seed}: {trail:?}");
        assert_eq!(rig.machine.deadline(), None, "seed {seed}: {trail:?}");
        for setting in Setting::ALL {
            assert_eq!(
                rig.value(setting),
                truth.0[setting.index()],
                "seed {seed}, {setting:?}: {trail:?}"
            );
        }
    }
}

/// With a game open and nobody touching anything, what the game wants is
/// on, however the start went.
#[test]
fn random_runs_end_with_the_game_set_on_while_it_runs() {
    for seed in 1..=200u64 {
        let mut dice = Dice(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
        let mut rig = Rig::started();
        let mut open = false;
        for _ in 0..30 {
            match dice.roll(6) {
                0 => {
                    open = !open;
                    rig.seen(if open { &["a"] } else { &[] });
                }
                1 => {
                    rig.take();
                }
                2 => {
                    if !rig.mail.is_empty() {
                        let index = dice.roll(rig.mail.len() as u64) as usize;
                        rig.deliver(index);
                    }
                }
                3 => {
                    rig.go();
                    rig.wait(dice.roll(7_000));
                }
                4 => {
                    rig.restart();
                    rig.states();
                    rig.seen(if open { &["a"] } else { &[] });
                }
                _ => {
                    rig.restart_mochid();
                    rig.seen(if open { &["a"] } else { &[] });
                    rig.states();
                }
            }
        }
        rig.seen(&["a"]);
        rig.go();
        rig.wait(SETTLE_MS * 2);
        assert_eq!(rig.value(Dnd), "on", "seed {seed}");
        assert_eq!(rig.value(Performance), "performance", "seed {seed}");
        assert_eq!(rig.value(Awake), "on", "seed {seed}");
        assert_eq!(rig.disk.held[&Performance].original, "balanced");
    }
}
