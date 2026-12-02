# obtanium-desktop

A native Windows desktop app written in Rust for following projects directly on GitHub Releases.

## Using the app

1. Launch `obtanium-desktop.exe`. To find a project, type a name or keywords and click **Search GitHub**, select a result, then click **Track project**. **Open on GitHub** shows the selected repository in your browser (it works for tracked projects too), and **Back to tracked projects** (or Esc) returns to your list. If you already know the project, paste its URL or enter `owner/repo`, then click **Add project**. Select **Include prereleases when adding** if you want that repository's preview builds.
2. Select the project and its Windows release asset. For example, choose the x64 installer if the project publishes both x64 and ARM64 downloads. obtanium-desktop remembers the filename and recognizes changes that substitute the release tag's version. If the filename changes unexpectedly, pick the asset again.
3. Use **Install / open ZIP** to run EXE or MSI setup, or open a ZIP for manual extraction. It reuses an intact earlier download and fetches the file only when needed. For standalone executable apps, use **Download** and run or move the saved file yourself. Confirm an installation after it finishes. If you already have the listed release, use **Mark as installed**.
4. Use **Check updates** for an immediate refresh. obtanium-desktop also checks on launch and hourly while running. Closing the window keeps the app in the notification area. Click its tray icon to reopen it. **Quit** ends background checks. Enable **Start in tray at sign-in** to resume checks after restarting Windows.

### Installed versions

obtanium-desktop reads installed versions from Windows' list of installed programs on launch, at each update check and after an installation. A program whose web address points at the repository is followed automatically, as is a matching program that an installation adds or changes. For other likely matches the app asks you first. For portable apps, select the project, click **Locate program** and choose its program file. The same button replaces a wrong match. To be asked again about a program you rejected, remove the project and add it again.

A status of **Check manually** means the installed version and the release tag cannot be compared; use **Mark as installed** when you have that release.

### Portable apps

For an app you unzip rather than install, select the project and click **Set app folder** to mark where it lives. **Open app folder** takes you there. Afterwards, **Install / open ZIP** on a ZIP release asks for confirmation, then extracts straight into that folder. Files with the same names are replaced and everything else (settings, saves) stays. If the ZIP wraps everything in a single top-level folder, that wrapper is skipped so the files land directly in your app folder. If the release asset is a single EXE instead, **Install** copies it into the app folder, replacing the existing program file. That is the file chosen with **Locate program** when it lives in the folder, otherwise a file with the asset's name. With a folder set, an EXE is treated as a portable program, not run as an installer. **Clear app folder** forgets the folder without touching its files. If a file to be replaced is in use, nothing is changed and the app tells you to close the program and try again.

Tracking data lives in `%LOCALAPPDATA%\obtanium-desktop`. Downloads go to its `downloads` folder unless you pick another with **Change folder**. The window shows the current folder, and **Open folder** opens it. Each release gets its own `owner_repo_version` subfolder. Changing the folder leaves earlier downloads where they are. Removing a project stops tracking it and preserves its downloads. Installing updates always requires a user action. The app checks file size and compares SHA-256 when GitHub supplies a digest. Windows handles installer prompts.

## Build

On Windows 10 or 11 with the Rust MSVC toolchain and Visual Studio C++ Build Tools:

```powershell
cargo test --locked
cargo build --release --locked
.\target\release\obtanium-desktop.exe
```

Search uses GitHub's public API, which allows about 10 searches a minute without signing in. Results include repositories that publish no releases; those cannot be tracked.

The app uses Windows' bundled `curl.exe` and Windows PowerShell. It queries the public GitHub API without credentials. If the API returns HTTP 403 or 429, stable-release checks use the repository's public release page and asset list. Prerelease checks use the API. Failed checks show the error and preserve the last successful result. Supported release downloads are EXE, MSI and ZIP files.

