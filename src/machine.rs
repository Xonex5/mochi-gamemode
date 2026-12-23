//! When game mode is on, what it changes, and what it puts back: the whole
//! decision, with no I/O. The caller feeds it what happened, with the time,
//! and runs the [`Effect`]s it returns in order.
//!
//! Each of the four things game mode changes has a slot:
//!
//! - free: nothing of ours;
//! - held: we changed it, and `original` is what to put back;
//! - left: wanted, but not ours, because it was on already, the user changed
//!   it during the game, or the module refused.
//!
//! A slot is only held when the value wasn't the target already, so a value
//! that was on before the game is never turned off after it. A held value
//! goes back only while it still is what we set: once the user changes it,
//! the slot is theirs for the rest of the game. A change is saved before the
//! call that makes it goes out, so a crash never loses an original.
//!
//! Other modules' state and the answers to calls come in no fixed order, and
//! mochid only keeps the latest state. So a slot does one call at a time,
//! and after the answer waits for the state to show the value, for at most
//! [`SETTLE_MS`], before it reads anything into what the state says.

use std::collections::{BTreeMap, BTreeSet};

/// How long after a call's answer the module's state may still show the old
/// value before that counts as someone else's change.
pub const SETTLE_MS: u64 = 2_000;

/// One thing game mode turns on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Setting {
    Dnd,
    Performance,
    Awake,
    Crosshair,
}

impl Setting {
    pub const ALL: [Setting; 4] = [
        Setting::Dnd,
        Setting::Performance,
        Setting::Awake,
        Setting::Crosshair,
    ];

    /// Its key in the settings, the saved files and the published state.
    pub fn name(self) -> &'static str {
        match self {
            Setting::Dnd => "dnd",
            Setting::Performance => "performance",
            Setting::Awake => "awake",
            Setting::Crosshair => "crosshair",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|setting| setting.name() == name)
    }

    /// The value game mode sets: `on`, or the power profile's name.
    pub fn target(self) -> &'static str {
        match self {
            Setting::Performance => "performance",
            _ => "on",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// Which settings a game, or the default set, turns on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Wants {
    pub dnd: bool,
    pub performance: bool,
    pub awake: bool,
    pub crosshair: bool,
}

impl Wants {
    pub fn get(self, setting: Setting) -> bool {
        match setting {
            Setting::Dnd => self.dnd,
            Setting::Performance => self.performance,
            Setting::Awake => self.awake,
            Setting::Crosshair => self.crosshair,
        }
    }

    fn or(self, other: Wants) -> Wants {
        Wants {
            dnd: self.dnd || other.dnd,
            performance: self.performance || other.performance,
            awake: self.awake || other.awake,
            crosshair: self.crosshair || other.crosshair,
        }
    }
}

/// One game's table: what it changes in the default set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Overrides {
    pub dnd: Option<bool>,
    pub performance: Option<bool>,
    pub awake: Option<bool>,
    pub crosshair: Option<bool>,
}

impl Overrides {
    fn over(self, defaults: Wants) -> Wants {
        Wants {
            dnd: self.dnd.unwrap_or(defaults.dnd),
            performance: self.performance.unwrap_or(defaults.performance),
            awake: self.awake.unwrap_or(defaults.awake),
            crosshair: self.crosshair.unwrap_or(defaults.crosshair),
        }
    }
}

/// What the user's settings say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub defaults: Wants,
    /// By game key, lowercase.
    pub games: BTreeMap<String, Overrides>,
    /// How long a game that went away still counts as running.
    pub grace_ms: u64,
}

impl Config {
    fn wants(&self, key: &str) -> Wants {
        self.games
            .get(key)
            .map_or(self.defaults, |game| game.over(self.defaults))
    }
}

/// A value game mode changed, as it's kept on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldSaved {
    /// What it was before, to put back.
    pub original: String,
    /// Saved before the last boot. The value may not have survived it, so
    /// the slot is dropped when the module's state doesn't come in time.
    pub stale: bool,
}

