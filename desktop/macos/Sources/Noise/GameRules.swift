import Foundation

/// Local process identity only. No window titles, command lines or game hooks.
enum GameRules {
    enum Kind { case excluded, game, unknown }

    private static let games: Set<String> = [
        "leagueoflegends", "valorant-win64-shipping", "minecraft.windows", "wow", "wowclassic", "wowt", "wow_beta",
        "worldofwarcraft", "worldofwarcraftclassic", "overwatch", "diabloiv", "diabloiii64", "diabloiii", "d2r",
        "hearthstone", "heroesofthestorm", "heroesofthestorm_x64", "starcraftii", "sc2", "sc2_x64", "ffxiv_dx11",
        "cs2", "dota2", "r5apex", "rocketleague", "robloxplayer", "robloxplayerbeta", "eldenring", "bg3", "bg3_dx11",
        "baldur'sgate3", "terraria", "stardewvalley", "factorio", "rimworld", "rimworldwin64", "pathofexile",
        "pathofexilesteam", "pathofexilex64", "pathofexile2", "pathofexile2steam", "genshinimpact", "starrail",
        "deadlock", "helldivers2", "rustclient", "escapefromtarkov", "rainbowsix", "rainbowsix_vulkan", "destiny2",
        "projectzomboid", "projectzomboid64", "valheim", "phasmophobia", "amongus", "tslgame", "gta5", "gta5_enhanced",
        "rdr2", "cyberpunk2077", "witcher3", "skyrimse", "fallout4", "starfield", "hades", "hades2", "hollow_knight",
        "hollowknight", "celeste", "osu!", "geometrydash", "btd6", "warframe.x64", "lostark", "blackdesert64",
        "vrchat", "tf_win64", "left4dead2", "portal2", "subnautica"
    ]
    private static let gameBundles: Set<String> = [
        "com.blizzard.worldofwarcraft", "com.blizzard.hearthstone", "com.blizzard.starcraft2",
        "com.riotgames.leagueoflegends.game", "com.roblox.robloxplayer", "com.valvesoftware.dota2",
        "com.larian.bg3", "com.concernedape.stardewvalley", "com.factorio"
    ]
    private static let minecraft: Set<String> = [
        "minecraft", "minecraftlauncher", "prismlauncher", "multimc", "polymc", "atlauncher", "gdlauncher",
        "gdlauncher-carbon", "gdlaunchercarbon", "curseforge", "modrinth", "modrinthapp", "ftbapp", "ftb-app",
        "ftba", "techniclauncher", "lunarclient", "badlionclient", "featherlauncher", "feather", "hmcl",
        "plaincraftlauncher2", "pcl2", "sklauncher", "tlauncher", "bakaxl", "xminecraftlauncher", "xmcl"
    ]
    private static let excluded: Set<String> = [
        "noise", "finder", "dock", "loginwindow", "windowmanager", "systemuiserver", "preview", "keynote",
        "safari", "googlechrome", "chrome", "chromium", "microsoftedge", "msedge", "firefox", "bravebrowser",
        "brave", "opera", "vivaldi", "arc", "dia", "orion", "zen", "waterfox", "librewolf", "duckduckgo",
        "code", "visualstudiocode", "cursor", "windsurf", "zed", "xcode", "textedit", "sublimetext", "atom",
        "code-insiders", "vscodium", "bbedit", "nova", "brackets", "androidstudio", "chatgpt", "claude",
        "idea", "intellijidea", "terminal", "iterm2", "ghostty", "warp", "alacritty", "kitty", "emacs", "macvim",
        "obs", "obs64", "vlc", "iina", "mpv", "quicktimeplayer", "spotify", "music", "tv", "plex", "kodi",
        "netflix", "microsoftpowerpoint", "acrobat", "adobeacrobat", "notion", "obsidian", "messages", "facetime",
        "discord", "slack", "teams", "ms-teams", "microsoftteams", "telegram", "signal", "whatsapp", "wechat",
        "element", "zoom", "zoom.us", "webex", "skype", "parsec", "moonlight", "microsoftremotedesktop",
        "steam", "steam_osx", "steamwebhelper", "epicgameslauncher", "eadesktop", "eaapp", "origin", "upc",
        "goggalaxy", "galaxyclient", "battle.net", "riotclientux", "riotclientservices", "leagueclient",
        "leagueclientux", "leagueclientuxrender", "ffxivboot", "ffxivboot64", "ffxivlauncher", "ffxivlauncher64",
        "xivlauncher", "xivonmac", "electron"
    ]
    private static let excludedBundles = [
        "com.apple.", "com.jmpijll.noise", "com.google.chrome", "org.chromium.", "org.mozilla.",
        "com.brave.", "com.operasoftware.", "com.vivaldi.", "company.thebrowser.", "app.zen-browser.",
        "com.microsoft.", "com.jetbrains.", "com.sublimetext.", "com.todesktop.", "dev.zed.",
        "com.hnc.discord", "com.tinyspeck.slack", "org.telegram.", "us.zoom.", "org.videolan.",
        "com.colliderli.iina", "com.spotify.", "com.valvesoftware.steam", "com.epicgames.epicgameslauncher",
        "com.blizzard.battle", "com.riotgames.riotclient", "com.mojang.minecraftlauncher", "org.prismlauncher.",
        "net.minecraft.launcher", "com.openai.chat", "com.anthropic.claude", "com.barebones.", "org.whispersystems."
    ]

