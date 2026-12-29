//! Which games run, from two kinds of evidence:
//!
//! - windows, by class: `steam_app_<id>` for Proton games, Sober's,
//!   Minecraft's, and the classes the user adds;
//! - processes: Steam's `reaper SteamLaunch AppId=<id>`, which wraps every
//!   game Steam starts, native ones too, for as long as anything of the
//!   game lives; Sober; and Minecraft's Java from Prism Launcher, Lunar
//!   Client or the official launcher.
//!
//! Either is enough. Windows on a hidden workspace are missing from the
//! SDK's list, and a native Steam game's window has a class of its own, so
//! the processes are what keeps a game counted the whole time it runs.
//! The Steam client has no reaper, Proton and the runtimes run under their
//! game's, and Wallpaper Engine and Roblox Studio are left out by name.

use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Steam apps that aren't games: Wallpaper Engine.
const NOT_GAMES: [&str; 1] = ["431960"];

/// What a Minecraft client's Java runs, by launcher.
const MINECRAFT_MAINS: [&str; 5] = [
    "org.prismlauncher.EntryPoint",
    "com.moonsworth.lunar.genesis.Genesis",
    "net.minecraft.client.main.Main",
    "net.minecraft.launchwrapper.Launch",
    "net.fabricmc.loader.impl.launch.knot.KnotClient",
];

/// A window, as the compositor describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub class: String,
    pub title: String,
    /// Its process, when the compositor says.
    pub pid: Option<i32>,
}

/// A process and its command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: i32,
    pub args: Vec<String>,
}

/// The user's `include` and `exclude`, lowercase.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    include: Vec<String>,
    exclude: Vec<String>,
}

impl Rules {
    pub fn new<'a>(
        include: impl IntoIterator<Item = &'a String>,
        exclude: impl IntoIterator<Item = &'a String>,
    ) -> Self {
        let lower = |list: &mut dyn Iterator<Item = &'a String>| {
            list.map(|entry| entry.trim().to_lowercase())
                .filter(|entry| !entry.is_empty())
                .collect()
        };
        Self {
            include: lower(&mut include.into_iter()),
            exclude: lower(&mut exclude.into_iter()),
        }
    }

    fn includes(&self, name: &str) -> bool {
        self.include.iter().any(|entry| entry == name)
    }

    fn excludes(&self, name: &str) -> bool {
        self.exclude.iter().any(|entry| entry == name)
    }

    /// A Steam app counts unless the user excludes it, or it's one of the
    /// known tools and the user doesn't include it.
    fn steam(&self, id: &str) -> bool {
        !self.excludes(id) && (!NOT_GAMES.contains(&id) || self.includes(id))
    }
}

/// A running game.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Found {
    /// A name known without asking: Roblox, Minecraft.
    pub name: Option<String>,
    /// Its window's title, when a window was seen.
    pub title: Option<String>,
    /// Its Steam app id, for the name in Steam's files.
    pub steam: Option<String>,
    /// The processes to watch for its end.
    pub pids: Vec<i32>,
}

/// The game a window class stands for, as its key and whether the key is a
/// Steam app id.
fn window_game(rules: &Rules, class: &str) -> Option<(String, bool)> {
    let class = class.trim().to_lowercase();
    if class.is_empty() || rules.excludes(&class) {
        return None;
    }
    if let Some(id) = class.strip_prefix("steam_app_") {
        // Proton outside Steam says `steam_app_0` or `steam_app_default`.
        let numbered = id != "0" && !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit());
        return match numbered {
            true => rules.steam(id).then(|| (id.to_owned(), true)),
            false => Some((class, false)),
        };
    }
    let key = if class == "org.vinegarhq.sober" {
        "sober".to_owned()
    } else if class.starts_with("minecraft")
        && !class.starts_with("minecraft-launcher")
        && !class.starts_with("minecraft launcher")
    {
        "minecraft".to_owned()
    } else if rules.includes(&class) {
        class
    } else {
        return None;
    };
    (!rules.excludes(&key)).then_some((key, false))
}

