# Game mode for Mochi

A plugin for [Mochi](https://github.com/DavidutzDev/mochi). When a game starts it turns on do not disturb, the performance power profile and keep awake, and the crosshair for the games you choose. When the last game closes, it puts each one back as it was.

Created by [Xonex5](https://github.com/Xonex5).

## What it does

- It finds games by itself: Steam games, native and Proton, Roblox in Sober, and Minecraft from Prism Launcher, Lunar Client or the official launcher. You can add other games by window class, and exclude any.
- It leaves alone the Steam client, Wallpaper Engine, Proton and the Steam runtimes, the launchers themselves, and Roblox Studio.
- The control center card shows the running game and what is on, with a switch for the automatic mode. A click on the gamepad turns game mode on or off by hand.
- A gamepad bubble sits next to the island while game mode is on. A click on it opens the control center. Nothing shows on the island, so nothing covers a fullscreen game.

## What it puts back

Game mode changes values that belong to other modules, so it follows four rules.

1. It only puts back what it changed. A value that was already on before the game stays on after it.
2. Your choice wins. If you change a value during the game, for example you turn do not disturb off by hand, game mode leaves that value alone for the rest of the game and after it. Turning it on again by hand does not hand it back.
3. It puts a value back only while the value is still what game mode set.
4. It writes down the original before it changes anything. If the original can't be written, it leaves the value as it is.

Two games open at once keep it on until the last one closes. A closed game still counts for `grace_seconds`, 5 by default, so a launcher that gives way to its game and a game that restarts itself change nothing.

### Where things are kept

| What | Where | Why there |
|---|---|---|
| Each value game mode changed, with what it was before | `$XDG_STATE_HOME/mochi/gamemode.json` | The changed values outlive the plugin and mochid, and the power profile and the crosshair outlive a reboot. The original is nowhere else by then. |
| The automatic mode's switch | the same file | It is a preference. |
| On by hand, the games `off` turned it off for, the values you changed during a game | `$XDG_RUNTIME_DIR/mochi/session/gamemode/session.json` | They only mean something during the login session, and that directory goes at logout. |

The plugin writes each file to a temporary file and renames it, so a crash leaves the old file or the new one.

### Restarts

- The plugin crashes or reloads mid-game. The next run reads the originals from disk, sees the game still running and changes nothing. It never reads the game-time values as the originals, because a value already written down is not written down again.
- mochid restarts mid-game. Do not disturb and keep awake start off again with their modules, so game mode turns them back on for the game. The originals on disk stay as they were.
- The machine reboots mid-game. Each saved value carries the boot it was saved in. After the reboot no game runs, so game mode puts back what survived, the power profile and the crosshair, and forgets the values the reboot already reset. A saved value whose module does not report within 30 seconds of the first start after the reboot is forgotten too. On by hand ends with the session.

## Needs

- Mochi 0.5.0 or later. The last version for Mochi 0.4.8 is commit `a8c3b98`.
- Each of these is optional. Game mode skips a module that is not enabled.
  - The `notifications` module, for do not disturb.
  - The `power` module, for keep awake and the power profile. The profile also needs power-profiles-daemon, or another service with the same interface such as tuned-ppd, with a `performance` profile.
  - The [crosshair plugin](https://github.com/Xonex5/mochi-crosshair), for the crosshair.
- No external programs.

## Installation

In `~/.config/mochi/plugins.toml`:

```toml
[plugins.gamemode]
source = "git:github.com/Xonex5/mochi-gamemode"
```

Install it, which builds the backend, and add `"gamemode"` to `modules` in `~/.config/mochi/config.toml`:

```sh
mochi plugins install gamemode
mochi reload
```

## Settings

All optional, in `~/.config/mochi/config.toml`. [settings.toml](settings.toml) has them with their comments.

```toml
[module.gamemode]
dnd = true            # do not disturb
performance = true    # the performance power profile
awake = true          # keep the screen on and the machine awake
crosshair = false     # show the crosshair
grace_seconds = 5     # how long a closed game still counts as running
bubble = true         # the bubble next to the island
include = []          # window classes that are games too, like "osu!"
exclude = []          # a window class, a Steam app id, "sober" or "minecraft"

# One table per game changes any of the four for that game.
[module.gamemode.games.381210]   # Dead by Daylight, by its Steam app id
crosshair = true

[module.gamemode.games.sober]    # Roblox
performance = false
crosshair = true
```

A game's key is its Steam app id, `sober`, `minecraft`, or its window class in any case. `mochi ipc gamemode status` prints each running game's key between brackets. A table for a window class also makes that class a game. With two games open, whatever either one wants is on. When the game that wanted the crosshair closes and another still runs, the crosshair goes back at once and the rest stays.

The settings panel shows the switches and lists as usual. It shows `games` as TOML to edit, because it is a table of tables.

mochid checks the top-level keys. The plugin checks the keys inside a game's table. A typo there stops the plugin, and mochid's log names the key.

## IPC actions

| Action | Does |
|---|---|
| `mochi ipc gamemode status` | Prints whether game mode is on, the running games with their keys, and where each setting stands |
| `mochi ipc gamemode on` | Turns game mode on by hand with the default set, with no game. It stays on until `off` or logout, whatever opens or closes |
| `mochi ipc gamemode off` | Turns game mode off and puts everything back at once |
| `mochi ipc gamemode auto <on\|off\|toggle>` | Sets whether a starting game turns game mode on. The choice is kept across restarts |

`off` while a game runs turns game mode off for the games running at that moment, until they close. It does not wait for the grace delay. The automatic mode stays on, so the next game you start turns game mode on again. `on` or `auto on` brings it back for the running games.

`auto off` while a game runs puts everything back at once. `auto on` with a game open turns game mode on at once.

## How games are found

Two kinds of evidence count, and either one is enough.

- Windows, by class: `steam_app_<id>` for Proton games, `org.vinegarhq.Sober`, a class that starts with `Minecraft`, and the classes in `include`.
- Processes, from `/proc`: Steam's `reaper SteamLaunch AppId=<id>`, `sober`, and the Java that runs a Minecraft client.

Steam wraps every game it starts in a `reaper` process, native games included, and the reaper lives as long as anything of the game does. A native game's window has a class of its own, like `Terraria.bin.x86_64`, so the reaper is how a native game is recognised. It is also why a launcher that exits before its game shows changes nothing. The game's name comes from Steam's `appmanifest_<id>.acf`, on any library disk.

The plugin looks for games when the compositor reports a change, such as a focus or a workspace, and when a game's process ends, which a pidfd reports. It reads `/proc` only then, never on a timer. One case has a timer: a game known only from a window with no process to wait on is checked every 30 seconds while it is there.

On Hyprland the window list comes from Hyprland's own socket, read only, because it has every workspace and each window's process. On niri and Sway it comes from Mochi, which lists the visible workspaces only.

## Limits

- On niri and Sway, a game added by window class is not seen while its workspace is hidden. Game mode ends after the grace delay and comes back when you return to the game. Steam games, Sober and Minecraft do not have this limit, because their processes are found on any compositor.
- A game that starts without taking the focus is noticed at the next focus or workspace change.
- If you change a value by hand in the same instant game mode changes it, game mode can take your change for its own. It reads values from the modules' published state, which arrives a moment later.
- If a module refuses a change, game mode leaves that value alone for the game and logs the reason. If a module refuses to put a value back, game mode tries again the next time that module publishes its state.
- If you disable the plugin, or stop mochid, while game mode is on, the values stay as game mode set them. The plugin puts them back the next time it starts.
- The plugin does nothing to the game itself: no CPU governor, no process priority. It is not Feral's `gamemoded`.

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

`src/machine.rs` decides what to turn on and what to put back, with no I/O. `src/machine_tests.rs` runs it against a pretend desktop: every case above, every order of the first events at start-up, and random runs of games, restarts, reboots, slow modules and changes by hand that must always end with every value as it would be without game mode. `src/tests.rs` plays mochid over a socket.

## License

MIT, see [LICENSE](LICENSE).