/// Everything the machine needs back after a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// The automatic mode, a preference: kept for good.
    pub auto: bool,
    /// The values we changed: kept for good, since do not disturb aside they
    /// outlive mochid, and the power profile and the crosshair a reboot.
    pub held: BTreeMap<Setting, HeldSaved>,
    /// On by hand: kept until logout.
    pub manual: bool,
    /// The games `off` turned game mode off for: kept until logout.
    pub dismissed: BTreeSet<String>,
    /// The settings the user changed during this game: kept until logout.
    pub left: BTreeSet<Setting>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            auto: true,
            held: BTreeMap::new(),
            manual: false,
            dismissed: BTreeSet::new(),
            left: BTreeSet::new(),
        }
    }
}

/// What the caller does for the machine, in the order given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Write [`Machine::saved`] to disk, before the effects after it.
    Save,
    /// Set `setting` to `value` through its module, and report the answer
    /// with [`Machine::call_done`].
    Call { setting: Setting, value: String },
}

/// Why a call didn't work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The module isn't enabled.
    NotEnabled,
    /// The module answered with an error: nothing changed.
    Refused,
    /// No answer came: it may or may not have changed.
    Unknown,
}

/// How a setting stands, for the card and `status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Not wanted now.
    Off,
    /// Turned on by game mode.
    On,
    /// It was on already: game mode leaves it on afterwards.
    Kept,
    /// The user changed it during the game: theirs now.
    Yours,
    /// Its module hasn't said where it stands, or isn't enabled.
    Waiting,
    /// Its module refused.
    Failed,
    /// Being put back.
    Restoring,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Off => "off",
            Status::On => "on",
            Status::Kept => "kept",
            Status::Yours => "yours",
            Status::Waiting => "waiting",
            Status::Failed => "failed",
            Status::Restoring => "restoring",
        }
    }
}