/// The game a process is, the same way.
fn process_game(rules: &Rules, args: &[String]) -> Option<(String, bool)> {
    let program = args.first()?.rsplit('/').next().unwrap_or_default();
    if program == "reaper" && args.get(1).is_some_and(|arg| arg == "SteamLaunch") {
        let id = args
            .iter()
            .skip(2)
            .take(4)
            .find_map(|arg| arg.strip_prefix("AppId="))
            .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))?;
        return rules.steam(id).then(|| (id.to_owned(), true));
    }
    let key = if program == "sober" && args.get(1).is_none_or(|arg| arg != "config") {
        "sober"
    } else if program == "java"
        && args
            .iter()
            .any(|arg| MINECRAFT_MAINS.contains(&arg.as_str()))
    {
        "minecraft"
    } else {
        return None;
    };
    (!rules.excludes(key)).then(|| (key.to_owned(), false))
}

/// The running games by key: a Steam app id, `sober`, `minecraft`, or a
/// window class in lowercase.
pub fn detect(rules: &Rules, windows: &[Window], processes: &[Process]) -> BTreeMap<String, Found> {
    let mut games: BTreeMap<String, Found> = BTreeMap::new();
    let mut add = |(key, steam): (String, bool), title: Option<&str>, pid: Option<i32>| {
        let found = games.entry(key.clone()).or_default();
        match key.as_str() {
            "sober" => found.name = Some("Roblox".into()),
            "minecraft" => found.name = Some("Minecraft".into()),
            _ => {}
        }
        if steam {
            found.steam = Some(key);
        }
        if let Some(title) = title.map(str::trim).filter(|title| !title.is_empty())
            && found.title.is_none()
        {
            found.title = Some(title.to_owned());
        }
        if let Some(pid) = pid.filter(|pid| *pid > 0 && !found.pids.contains(pid)) {
            found.pids.push(pid);
        }
    };
    for process in processes {
        if let Some(game) = process_game(rules, &process.args) {
            add(game, None, Some(process.pid));
        }
    }
    for window in windows {
        if let Some(game) = window_game(rules, &window.class) {
            add(game, Some(&window.title), window.pid);
        }
    }
    games
}

/// The processes of this user that could be a game's, from `/proc`.
pub fn processes(proc: &Path) -> Vec<Process> {
    // SAFETY: getuid has no failure and touches no memory.
    let uid = unsafe { libc::getuid() };
    let Ok(entries) = std::fs::read_dir(proc) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid: i32 = entry.file_name().to_str()?.parse().ok()?;
            if entry.metadata().ok()?.uid() != uid {
                return None;
            }
            let line = std::fs::read(entry.path().join("cmdline")).ok()?;
            let worth = [&b"SteamLaunch"[..], b"sober", b"java"]
                .iter()
                .any(|word| line.windows(word.len()).any(|part| part == *word));
            worth.then(|| Process {
                pid,
                args: line
                    .split(|byte| *byte == 0)
                    .filter(|arg| !arg.is_empty())
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .collect(),
            })
        })
        .collect()
}

/// Hyprland's request socket, when the session is Hyprland's. Its window
/// list has every workspace and each window's process, which the SDK's
/// doesn't.
pub fn hyprland_socket() -> Option<PathBuf> {
    let signature = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    let socket = Path::new(&runtime)
        .join("hypr")
        .join(signature)
        .join(".socket.sock");
    socket.exists().then_some(socket)
}

/// Every window Hyprland has, from `hyprctl -j clients`' request.
pub async fn hyprland_windows(socket: &Path) -> std::io::Result<Vec<Window>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::UnixStream::connect(socket).await?;
    stream.write_all(b"j/clients").await?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await?;
    windows_from_clients(&reply).ok_or_else(|| std::io::Error::other("unexpected JSON"))
}

fn windows_from_clients(clients: &str) -> Option<Vec<Window>> {
    let clients: serde_json::Value = serde_json::from_str(clients).ok()?;
    let windows = clients
        .as_array()?
        .iter()
        .filter(|client| client["mapped"] != false)
        .map(|client| {
            let text = |key: &str| client[key].as_str().unwrap_or_default();
            let class = match text("class") {
                "" => text("initialClass"),
                class => class,
            };
            Window {
                class: class.to_owned(),
                title: text("title").to_owned(),
                pid: client["pid"]
                    .as_i64()
                    .and_then(|pid| i32::try_from(pid).ok())
                    .filter(|pid| *pid > 0),
            }
        })
        .collect();
    Some(windows)
}

/// Game names from Steam's `appmanifest_<id>.acf` files.
#[derive(Debug, Default)]
pub struct Library {
    roots: Vec<PathBuf>,
    names: HashMap<String, String>,
}

