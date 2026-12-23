//! What game mode keeps on disk, in two files, by how long each piece
//! should live.
//!
//! `$XDG_STATE_HOME/mochi/gamemode.json` lasts for good. It has the values
//! game mode changed with what they were before, because they outlive the
//! plugin and mochid, and two of them, the power profile and the crosshair,
//! a reboot: after any of those the original is nowhere else. Each one
//! carries the boot it was saved in, so a start after a reboot knows the
//! value may be gone with it. The automatic mode's switch is there too.
//!
//! `session.json` in the plugin's session directory lasts until logout. It
//! has what only means something while the session runs: on by hand, the
//! games `off` turned game mode off for, and the settings the user changed
//! during a game.
//!
//! Each file is written whole to a temporary file and renamed, so a crash
//! leaves the old one or the new one.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::machine::{HeldSaved, Saved, Setting};

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
struct Lasting {
    auto: bool,
    held: BTreeMap<String, HeldFile>,
}

impl Default for Lasting {
    fn default() -> Self {
        Self {
            auto: true,
            held: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct HeldFile {
    original: String,
    /// The boot it was saved in, from `/proc/sys/kernel/random/boot_id`.
    #[serde(default)]
    boot: String,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
struct Session {
    manual: bool,
    dismissed: BTreeSet<String>,
    left: BTreeSet<String>,
}

/// The two files, and what was last written to each.
#[derive(Debug)]
pub struct Store {
    lasting: PathBuf,
    session: PathBuf,
    boot: String,
    written: (Option<String>, Option<String>),
}

/// `$XDG_STATE_HOME/mochi/gamemode.json`, or under `~/.local/state`.
pub fn lasting_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/state")))?;
    Some(state.join("mochi/gamemode.json"))
}

/// This boot's id; the same text everywhere when the kernel doesn't say.
pub fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|id| id.trim().to_owned())
        .unwrap_or_default()
}

impl Store {
    pub fn new(lasting: PathBuf, session: PathBuf, boot: String) -> Self {
        Self {
            lasting,
            session,
            boot,
            written: (None, None),
        }
    }

    /// What the files say; a missing or broken one counts as empty.
    pub fn load(&self) -> Saved {
        let lasting: Lasting = read(&self.lasting);
        let session: Session = read(&self.session);
        let settings = |names: BTreeSet<String>| {
            names
                .iter()
                .filter_map(|name| Setting::from_name(name))
                .collect()
        };
        Saved {
            auto: lasting.auto,
            held: lasting
                .held
                .into_iter()
                .filter_map(|(name, held)| {
                    let stale = held.boot != self.boot;
                    Some((
                        Setting::from_name(&name)?,
                        HeldSaved {
                            original: held.original,
                            stale,
                        },
                    ))
                })
                .collect(),
            manual: session.manual,
            dismissed: session.dismissed,
            left: settings(session.left),
        }
    }

    /// Writes the files that changed. The session file goes first: a
    /// setting the user took over is marked left before it stops being
    /// held, so a crash between the two never reads as ours to set again.
    pub fn save(&mut self, saved: &Saved) -> std::io::Result<()> {
        let session = Session {
            manual: saved.manual,
            dismissed: saved.dismissed.clone(),
            left: saved
                .left
                .iter()
                .map(|setting| setting.name().to_owned())
                .collect(),
        };
        let lasting = Lasting {
            auto: saved.auto,
            held: saved
                .held
                .iter()
                .map(|(setting, held)| {
                    let file = HeldFile {
                        original: held.original.clone(),
                        // One from an earlier boot stays from an earlier
                        // boot.
                        boot: match held.stale {
                            true => String::new(),
                            false => self.boot.clone(),
                        },
                    };
                    (setting.name().to_owned(), file)
                })
                .collect(),
        };
        let session = serde_json::to_string(&session).map_err(std::io::Error::other)?;
        let lasting = serde_json::to_string(&lasting).map_err(std::io::Error::other)?;
        if self.written.1.as_ref() != Some(&session) {
            write(&self.session, &session)?;
            self.written.1 = Some(session);
        }
        if self.written.0.as_ref() != Some(&lasting) {
            write(&self.lasting, &lasting)?;
            self.written.0 = Some(lasting);
        }
        Ok(())
    }
}

fn read<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> T {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
            eprintln!("{} is unreadable, starting empty: {error}", path.display());
            T::default()
        }),
        Err(_) => T::default(),
    }
}

/// Writes `text` next to `path`, flushed to the disk, then renames it over.
fn write(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut name = path.as_os_str().to_owned();
    name.push(".tmp");
    let temporary = PathBuf::from(name);
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("gamemode-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn saved() -> Saved {
        let mut saved = Saved {
            auto: false,
            manual: true,
            ..Saved::default()
        };
        saved.held.insert(
            Setting::Performance,
            HeldSaved {
                original: "power-saver".into(),
                stale: false,
            },
        );
        saved.dismissed.insert("105600".into());
        saved.left.insert(Setting::Dnd);
        saved
    }

    #[test]
    fn what_is_saved_comes_back() {
        let dir = dir("round");
        let paths = || {
            (
                dir.join("state/mochi/gamemode.json"),
                dir.join("run/session.json"),
            )
        };
        let mut store = Store::new(paths().0, paths().1, "boot-1".into());
        assert_eq!(store.load(), Saved::default());
        store.save(&saved()).unwrap();
        assert_eq!(
            Store::new(paths().0, paths().1, "boot-1".into()).load(),
            saved()
        );
        assert!(!dir.join("state/mochi/gamemode.json.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn after_a_reboot_held_values_are_stale_and_the_session_is_gone() {
        let dir = dir("reboot");
        let lasting = dir.join("state/gamemode.json");
        let mut store = Store::new(
            lasting.clone(),
            dir.join("run-1/session.json"),
            "boot-1".into(),
        );
        store.save(&saved()).unwrap();

        // Another boot: a new runtime directory, and another boot id.
        let mut store = Store::new(
            lasting.clone(),
            dir.join("run-2/session.json"),
            "boot-2".into(),
        );
        let loaded = store.load();
        assert!(!loaded.auto, "the switch is a preference");
        assert!(loaded.held[&Setting::Performance].stale);
        assert_eq!(loaded.held[&Setting::Performance].original, "power-saver");
        assert!(!loaded.manual);
        assert!(loaded.dismissed.is_empty() && loaded.left.is_empty());

        // Saved again while it waits, it's still from the earlier boot.
        store.save(&loaded).unwrap();
        let again = Store::new(lasting, dir.join("run-2/session.json"), "boot-2".into()).load();
        assert!(again.held[&Setting::Performance].stale);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_broken_file_counts_as_empty_and_unchanged_files_arent_rewritten() {
        let dir = dir("broken");
        std::fs::create_dir_all(&dir).unwrap();
        let lasting = dir.join("gamemode.json");
        std::fs::write(&lasting, "{\"auto\": fal").unwrap();
        std::fs::write(dir.join("session.json"), "[]").unwrap();
        let mut store = Store::new(lasting.clone(), dir.join("session.json"), "boot".into());
        assert_eq!(store.load(), Saved::default());

        store.save(&saved()).unwrap();
        std::fs::remove_file(&lasting).unwrap();
        store.save(&saved()).unwrap();
        assert!(!lasting.exists(), "nothing changed, nothing written");
        let mut other = saved();
        other.auto = true;
        store.save(&other).unwrap();
        assert!(lasting.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