    static func name(_ path: String) -> String {
        let file = (path as NSString).lastPathComponent.lowercased().replacingOccurrences(of: " ", with: "")
        if file == "launcher", path.lowercased().hasSuffix("/minecraft.app/contents/macos/launcher") {
            return "minecraftlauncher"
        }
        return file.hasSuffix(".exe") ? String(file.dropLast(4)) : file
    }

    static func classify(bundle: String?, executable: String, pid: pid_t,
                         parent: (pid_t) -> (pid_t, String)? = parentProcess) -> Kind {
        let id = bundle?.lowercased() ?? "", exe = name(executable)
        guard !exe.isEmpty, !excluded.contains(exe), !minecraft.contains(exe),
              !excludedBundles.contains(where: id.hasPrefix), !exe.hasSuffix("launcher") else { return .excluded }
        if exe == "java" || exe == "javaw" {
            return ancestors(pid, parent: parent).contains { minecraft.contains(name($0.path)) } ? .game : .excluded
        }
        return games.contains(exe) || gameBundles.contains(id) ? .game : .unknown
    }

    static let league = ["leagueclientux", "leagueclientuxrender", "leagueclient"]
    private static let riot = ["riotclientux", "riotclientservices"]
    private static let xiv = ["ffxivboot", "ffxivboot64", "ffxivlauncher", "ffxivlauncher64", "xivlauncher"]

    static func launcher(_ exe: String) -> Bool {
        league.contains(exe) || riot.contains(exe) || minecraft.contains(exe) || exe == "battle.net" || xiv.contains(exe)
    }

    static func pair(_ launcher: String, _ game: String) -> Bool {
        if league.contains(launcher) { return game == "leagueoflegends" }
        if riot.contains(launcher) { return game == "leagueoflegends" || game == "valorant-win64-shipping" }
        if minecraft.contains(launcher) { return ["java", "javaw", "minecraft.windows"].contains(game) }
        if xiv.contains(launcher) { return game == "ffxiv_dx11" }
        return launcher == "battle.net" && [
            "wow", "wowclassic", "wowt", "wow_beta", "worldofwarcraft", "worldofwarcraftclassic", "overwatch",
            "diabloiv", "diabloiii64", "diabloiii", "d2r", "hearthstone", "heroesofthestorm", "heroesofthestorm_x64",
            "starcraftii", "sc2", "sc2_x64"
        ].contains(game)
    }

    static func wrapped(_ path: String) -> Bool {
        let path = path.lowercased()
        return path.hasSuffix(".exe") || ["crossover", "/wine", "wineskin", "/drive_c/", "winehq", "codeweavers"]
            .contains(where: path.contains)
    }

    static func ancestors(_ pid: pid_t, parent: (pid_t) -> (pid_t, String)? = parentProcess)
        -> [(pid: pid_t, path: String)] {
        var current = pid, seen = Set([pid]), result: [(pid_t, String)] = []
        for _ in 0..<8 {
            guard let (next, path) = parent(current), next > 1, seen.insert(next).inserted else { break }
            result.append((next, path))
            current = next
        }
        return result
    }

    private static func parentProcess(_ pid: pid_t) -> (pid_t, String)? {
        var info = proc_bsdshortinfo()
        let size = Int32(MemoryLayout.size(ofValue: info))
        guard proc_pidinfo(pid, PROC_PIDT_SHORTBSDINFO, 0, &info, size) == size,
              let parent = pid_t(exactly: info.pbsi_ppid), parent > 1 else { return nil }
        var path = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN)) // PROC_PIDPATHINFO_MAXSIZE
        guard proc_pidpath(parent, &path, UInt32(path.count)) > 0 else { return nil }
        return (parent, String(cString: path))
    }
}