impl Library {
    /// `roots` are Steam's own directories, like `~/.local/share/Steam`.
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            names: HashMap::new(),
        }
    }

    /// Where Steam usually is: native, then Flatpak.
    pub fn usual() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|value| !value.is_empty())
            .map_or_else(|| home.join(".local/share"), PathBuf::from);
        Self::new(vec![
            data.join("Steam"),
            home.join(".steam/steam"),
            home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        ])
    }

    /// The game's name, read once.
    pub fn name(&mut self, id: &str) -> Option<String> {
        if let Some(name) = self.names.get(id) {
            return Some(name.clone());
        }
        let name = self.folders().into_iter().find_map(|folder| {
            let manifest = folder.join(format!("appmanifest_{id}.acf"));
            let text = std::fs::read_to_string(manifest).ok()?;
            values(&text, "name").into_iter().next()
        })?;
        self.names.insert(id.to_owned(), name.clone());
        Some(name)
    }

    /// Every `steamapps` folder: each root's, and the libraries it lists
    /// on other disks.
    fn folders(&self) -> Vec<PathBuf> {
        let mut folders = Vec::new();
        for root in &self.roots {
            let apps = root.join("steamapps");
            let libraries = std::fs::read_to_string(apps.join("libraryfolders.vdf"))
                .map(|text| values(&text, "path"))
                .unwrap_or_default();
            for folder in std::iter::once(apps).chain(
                libraries
                    .iter()
                    .map(|path| Path::new(path).join("steamapps")),
            ) {
                if !folders.contains(&folder) {
                    folders.push(folder);
                }
            }
        }
        folders
    }
}

