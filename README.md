# Avatar Hub

> **AI-assisted:** built with help from AI coding tools.

Save your VRChat avatar's look, then go try anything. One click brings it back.

Avatar Hub is a free Windows app. It saves your avatar's toggles and sliders as looks, sorts your avatars into folders, shows what you wear most and has a SteamVR tile.

**[Download for Windows](https://github.com/NexRushVr/avatar-hub/releases/latest)** (get the file that ends in `windows-x64.zip`)

![Four saved looks for one avatar](docs/images/looks.png)

*Avatar: Yuna by Mimiiu*

## Get started

1. Download the zip, extract all of it and double-click **install.cmd**. It installs for your Windows account only and needs no administrator rights. Windows may warn you because the app isn't signed.
2. In VRChat, open the **Action Menu**, then **OSC**, and turn on **Enabled**.
3. Wear an avatar. In Avatar Hub, open **All** and select it.
4. Set your toggles in game the way you like them and choose **Save current look**. Give it a name.
5. Change anything you want in game, then click the saved look to go back to it.

Signing in to VRChat is optional. It lists the avatars you uploaded, so you don't have to wear each one first. Open **Settings** with **Ctrl+,** and choose **Get all my avatars from VRChat**.

## What it does

**Folders** keep avatars together. Drag an avatar into a folder, or set a rule that fills the folder for you. An avatar can be in more than one folder.

![Avatars grouped into folders](docs/images/folders.png)

**Wear stats** show how long you wore each avatar, and when and where.

![Most worn avatars this week](docs/images/stats.png)

**SteamVR tile:** in Settings, turn on **Show in the SteamVR dashboard**. The same app then sits next to Desktop in your dashboard.

**Quick switcher:** press **Ctrl+Alt+A** anywhere, type part of a name and press Enter. You can change the shortcut in Settings.

Settings has three levels: Minimal, Standard and Everything. Everything adds photos, voice notes and tools for people who make avatars.

## Good to know

- Applying a look needs VRChat running with OSC on. A look can't bring back an option the avatar no longer has.
- VRChat decides which avatars an app may switch you to. If it refuses one, for example an older public avatar that isn't in your favourites, wear it yourself first and then click the look.
- Use one VRChat account per Windows account for now. With two, their wear time and settings end up in the same library.
- Wear tracking runs as a small program in the tray and starts with Windows. To skip that, run `.\install.cmd -NoAutostart` in the extracted folder.
- The in-game Favourites menu only works on avatars that have an **AvatarHub/Fav** parameter.
- Avatar Hub is a fan-made tool. It isn't affiliated with VRChat, and sign-in uses VRChat's unofficial web API, which can change at any time.

To update, close the window and run **install.cmd** from the newer zip. Your library stays, and the previous version of the app is kept. To check a download, compare its SHA-256 with `SHA256SUMS.txt` on the release page.

## What it reads and keeps

- The logger reads `output_log_*.txt` under `%USERPROFILE%\AppData\LocalLow\VRChat\VRChat`, plus the account's `OSC\<user>\Avatars` and `LocalAvatarData\<user>` files there. It watches for changes and checks whether VRChat is running. It uses your login line to recognise your switches. It reads those files without changing them.
- Your library is in `%LOCALAPPDATA%\avatar-hub`. The SQLite database (`hub.db` and its side files) holds avatar IDs and names, account and upload details, wear times, world names and IDs, settings snapshots, looks, folders, notes and preferences. These files and backups are readable by anyone with access to them. The app also uses a local sync lock.
- `logs` contains the logger's diagnostics. `backups` keeps up to 30 daily compressed database copies and may also hold SteamVR settings backups. `thumbs` caches thumbnails.
- **Keep a copy of my VRChat logs** starts off for a new library. A library with existing log records keeps copying by default. Copies in `logs-archive` omit other players' avatar lines, but can include joins, departures, notifications, names and user IDs. They do not expire. Turning the setting off stops new copies and leaves wear tracking on. Turning it on can also copy older logs that are still on disk.
- The photo tools look in your Windows Pictures folder under `VRChat` or the folder you choose. They match timestamps to wear history and can make local thumbnails.
- Notes can include the world, avatar settings and a filtered excerpt from the last 50 log lines, even with log copies off. Each note you save is also written to `%USERPROFILE%\Documents\avatar-hub\notes` as a Markdown file. That file, and the text from the copy buttons, can include avatar IDs, times, the world, your settings, a transcript and the log excerpt. Read them before you share them. Recording uses your microphone and stores WAV files in `notes-audio` under the library. Speech files go in `models` and `models\bin`.
- VRCX is optional. The logger's `import-vrcx` command reads `%APPDATA%\VRCX\VRCX.sqlite3` or the file you specify, including avatar history and cached details. It may use a temporary copy in `%TEMP%`. The normal installer does not run this command.
- Programs go in `%LOCALAPPDATA%\Programs\avatar-hub`, with earlier versions in the sibling `avatar-hub-versions` folder. The shortcut goes in your Start menu's Programs folder. Startup uses the `avatar-hub` value in `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
- The optional tile reads `%LOCALAPPDATA%\openvr\openvrpaths.vrpath` to find SteamVR. It loads the runtime's `bin\win64\openvr_api.dll`, writes `avatar-hub.vrmanifest` next to the app and updates `appconfig.json` and `vrappconfig\avatar-hub.overlay.vrappconfig` in SteamVR's config folder.

## What it sends

- **On this PC**, OSCQuery uses HTTP on `127.0.0.1` to read the current avatar, parameters and OSC port. OSC sends avatar IDs and option values by UDP to a loopback address. The logger can read and reset the Favourites parameter and apply the selected slot.
- **With sign-in**, Avatar Hub uses VRChat's unofficial web API at `https://api.vrchat.cloud`. It sends your login and password for authentication, a verification code if requested and session cookies for subsequent requests. It does not store your password. It saves the session cookies encrypted with Windows DPAPI in `token.bin` in the library. Other software running as you can potentially decrypt them. Sign out in Settings to remove the local session file.
- Signing in fetches your avatar list. After that, the app checks your saved session when it opens and refreshes the list once a day. The daily refresh and the thumbnail downloads are on by default, and each has a switch in Settings. Images can come from `api.vrchat.cloud` or `files.vrchat.cloud`. The file host does not receive your session cookies. Selecting an avatar while the game is closed can send its ID to the API to change the selected avatar on your account.
- **If you approve speech downloads**, the app downloads whisper.cpp from `github.com` and an English model from `huggingface.co`. Their download links can redirect to other file servers. The app checks sizes and SHA-256 hashes before installation. Transcription runs locally. It does not send your recordings, notes, photos or logs to a transcription service.

For a closer look, start with [the API request list](crates/hub-core/src/vrcapi.rs), [session storage](crates/hub-core/src/secret.rs), [log filtering](crates/hub-core/src/logparse.rs), [switching](crates/hub-core/src/switcher.rs) and [speech downloads](crates/hub-core/src/transcribe.rs).

## Uninstall

Run **uninstall.cmd** from the extracted folder or the installed program folder. It removes the programs, shortcut, startup entry and the app's SteamVR registration. It keeps your library, backups, exported notes and earlier program versions, including a saved sign-in. Sign out first if you want that removed too.

## Build from source

Install Rust through rustup and Visual Studio Build Tools with Desktop development with C++ and the Windows SDK. Run these commands in PowerShell at the repository root. The toolchain is pinned in `rust-toolchain.toml`.

```powershell
cargo test --workspace --locked
cargo build --release --workspace --locked
.\tools\install\install.cmd -NoBuild
```

To make a portable release ZIP, follow the build and packaging steps in [release.yml](.github/workflows/release.yml). See [LICENSE](LICENSE) and [third-party notices](THIRD-PARTY-NOTICES).