/// A game the machine counts as running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameView {
    pub key: String,
    pub name: String,
    /// `off` turned game mode off for it.
    pub dismissed: bool,
    /// Gone, and within the grace delay.
    pub leaving: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Why {
    AlreadyOn,
    UserChoice,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Op {
    /// Putting the original back, rather than setting the target.
    restore: bool,
    /// When the module answered; `None` while the call is out.
    done_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Held {
    original: String,
    /// The state showed our value since the last call, so a different one
    /// now is someone else's doing.
    confirmed: bool,
    op: Option<Op>,
    /// See [`HeldSaved::stale`].
    expires_at: Option<u64>,
    /// When it came back from disk. The run that saved it may have died
    /// with a call still out, which lands on its own: until [`SETTLE_MS`]
    /// later, the state alone doesn't say whose the value is.
    loaded_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Slot {
    Free,
    Held(Held),
    Left(Why),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    /// The module's value, as its state last said; `None` when unknown.
    current: Option<String>,
    slot: Slot,
    /// A call got no answer: wait for the module's next state before
    /// another.
    blocked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Game {
    name: String,
    gone_at: Option<u64>,
}

/// See the module's documentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    config: Config,
    auto: bool,
    manual: bool,
    dismissed: BTreeSet<String>,
    games: BTreeMap<String, Game>,
    /// The first list of games came. Before it nothing is decided: a held
    /// value would go back while its game still runs.
    scanned: bool,
    entries: [Entry; 4],
}

impl Machine {
    /// `stale_ms` is how long values saved before the last boot wait for
    /// their module's state.
    pub fn new(config: Config, saved: Saved, now: u64, stale_ms: u64) -> Self {
        let entries = Setting::ALL.map(|setting| {
            let slot = match saved.held.get(&setting) {
                // A setting both held and left was the user's when we
                // stopped: left is written first.
                Some(_) if saved.left.contains(&setting) => Slot::Left(Why::UserChoice),
                Some(held) => Slot::Held(Held {
                    original: held.original.clone(),
                    confirmed: false,
                    op: None,
                    expires_at: held.stale.then_some(now + stale_ms),
                    loaded_at: Some(now),
                }),
                None if saved.left.contains(&setting) => Slot::Left(Why::UserChoice),
                None => Slot::Free,
            };
            Entry {
                current: None,
                slot,
                blocked: false,
            }
        });
        Self {
            config,
            auto: saved.auto,
            manual: saved.manual,
            dismissed: saved.dismissed,
            games: BTreeMap::new(),
            scanned: false,
            entries,
        }
    }

    /// The games detected now, as `(key, name)`. Games missing from the
    /// list stay for the grace delay.
    pub fn seen(&mut self, now: u64, games: &[(String, String)]) -> Vec<Effect> {
        self.scanned = true;
        for (key, name) in games {
            let game = self.games.entry(key.clone()).or_insert_with(|| Game {
                name: name.clone(),
                gone_at: None,
            });
            game.gone_at = None;
            if !name.is_empty() {
                game.name.clone_from(name);
            }
        }
        for (key, game) in &mut self.games {
            if game.gone_at.is_none() && !games.iter().any(|(seen, _)| seen == key) {
                game.gone_at = Some(now);
            }
        }
        self.advance(now)
    }

    /// A module's value: `None` when the module stopped or doesn't say.
    pub fn module_state(
        &mut self,
        now: u64,
        setting: Setting,
        value: Option<String>,
    ) -> Vec<Effect> {
        let entry = &mut self.entries[setting.index()];
        entry.blocked = false;
        if value.is_none() {
            // The module may come back with another value: nothing seen
            // before says whose it is.
            match &mut entry.slot {
                Slot::Held(held) => held.confirmed = false,
                Slot::Left(Why::AlreadyOn | Why::Failed) => entry.slot = Slot::Free,
                Slot::Left(Why::UserChoice) | Slot::Free => {}
            }
        }
        entry.current = value;
        self.advance(now)
    }

    /// The answer to the last [`Effect::Call`] for `setting`.
    pub fn call_done(
        &mut self,
        now: u64,
        setting: Setting,
        result: Result<(), Failure>,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        let entry = &mut self.entries[setting.index()];
        let Slot::Held(held) = &mut entry.slot else {
            return effects;
        };
        let Some(op) = held.op.as_mut().filter(|op| op.done_at.is_none()) else {
            return effects;
        };
        let restore = op.restore;
        match result {
            Ok(()) => op.done_at = Some(now),
            Err(Failure::Unknown) => {
                // Keep the original: the state will say what happened.
                held.op = None;
                held.confirmed = false;
                entry.blocked = true;
            }
            Err(Failure::NotEnabled) => {
                // Nothing changed, and there is no module to put a value
                // back into.
                entry.current = None;
                entry.slot = Slot::Free;
                effects.push(Effect::Save);
            }
            Err(Failure::Refused) if restore => {
                held.op = None;
                entry.blocked = true;
            }
            Err(Failure::Refused) => {
                // Nothing changed, so there is nothing to put back.
                entry.slot = Slot::Left(Why::Failed);
                effects.push(Effect::Save);
            }
        }
        effects.extend(self.advance(now));
        effects
    }

    /// Time passed: call it at [`Machine::deadline`].
    pub fn tick(&mut self, now: u64) -> Vec<Effect> {
        self.advance(now)
    }

    /// `on`: game mode by hand, until `off`.
    pub fn turn_on(&mut self, now: u64) -> Vec<Effect> {
        let mut effects = Vec::new();
        if !self.manual || !self.dismissed.is_empty() {
            self.manual = true;
            self.dismissed.clear();
            effects.push(Effect::Save);
        }
        effects.extend(self.advance(now));
        effects
    }

    /// `off`: off by hand, and off for the games running now until they
    /// close. The next game turns it on again.
    pub fn turn_off(&mut self, now: u64) -> Vec<Effect> {
        let mut effects = Vec::new();
        let before = (self.manual, self.dismissed.len());
        self.manual = false;
        self.dismissed.extend(self.games.keys().cloned());
        if before != (self.manual, self.dismissed.len()) {
            effects.push(Effect::Save);
        }
        effects.extend(self.advance(now));
        effects
    }

    /// The automatic mode's switch.
    pub fn set_auto(&mut self, now: u64, auto: bool) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.auto != auto {
            self.auto = auto;
            if auto {
                self.dismissed.clear();
            }
            effects.push(Effect::Save);
        }
        effects.extend(self.advance(now));
        effects
    }

    pub fn auto(&self) -> bool {
        self.auto
    }

    pub fn manual(&self) -> bool {
        self.manual
    }

    /// Game mode is on: by hand, or for a game.
    pub fn active(&self) -> bool {
        self.manual || (self.auto && self.games.keys().any(|key| !self.dismissed.contains(key)))
    }

    pub fn games(&self) -> Vec<GameView> {
        self.games
            .iter()
            .map(|(key, game)| GameView {
                key: key.clone(),
                name: game.name.clone(),
                dismissed: self.dismissed.contains(key),
                leaving: game.gone_at.is_some(),
            })
            .collect()
    }

    /// The module's value is the target now, whoever set it.
    pub fn is_on(&self, setting: Setting) -> bool {
        self.entries[setting.index()].current.as_deref() == Some(setting.target())
    }

    pub fn status(&self, setting: Setting) -> Status {
        let entry = &self.entries[setting.index()];
        let wanted = self.scanned && self.wants().get(setting);
        match &entry.slot {
            Slot::Held(held) if held.op.as_ref().is_some_and(|op| op.restore) => Status::Restoring,
            Slot::Held(_) if wanted => Status::On,
            Slot::Held(_) => Status::Restoring,
            _ if !wanted => Status::Off,
            Slot::Left(Why::AlreadyOn) => Status::Kept,
            Slot::Left(Why::UserChoice) => Status::Yours,
            Slot::Left(Why::Failed) => Status::Failed,
            Slot::Free => Status::Waiting,
        }
    }

    /// What to write to disk on [`Effect::Save`].
    pub fn saved(&self) -> Saved {
        let mut saved = Saved {
            auto: self.auto,
            manual: self.manual,
            dismissed: self.dismissed.clone(),
            ..Saved::default()
        };
        for setting in Setting::ALL {
            match &self.entries[setting.index()].slot {
                Slot::Held(held) => {
                    saved.held.insert(
                        setting,
                        HeldSaved {
                            original: held.original.clone(),
                            stale: held.expires_at.is_some(),
                        },
                    );
                }
                Slot::Left(Why::UserChoice) => {
                    saved.left.insert(setting);
                }
                _ => {}
            }
        }
        saved
    }

    /// When [`Machine::tick`] has something to do next.
    pub fn deadline(&self) -> Option<u64> {
        if !self.scanned {
            return None;
        }
        let games = self
            .games
            .values()
            .filter_map(|game| game.gone_at)
            .map(|gone_at| gone_at + self.config.grace_ms);
        let slots = self.entries.iter().filter_map(|entry| match &entry.slot {
            Slot::Held(held) => match &held.op {
                Some(op) => op.done_at.map(|done_at| done_at + SETTLE_MS),
                None if entry.current.is_none() => held.expires_at,
                None => held.loaded_at.map(|loaded_at| loaded_at + SETTLE_MS),
            },
            _ => None,
        });
        games.chain(slots).min()
    }

    fn wants(&self) -> Wants {
        let mut wants = Wants::default();
        if self.manual {
            wants = wants.or(self.config.defaults);
        }
        if self.auto {
            for key in self
                .games
                .keys()
                .filter(|key| !self.dismissed.contains(*key))
            {
                wants = wants.or(self.config.wants(key));
            }
        }
        wants
    }

    fn advance(&mut self, now: u64) -> Vec<Effect> {
        let mut effects = Vec::new();
        if !self.scanned {
            return effects;
        }
        let grace = self.config.grace_ms;
        let before = self.dismissed.len();
        let dismissed = &mut self.dismissed;
        self.games.retain(|key, game| {
            let stays = game.gone_at.is_none_or(|gone_at| now < gone_at + grace);
            if !stays {
                dismissed.remove(key);
            }
            stays
        });
        if self.dismissed.len() != before {
            effects.push(Effect::Save);
        }
        let wants = self.wants();
        for setting in Setting::ALL {
            self.settle(now, setting, wants.get(setting), &mut effects);
        }
        effects
    }

    /// Moves one slot as far as what is known allows.
    fn settle(&mut self, now: u64, setting: Setting, want: bool, effects: &mut Vec<Effect>) {
        let target = setting.target();
        let entry = &mut self.entries[setting.index()];
        loop {
            match &mut entry.slot {
                Slot::Free => {
                    let Some(current) = entry.current.as_ref().filter(|_| want) else {
                        return;
                    };
                    if current == target {
                        entry.slot = Slot::Left(Why::AlreadyOn);
                        return;
                    }
                    entry.slot = Slot::Held(Held {
                        original: current.clone(),
                        confirmed: false,
                        op: Some(Op {
                            restore: false,
                            done_at: None,
                        }),
                        expires_at: None,
                        loaded_at: None,
                    });
                    effects.push(Effect::Save);
                    effects.push(Effect::Call {
                        setting,
                        value: target.to_owned(),
                    });
                    return;
                }
                Slot::Left(why) => {
                    if !want {
                        let saved = *why == Why::UserChoice;
                        entry.slot = Slot::Free;
                        if saved {
                            effects.push(Effect::Save);
                        }
                    }
                    return;
                }
                Slot::Held(held) => {
                    if let Some(op) = &held.op {
                        let Some(done_at) = op.done_at else {
                            return;
                        };
                        let restore = op.restore;
                        let expected = if restore {
                            held.original.as_str()
                        } else {
                            target
                        };
                        if entry.current.as_deref() == Some(expected) {
                            if restore {
                                entry.slot = Slot::Free;
                                effects.push(Effect::Save);
                            } else {
                                held.op = None;
                                held.confirmed = true;
                            }
                            continue;
                        }
                        if now < done_at + SETTLE_MS {
                            return;
                        }
                        // The module took the call and shows something
                        // else: someone changed it since.
                        if entry.current.is_none() {
                            held.op = None;
                            held.confirmed = false;
                        } else if restore {
                            entry.slot = Slot::Free;
                            effects.push(Effect::Save);
                        } else {
                            entry.slot = Slot::Left(Why::UserChoice);
                            effects.push(Effect::Save);
                        }
                        continue;
                    }
                    let Some(current) = &entry.current else {
                        if held.expires_at.is_some_and(|at| now >= at) {
                            entry.slot = Slot::Free;
                            effects.push(Effect::Save);
                        }
                        return;
                    };
                    if held.loaded_at.is_some_and(|at| now >= at + SETTLE_MS) {
                        held.loaded_at = None;
                    }
                    if entry.blocked {
                        return;
                    }
                    let fresh = held.loaded_at.is_some();
                    if want && current == target {
                        held.expires_at = None;
                        held.confirmed = !fresh;
                    } else if want && held.confirmed {
                        entry.slot = Slot::Left(Why::UserChoice);
                        effects.push(Effect::Save);
                    } else if want {
                        // Saved by an earlier run, or the module restarted
                        // and lost it: ours to set again.
                        held.expires_at = None;
                        held.op = Some(Op {
                            restore: false,
                            done_at: None,
                        });
                        effects.push(Effect::Call {
                            setting,
                            value: target.to_owned(),
                        });
                    } else if current == target {
                        held.op = Some(Op {
                            restore: true,
                            done_at: None,
                        });
                        effects.push(Effect::Call {
                            setting,
                            value: held.original.clone(),
                        });
                    } else if !fresh {
                        // Not what we set anymore: not ours to put back.
                        entry.slot = Slot::Free;
                        effects.push(Effect::Save);
                    }
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "machine_tests.rs"]
mod tests;