/// The values of `"key" "value"` lines in one of Valve's text files.
fn values(text: &str, key: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix('"')?.strip_prefix(key)?;
            let value = rest.strip_prefix('"')?.trim().strip_prefix('"')?;
            let value = value.strip_suffix('"')?;
            Some(value.replace("\\\"", "\"").replace("\\\\", "\\"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(class: &str, title: &str) -> Window {
        Window {
            class: class.into(),
            title: title.into(),
            pid: None,
        }
    }

    fn process(pid: i32, line: &str) -> Process {
        Process {
            pid,
            args: line.split(' ').map(str::to_owned).collect(),
        }
    }

    fn rules(include: &[&str], exclude: &[&str]) -> Rules {
        let owned = |list: &[&str]| {
            list.iter()
                .map(|entry| (*entry).to_owned())
                .collect::<Vec<_>>()
        };
        Rules::new(&owned(include), &owned(exclude))
    }

    fn keys(games: &BTreeMap<String, Found>) -> Vec<&str> {
        games.keys().map(String::as_str).collect()
    }

    /// What Steam runs for Dead by Daylight under Proton, and for Terraria.
    const PROTON: &str = "/home/you/.local/share/Steam/ubuntu12_32/reaper SteamLaunch AppId=381210 -- /home/you/.local/share/Steam/ubuntu12_32/steam-launch-wrapper -- /home/you/.local/share/Steam/steamapps/common/SteamLinuxRuntime_sniper/_v2-entry-point --verb=waitforexitandrun -- /home/you/.local/share/Steam/steamapps/common/Proton/proton waitforexitandrun DeadByDaylight.exe";
    const NATIVE: &str = "/home/you/.local/share/Steam/ubuntu12_32/reaper SteamLaunch AppId=105600 -- /home/you/.local/share/Steam/ubuntu12_32/steam-launch-wrapper -- /home/you/.local/share/Steam/steamapps/common/Terraria/Terraria";

    #[test]
    fn steam_games_are_found_by_their_reaper_native_or_proton() {
        let processes = [
            process(10, PROTON),
            process(11, NATIVE),
            // What runs under them isn't a game of its own.
            process(
                12,
                "/home/you/.local/share/Steam/ubuntu12_32/steam-launch-wrapper -- /home/you/.local/share/Steam/steamapps/common/Terraria/Terraria",
            ),
            process(
                13,
                "/home/you/.local/share/Steam/steamapps/common/Proton/files/bin/wineserver",
            ),
            process(
                14,
                "/home/you/.local/share/Steam/steamapps/common/SteamLinuxRuntime_sniper/pressure-vessel/bin/pv-adverb --generate-locales",
            ),
        ];
        // A native game's window has a class of its own.
        let windows = [
            window("Terraria.bin.x86_64", "Terraria: Dig Peon, Dig!"),
            window("steam_app_381210", "DeadByDaylight"),
        ];
        let games = detect(&Rules::default(), &windows, &processes);
        assert_eq!(keys(&games), ["105600", "381210"]);
        assert_eq!(games["105600"].steam.as_deref(), Some("105600"));
        assert_eq!(games["105600"].pids, [11]);
        assert_eq!(games["381210"].title.as_deref(), Some("DeadByDaylight"));
    }

    #[test]
    fn the_steam_client_and_wallpaper_engine_arent_games() {
        let processes = [
            process(
                1,
                "/home/you/.local/share/Steam/ubuntu12_32/steam -srt-logger-opened",
            ),
            process(
                2,
                "/home/you/.local/share/Steam/ubuntu12_64/steamwebhelper --type=renderer",
            ),
            process(
                3,
                "/home/you/.local/share/Steam/ubuntu12_32/reaper SteamLaunch AppId=431960 -- /home/you/.local/share/Steam/ubuntu12_32/steam-launch-wrapper -- wallpaper64.exe",
            ),
        ];
        let windows = [
            window("steam", "Steam"),
            window("steam", "Friends List"),
            window("steam_app_431960", "Wallpaper Engine"),
        ];
        assert!(detect(&Rules::default(), &windows, &processes).is_empty());

        // Unless asked for.
        let games = detect(&rules(&["431960"], &[]), &windows, &processes);
        assert_eq!(keys(&games), ["431960"]);
    }

    #[test]
    fn roblox_is_sober_not_studio() {
        let windows = [
            window("org.vinegarhq.Sober", "Sober"),
            window("robloxstudiobeta.exe", "Wallbreak - Roblox Studio"),
            window("org.vinegarhq.Vinegar", "Vinegar"),
        ];
        let processes = [
            process(20, "bwrap --args 42 -- sober"),
            process(21, "sober"),
            process(22, "bwrap --args 82 -- vinegar -task EditPlace -placeId 1"),
            process(23, "vinegar -task EditPlace -placeId 1"),
            // Sober's settings window.
            process(24, "sober config"),
        ];
        let games = detect(&Rules::default(), &windows, &processes);
        assert_eq!(keys(&games), ["sober"]);
        assert_eq!(games["sober"].name.as_deref(), Some("Roblox"));
        assert_eq!(games["sober"].pids, [21]);

        // On a hidden workspace the window is missing: the process counts.
        let games = detect(&Rules::default(), &[], &processes);
        assert_eq!(keys(&games), ["sober"]);
    }

    #[test]
    fn minecraft_is_found_from_prism_and_lunar_not_their_launchers() {
        let prism = "/usr/lib/jvm/java-21-openjdk/bin/java -Xms512m -Xmx8192m -Djava.library.path=/home/you/.local/share/PrismLauncher/instances/26.4/natives -cp /usr/share/PrismLauncher/NewLaunch.jar org.prismlauncher.EntryPoint";
        let lunar = "/home/you/.lunarclient/jre/zulu/bin/java --add-modules jdk.naming.dns -cp genesis-0.1.0-SNAPSHOT-all.jar com.moonsworth.lunar.genesis.Genesis --version 1.21";
        let launchers = [
            process(30, "prismlauncher"),
            process(31, "/tmp/.mount_Lunar/lunarclient --no-sandbox"),
            // A server, and other Java.
            process(32, "java -Xmx4G -jar server.jar nogui"),
            process(
                33,
                "/usr/bin/java -jar /opt/languagetool/languagetool-server.jar",
            ),
        ];
        let windows = [
            window("org.prismlauncher.PrismLauncher", "Prism Launcher 9.4"),
            window("lunarclient", "Lunar Client"),
            window("minecraft-launcher", "Minecraft Launcher"),
        ];
        assert!(detect(&Rules::default(), &windows, &launchers).is_empty());

        for line in [prism, lunar] {
            let games = detect(&Rules::default(), &windows, &[process(40, line)]);
            assert_eq!(keys(&games), ["minecraft"], "{line}");
        }
        let games = detect(
            &Rules::default(),
            &[window(
                "Minecraft* 1.21.11",
                "Minecraft* 1.21.11 - Singleplayer",
            )],
            &[],
        );
        assert_eq!(games["minecraft"].name.as_deref(), Some("Minecraft"));
    }

    #[test]
    fn users_add_and_exclude_by_class_or_app_id() {
        let windows = [
            window("osu!", "osu!"),
            window("steam_app_322170", "Geometry Dash"),
            window("org.vinegarhq.Sober", "Sober"),
            window("kitty", "fish"),
            window("steam_app_0", "Battle.net"),
        ];
        let processes = [process(50, NATIVE), process(51, "sober")];

        let games = detect(&Rules::default(), &windows, &processes);
        assert_eq!(keys(&games), ["105600", "322170", "sober", "steam_app_0"]);

        let games = detect(
            &rules(
                &["Osu!", " kitty "],
                &["322170", "ORG.VINEGARHQ.SOBER", "steam_app_0"],
            ),
            &windows,
            &processes,
        );
        // Sober's process still says a game runs: `sober` excludes both.
        assert_eq!(keys(&games), ["105600", "kitty", "osu!", "sober"]);
        assert_eq!(games["osu!"].title.as_deref(), Some("osu!"));

        let games = detect(&rules(&[], &["sober", "105600"]), &windows, &processes);
        assert_eq!(keys(&games), ["322170", "steam_app_0"]);
    }

    #[test]
    fn hyprlands_clients_give_class_title_and_process() {
        let clients = r#"[
            {"class": "steam_app_322170", "initialClass": "steam_app_322170", "title": "Geometry Dash", "pid": 4242, "mapped": true, "hidden": false},
            {"class": "", "initialClass": "org.vinegarhq.Sober", "title": "Sober", "pid": 77, "mapped": true},
            {"class": "ghost", "title": "", "pid": 5, "mapped": false},
            {"class": "nopid", "title": "x", "pid": -1}
        ]"#;
        let windows = windows_from_clients(clients).unwrap();
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].pid, Some(4242));
        assert_eq!(windows[1].class, "org.vinegarhq.Sober");
        assert_eq!(windows[2].pid, None);
        assert_eq!(windows_from_clients("not json"), None);
        assert_eq!(windows_from_clients("{}"), None);
    }

    #[test]
    fn names_come_from_steams_manifests_on_any_library() {
        let dir = std::env::temp_dir().join(format!("gamemode-steam-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let apps = dir.join("Steam/steamapps");
        let other = dir.join("disk/SteamLibrary/steamapps");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(
            apps.join("libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
                dir.join("Steam").display(),
                dir.join("disk/SteamLibrary").display(),
            ),
        )
        .unwrap();
        std::fs::write(
            apps.join("appmanifest_977950.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"977950\"\n\t\"name\"\t\t\"A Dance of Fire and Ice\"\n\t\"installdir\"\t\t\"ADOFAI\"\n}\n",
        )
        .unwrap();
        std::fs::write(
            other.join("appmanifest_7.acf"),
            "\"AppState\"\n{\n\t\"name\"\t\t\"Say \\\"hi\\\"\"\n}\n",
        )
        .unwrap();

        let mut library = Library::new(vec![dir.join("Steam"), dir.join("missing")]);
        assert_eq!(
            library.name("977950").as_deref(),
            Some("A Dance of Fire and Ice")
        );
        assert_eq!(library.name("7").as_deref(), Some("Say \"hi\""));
        assert_eq!(library.name("8"), None);
        // Read once: the file can go.
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            library.name("977950").as_deref(),
            Some("A Dance of Fire and Ice")
        );
    }

    #[test]
    fn proc_gives_this_users_candidate_processes() {
        let dir = std::env::temp_dir().join(format!("gamemode-proc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (pid, line) in [
            ("100", &b"/home/you/.local/share/Steam/ubuntu12_32/reaper\0SteamLaunch\0AppId=504230\0--\0Celeste\0"[..]),
            ("101", b"/usr/bin/fish\0"),
            ("102", b""),
            ("self", b"java\0"),
        ] {
            std::fs::create_dir_all(dir.join(pid)).unwrap();
            std::fs::write(dir.join(pid).join("cmdline"), line).unwrap();
        }
        let found = processes(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].pid, 100);
        assert_eq!(found[0].args[2], "AppId=504230");
        let games = detect(&Rules::default(), &[], &found);
        assert_eq!(keys(&games), ["504230"]);
        assert!(processes(Path::new("/nonexistent/proc")).is_empty());
    }
}
