use crate::detect::Source;
use serde::{Deserialize, Serialize};
use std::{env, fs, io, os::windows::process::CommandExt, path::{Path, PathBuf}, process::Command};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Deserialize, Serialize)]
pub struct Asset {
    pub id: Option<u64>,
    pub name: String,
    pub browser_download_url: String,
    pub size: Option<u64>,
    pub digest: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Release {
    pub tag_name: String,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Project {
    pub repo: String,
    #[serde(default)]
    pub prereleases: bool,
    pub release: Release,
    pub installed: Option<String>,
    pub preferred_name: Option<String>,
    pub preferred_tag: String,
    /// Where the installed version is read from, once known.
    #[serde(default)]
    pub source: Option<Source>,
    /// The version found there. `installed` is what the user recorded by hand.
    #[serde(default)]
    pub detected: Option<String>,
    /// Programs the user said are not this project.
    #[serde(default)]
    pub declined: Vec<String>,
    /// The folder a portable app lives in. ZIP updates are extracted into it.
    #[serde(default)]
    pub folder: Option<String>,
}

/// One repository returned by GitHub search.
#[derive(Clone, Deserialize)]
pub struct Found {
    pub full_name: String,
    pub description: Option<String>,
    pub language: Option<String>,
    pub stargazers_count: u64,
    pub pushed_at: Option<String>,
    #[serde(default)]
    pub archived: bool,
}

impl Project {
    pub fn preferred(&self) -> Option<usize> {
        let assets = &self.release.assets;
        let Some(name) = &self.preferred_name else {
            return (assets.len() == 1).then_some(0);
        };
        if let Some(i) = assets.iter().position(|a| a.name == *name) { return Some(i); }
        let key = asset_key(name, &self.preferred_tag);
        let mut matches = assets.iter().enumerate().filter(|(_, a)| asset_key(&a.name, &self.release.tag_name) == key);
        let (i, _) = matches.next()?;
        matches.next().is_none().then_some(i)
    }
}

fn asset_key(name: &str, tag: &str) -> String {
    let version = tag.trim_start_matches(['v','V']);
    if version.is_empty() { return name.to_lowercase(); }
    name.to_lowercase().replace(&version.to_lowercase(), "{version}")
}

pub fn repository(input: &str) -> Result<String> {
    let input = input.trim().trim_end_matches('/');
    let path = input.strip_prefix("https://github.com/").unwrap_or(input);
    let path = path.strip_suffix(".git").unwrap_or(path);
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() != 2 || parts.iter().any(|s| s.is_empty() || *s == "." || *s == ".." || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))) {
        return Err("Enter a GitHub repository URL or owner/repo.".into());
    }
    Ok(path.to_ascii_lowercase())
}

pub fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("Missing LOCALAPPDATA")?).join(env!("CARGO_PKG_NAME")))
}

pub fn prepare_data_dir(dir: &Path) -> Result<()> {
    let previous = dir.with_file_name("ReleaseWatch");
    if !dir.try_exists()? && previous.try_exists()? {
        fs::rename(&previous, dir)?;
    }
    fs::create_dir_all(dir)?;
    Ok(())
}

pub fn load() -> Result<Vec<Project>> {
    match fs::read(home()?.join("projects.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into())
    }
}

pub fn save(projects: &[Project]) -> Result<()> {
    let dir = home()?;
    let temp = dir.join("projects.tmp");
    fs::write(&temp, serde_json::to_vec_pretty(projects)?)?;
    fs::rename(temp, dir.join("projects.json"))?;
    Ok(())
}

/// The chosen download folder, or the one in the app's data folder if none was chosen.
pub fn download_dir() -> Result<PathBuf> {
    let home = home()?;
    match fs::read_to_string(home.join("download-folder.txt")) {
        Ok(path) if !path.is_empty() => Ok(path.into()),
        Ok(_) => Ok(home.join("downloads")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(home.join("downloads")),
        Err(e) => Err(e.into())
    }
}

pub fn set_download_dir(dir: &Path) -> Result<()> {
    let text = dir.to_str().ok_or("That folder name cannot be saved.")?;
    fs::write(home()?.join("download-folder.txt"), text)?;
    Ok(())
}

pub fn system(tool: &str) -> Result<Command> {
    let mut command = Command::new(PathBuf::from(env::var_os("SystemRoot").ok_or("Missing Windows directory")?).join("System32").join(tool));
    command.creation_flags(0x08000000);
    Ok(command)
}

fn curl() -> Result<Command> {
    let mut cmd = system("curl.exe")?;
    cmd.args(["--disable","--fail","--silent","--show-error","--location","--globoff","--proto","=https","--proto-redir","=https","--connect-timeout","15","--user-agent",concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"))]);
    Ok(cmd)
}

pub fn output(cmd: &mut Command) -> Result<Vec<u8>> {
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(format!("{} {}", out.status, String::from_utf8_lossy(&out.stderr).trim()).into());
    }
    Ok(out.stdout)
}

pub fn latest(repo: &str, prereleases: bool) -> Result<Release> {
    lookup(repo, prereleases, get_metadata)
}

fn get_metadata(url: &str) -> Result<(u16,String,Vec<u8>)> {
    let bytes = output(curl()?.args(["--no-fail", "--max-time", "40", "--write-out",
        "\n%{http_code} %{url_effective}", "--", url]))?;
    let end = bytes.iter().rposition(|&b| b == b'\n').ok_or("Missing HTTP status")?;
    let (status, effective) = std::str::from_utf8(&bytes[end+1..])?
        .split_once(' ').ok_or("Invalid HTTP status")?;
    Ok((status.parse()?, effective.into(), bytes[..end].to_vec()))
}

fn http_error(status: u16, data: &[u8]) -> String {
    let json = serde_json::from_slice::<serde_json::Value>(data).unwrap_or_default();
    let reason = json["message"].as_str().unwrap_or("Request unsuccessful");
    format!("GitHub HTTP {status}: {}", reason.chars().take(240).collect::<String>())
}

/// Searches public GitHub repositories, best match first.
pub fn search(query: &str) -> Result<Vec<Found>> {
    parse_search(get_metadata(&search_url(query)?)?)
}

fn search_url(query: &str) -> Result<String> {
    let query = query.trim();
    if query.is_empty() { return Err("Type something to search for.".into()); }
    let encoded: String = query.bytes().map(|b| {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() }
        else { format!("%{b:02X}") }
    }).collect();
    Ok(format!("https://api.github.com/search/repositories?per_page=50&q={encoded}"))
}

fn parse_search((status, _, data): (u16,String,Vec<u8>)) -> Result<Vec<Found>> {
    if matches!(status, 403 | 429) {
        return Err("GitHub's search limit was reached. Wait a minute, then search again.".into());
    }
    if status != 200 { return Err(http_error(status, &data).into()); }
    #[derive(Deserialize)]
    struct Page { items: Vec<Found> }
    Ok(serde_json::from_slice::<Page>(&data)?.items)
}

fn lookup(repo: &str, prereleases: bool, mut get: impl FnMut(&str) -> Result<(u16,String,Vec<u8>)>) -> Result<Release> {
    let repo = repository(repo)?;
    let endpoint = if prereleases { "releases?per_page=100" } else { "releases/latest" };
    let url = format!("https://api.github.com/repos/{repo}/{endpoint}");
    let (status, _, data) = get(&url)?;
    if matches!(status, 403 | 429) && !prereleases {
        return public_release(&repo, &mut get).map_err(|e|
            format!("{}. Public release lookup: {e}", http_error(status, &data)).into());
    }
    if status == 404 && !prereleases {
        return Err(format!("No published release was found for {repo}.").into());
    }
    if status != 200 { return Err(http_error(status, &data).into()); }
    let mut release: Release = if prereleases {
        #[derive(Deserialize)]
        struct Published {
            #[serde(flatten)]
            release: Release,
            published_at: Option<String>,
            draft: bool,
        }
        serde_json::from_slice::<Vec<Published>>(&data)?.into_iter()
            .filter(|r| !r.draft && r.published_at.is_some())
            .max_by(|a,b| a.published_at.cmp(&b.published_at))
            .ok_or("This repository has no published releases.")?.release
    } else { serde_json::from_slice(&data)? };
    release.assets.retain(|a| safe_name(&a.name));
    Ok(release)
}

fn decode_path_component(text: &str) -> Result<String> {
    let mut bytes = text.bytes();
    let mut decoded = Vec::new();
    while let Some(b) = bytes.next() {
        decoded.push(if b == b'%' {
            let mut hex = || bytes.next().and_then(|n| (n as char).to_digit(16))
                .ok_or("Invalid URL escape");
            (hex()? * 16 + hex()?) as u8
        } else { b });
    }
    Ok(String::from_utf8(decoded)?)
}

fn public_release(repo: &str, get: &mut impl FnMut(&str) -> Result<(u16,String,Vec<u8>)>) -> Result<Release> {
    let base = format!("https://github.com/{repo}/releases");
    let (status, effective, _) = get(&format!("{base}/latest"))?;
    if status != 200 { return Err(format!("latest release page returned HTTP {status}").into()); }
    let prefix = format!("{base}/tag/");
    if !effective.to_ascii_lowercase().starts_with(&prefix) {
        return Err("GitHub did not return a tagged release for this repository.".into());
    }
    let tag = &effective[prefix.len()..];
    if tag.is_empty() || tag.contains(['?', '#']) { return Err("Invalid release tag URL".into()); }
    let (status, _, fragment) = get(&format!("{base}/expanded_assets/{tag}"))?;
    if status != 200 { return Err(format!("release assets returned HTTP {status}").into()); }
    let html = std::str::from_utf8(&fragment)?;
    if !html.contains("</li>") { return Err("GitHub did not return a release asset list.".into()); }
    let download_prefix = format!("/{repo}/releases/download/");
    let tag_name = decode_path_component(tag)?;
    let mut assets = Vec::new();
    for row in html.split("</li>") {
        for attr in row.split("href=\"").skip(1) {
            let Some((href, _)) = attr.split_once('"') else {continue};
            if !href.to_ascii_lowercase().starts_with(&download_prefix) {continue;}
            let Some((asset_tag, filename)) = href[download_prefix.len()..].rsplit_once('/') else {continue};
            if decode_path_component(asset_tag)? != tag_name {continue;}
            let name = decode_path_component(filename)?;
            if !safe_name(&name) {continue;}
            let digest = if let Some((_, rest)) = row.split_once("sha256:") {
                let hash: String = rest.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
                if hash.len() != 64 { return Err("Invalid SHA-256 on GitHub's asset page".into()); }
                Some(format!("sha256:{hash}"))
            } else { None };
            assets.push(Asset { id: None, size: None, name, digest,
                browser_download_url: format!("https://github.com{href}") });
            break;
        }
    }
    Ok(Release { tag_name, assets })
}

fn safe_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower.split('.').next().unwrap_or("").trim_end();
    let reserved = ["con","prn","aux","nul","conin$","conout$"].contains(&stem) ||
        ["com","lpt"].iter().any(|prefix| stem.strip_prefix(prefix).is_some_and(|n| ["1","2","3","4","5","6","7","8","9","¹","²","³"].contains(&n)));
    !stem.is_empty() && !reserved && !name.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c)) &&
        [".exe",".msi",".zip"].iter().any(|ext| lower.ends_with(ext))
}

pub fn fetch(repo: &str, tag: &str, asset: &Asset) -> Result<PathBuf> {
    let repo = repository(repo)?;
    let prefix = format!("https://github.com/{repo}/releases/download/");
    if !safe_name(&asset.name) || !asset.browser_download_url.to_ascii_lowercase().starts_with(&prefix) {
        return Err("Unexpected GitHub asset name or download URL.".into())
    }
    let downloads = download_dir()?;
    let dir = downloads.join(release_folder(&repo, tag));
    let dest = dir.join(&asset.name);
    if let Some(saved) = saved_copy(&downloads, &dest, asset) {
        mark_downloaded(&saved)?;
        return Ok(saved);
    }
    fs::create_dir_all(&dir)?;
    let tmp = dir.join("transfer.part");
    output(curl()?.args(["--max-time","1800","--output"]).arg(&tmp).args(["--",&asset.browser_download_url]))?;
    verify(&tmp, asset)?;
    fs::rename(tmp, &dest)?;
    mark_downloaded(&dest)?;
    Ok(dest)
}

/// A readable folder name such as `owner_repo_v1.0`.
fn release_folder(repo: &str, tag: &str) -> String {
    let name: String = format!("{}_{tag}", repo.replace('/', "_")).chars()
        .map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect();
    name.trim_end_matches('.').to_owned()
}

/// Finds an earlier download of this asset that is still intact.
fn saved_copy(downloads: &Path, dest: &Path, asset: &Asset) -> Option<PathBuf> {
    if dest.is_file() && verify(dest, asset).is_ok() { return Some(dest.to_path_buf()); }
    // Earlier versions used numbered folders. Only a matching digest proves
    // that a copy in another folder is the same file.
    asset.digest.as_ref()?;
    fs::read_dir(downloads).ok()?.flatten()
        .map(|entry| entry.path().join(&asset.name))
        .find(|path| path.is_file() && verify(path, asset).is_ok())
}

fn verify(path: &Path, asset: &Asset) -> Result<()> {
    let length = fs::metadata(path)?.len();
    if length == 0 || asset.size.is_some_and(|expected| length != expected) { return Err("Download size mismatch.".into()); }
    if let Some(digest) = &asset.digest {
        let expected = digest.strip_prefix("sha256:").ok_or("Unsupported GitHub digest")?;
        let hash = powershell("(Get-FileHash -LiteralPath $env:OBTANIUM_DESKTOP_ASSET -Algorithm SHA256).Hash", path)?;
        if !String::from_utf8_lossy(&hash).trim().eq_ignore_ascii_case(expected) {
            return Err("Downloaded file failed its SHA-256 check.".into());
        }
    }
    Ok(())
}

/// Preserves Windows' Internet-zone handling for downloaded executables.
fn mark_downloaded(path: &Path) -> Result<()> {
    match fs::write(format!("{}:Zone.Identifier", path.display()), "[ZoneTransfer]\r\nZoneId=3\r\n") {
        // Drives such as FAT32 and exFAT cannot store the mark and reject the stream name.
        Err(e) if e.raw_os_error() != Some(123) => Err(e.into()),
        _ => Ok(())
    }
}

fn powershell(script: &str, path: &Path) -> Result<Vec<u8>> {
    output(system(r"WindowsPowerShell\v1.0\powershell.exe")?.args(["-NoProfile","-NonInteractive","-Command",&format!("$ErrorActionPreference='Stop'\n{script}")]).env("OBTANIUM_DESKTOP_ASSET", path))
}

pub fn startup_link() -> Result<PathBuf> {
    let roaming = env::var_os("APPDATA").ok_or("Missing APPDATA")?;
    Ok(PathBuf::from(roaming).join(r"Microsoft\Windows\Start Menu\Programs\Startup\obtanium-desktop.lnk"))
}

pub fn set_startup(enable: bool) -> Result<()> {
    let link = startup_link()?;
    if enable {
        let script = "$ErrorActionPreference='Stop'; $shell=New-Object -ComObject WScript.Shell; $link=$shell.CreateShortcut($env:OBTANIUM_DESKTOP_LINK); $link.TargetPath=$env:OBTANIUM_DESKTOP_EXE; $link.Arguments='--tray'; $link.Save()";
        output(system(r"WindowsPowerShell\v1.0\powershell.exe")?
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("OBTANIUM_DESKTOP_LINK", link).env("OBTANIUM_DESKTOP_EXE", env::current_exe()?))?;
    } else if link.exists() {
        fs::remove_file(link)?;
    }
    Ok(())
}

pub fn migrate_startup_link() -> Result<()> {
    let previous = startup_link()?.with_file_name("Release Watch.lnk");
    if previous.try_exists()? {
        set_startup(true)?;
        fs::remove_file(previous)?;
    }
    Ok(())
}

/// Waits for the installer only. `Start-Process -Wait` also waits for everything the
/// installer starts, such as the newly installed app. Reading `Handle` first keeps
/// `ExitCode` available after the process ends.
const RUN_INSTALLER: &str = "$p = Start-Process -FilePath $env:OBTANIUM_DESKTOP_ASSET -PassThru; $null = $p.Handle; $p.WaitForExit(); if ($p.ExitCode -notin 0,1641,3010) { throw ('Installer exit code ' + $p.ExitCode) }";

fn install_exe(path: &Path) -> Result<()> {
    powershell(RUN_INSTALLER, path)?;
    Ok(())
}

pub fn install(path: &Path) -> Result<()> {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
    match ext.as_str() {
        "msi" => {
            let status = system("msiexec.exe")?.arg("/i").arg(path).status()?;
            if !matches!(status.code(), Some(0 | 1641 | 3010)) { return Err(format!("Windows Installer returned {status}").into()); }
        }
        "exe" => install_exe(path)?,
        "zip" => {
            // Windows Explorer lets the user choose the portable app's destination.
            powershell("Start-Process -FilePath $env:OBTANIUM_DESKTOP_ASSET", path)?;
        }
        _ => return Err("Unsupported file type".into())
    }
    Ok(())
}

/// Extracts a ZIP over an app's folder. Files with the same names are replaced and
/// other files stay. A single top-level folder inside the ZIP is skipped, so its
/// contents land directly in `folder`. Nothing is written if a file to replace is in use.
const EXTRACT: &str = r#"$ErrorActionPreference='Stop'
[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false
try {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $dest = [IO.Path]::GetFullPath($env:OBTANIUM_DESKTOP_FOLDER).TrimEnd('\')
    if (-not (Test-Path -LiteralPath $dest -PathType Container)) { throw "The folder $dest no longer exists." }
    $zip = [IO.Compression.ZipFile]::OpenRead($env:OBTANIUM_DESKTOP_ASSET)
    try {
        $entries = @($zip.Entries | ForEach-Object { [pscustomobject]@{ Entry = $_; Path = $_.FullName.Replace('\', '/') } })
        $roots = @($entries | ForEach-Object { $_.Path.Split('/')[0] } | Sort-Object -Unique)
        $strip = ($roots.Count -eq 1) -and (@($entries | Where-Object { -not $_.Path.StartsWith($roots[0] + '/') }).Count -eq 0)
        $jobs = @(foreach ($e in $entries) {
            $rel = $e.Path
            if ($strip) { $rel = $rel.Substring($roots[0].Length + 1) }
            if (-not $rel -or $rel.EndsWith('/')) { continue }
            $target = [IO.Path]::GetFullPath((Join-Path $dest $rel.Replace('/', '\')))
            if (-not $target.StartsWith($dest + '\', [StringComparison]::OrdinalIgnoreCase)) { throw "The ZIP contains a file outside the folder: $rel" }
            [pscustomobject]@{ Entry = $e.Entry; Target = $target }
        })
        $busy = @(foreach ($j in $jobs) {
            if (Test-Path -LiteralPath $j.Target -PathType Leaf) {
                try { [IO.File]::Open($j.Target, 'Open', 'ReadWrite', 'None').Dispose() } catch { Split-Path -Leaf $j.Target }
            }
        })
        if ($busy.Count) { throw ('These files cannot be replaced. If the app is running, close it and try again: ' + (($busy | Select-Object -Unique) -join ', ')) }
        foreach ($j in $jobs) {
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($j.Target))
            [IO.Compression.ZipFileExtensions]::ExtractToFile($j.Entry, $j.Target, $true)
        }
    } finally { $zip.Dispose() }
} catch { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }"#;

/// Replaces one portable program file with a downloaded copy. Fails without
/// changing anything if the existing file is in use.
pub fn replace_file(src: &Path, target: &Path) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    if target.is_file() {
        fs::OpenOptions::new().write(true).share_mode(0).open(target)
            .map_err(|_| format!("{} cannot be replaced. If the app is running, close it and try again.", target.file_name().unwrap_or_default().to_string_lossy()))?;
    }
    let part = target.with_extension("exe.part");
    fs::copy(src, &part)?;
    if let Err(e) = fs::rename(&part, target) { let _ = fs::remove_file(&part); return Err(e.into()); }
    Ok(())
}

pub fn extract_zip(zip: &Path, folder: &Path) -> Result<()> {
    let out = system(r"WindowsPowerShell\v1.0\powershell.exe")?
        .args(["-NoProfile", "-NonInteractive", "-Command", EXTRACT])
        .env("OBTANIUM_DESKTOP_ASSET", zip).env("OBTANIUM_DESKTOP_FOLDER", folder).output()?;
    if out.status.success() { return Ok(()); }
    let message = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    Err(if message.is_empty() { format!("Extraction failed ({})", out.status) } else { message }.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn temp(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("obtanium-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }
    fn zip_of(root: &Path, entries: &[(&str, &str)]) -> PathBuf {
        let zip = root.join("update.zip");
        let _ = fs::remove_file(&zip);
        let script = "Add-Type -AssemblyName System.IO.Compression.FileSystem; $z=[IO.Compression.ZipFile]::Open($env:OBTANIUM_DESKTOP_ASSET,'Create'); foreach($pair in ($env:OBTANIUM_TEST_ENTRIES -split ';')){ $n,$t=$pair -split '='; $e=$z.CreateEntry($n); $w=New-Object IO.StreamWriter($e.Open()); $w.Write($t); $w.Dispose() }; $z.Dispose()";
        let list: Vec<String> = entries.iter().map(|(n, t)| format!("{n}={t}")).collect();
        output(system(r"WindowsPowerShell\v1.0\powershell.exe").unwrap().args(["-NoProfile","-NonInteractive","-Command",script])
            .env("OBTANIUM_DESKTOP_ASSET", &zip).env("OBTANIUM_TEST_ENTRIES", list.join(";"))).unwrap();
        zip
    }
    #[test]
    fn extracts_over_a_folder_and_skips_one_wrapper_folder() {
        let root = temp("extract");
        let app = root.join("app");
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join("tool.exe"), "old").unwrap();
        fs::write(app.join("settings.ini"), "mine").unwrap();
        let zip = zip_of(&root, &[("Tool-2/tool.exe", "new"), ("Tool-2/lib/a.dll", "dll")]);
        extract_zip(&zip, &app).unwrap();
        assert_eq!(fs::read_to_string(app.join("tool.exe")).unwrap(), "new");
        assert_eq!(fs::read_to_string(app.join("lib").join("a.dll")).unwrap(), "dll");
        assert_eq!(fs::read_to_string(app.join("settings.ini")).unwrap(), "mine");
        // Two top-level entries are kept as they are.
        let zip = zip_of(&root, &[("tool.exe", "v3"), ("docs/readme.txt", "hi")]);
        extract_zip(&zip, &app).unwrap();
        assert_eq!(fs::read_to_string(app.join("docs").join("readme.txt")).unwrap(), "hi");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn replaces_a_portable_program_unless_it_is_running() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = temp("replace");
        let (src, target) = (root.join("new.exe"), root.join("tool.exe"));
        fs::write(&src, "new").unwrap();
        fs::write(&target, "old").unwrap();
        let held = fs::OpenOptions::new().read(true).share_mode(1).open(&target).unwrap();
        assert!(replace_file(&src, &target).unwrap_err().to_string().contains("tool.exe"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        drop(held);
        replace_file(&src, &target).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        assert!(!root.join("tool.exe.part").exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn extraction_refuses_paths_outside_the_folder_and_locked_files() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = temp("refuse");
        let app = root.join("app");
        fs::create_dir_all(&app).unwrap();
        let zip = zip_of(&root, &[("ok.txt", "x"), ("../evil.txt", "x")]);
        assert!(extract_zip(&zip, &app).unwrap_err().to_string().contains("outside the folder"));
        assert!(!app.join("ok.txt").exists() && !root.join("evil.txt").exists());
        let zip = zip_of(&root, &[("ok.txt", "x"), ("tool.exe", "new")]);
        fs::write(app.join("tool.exe"), "old").unwrap();
        let held = fs::OpenOptions::new().read(true).share_mode(1).open(app.join("tool.exe")).unwrap();
        let error = extract_zip(&zip, &app).unwrap_err().to_string();
        assert!(error.contains("tool.exe"), "{error}");
        assert!(!app.join("ok.txt").exists());
        drop(held);
        extract_zip(&zip, &app).unwrap();
        assert_eq!(fs::read_to_string(app.join("tool.exe")).unwrap(), "new");
        assert!(extract_zip(&zip, &root.join("missing")).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn add_annex_when_api_returns_403() {
        let tag = "https://github.com/mattxslv/annex/releases/tag/v1.0.1";
        let hash = "f2c90836287d0977962adf63ec641afc662184c2021ae2e9c9b019f5c86ddc88";
        let release = lookup("https://github.com/mattxslv/annex", false, |url| {
            match url {
                "https://api.github.com/repos/mattxslv/annex/releases/latest" => Ok((403, url.into(), br#"{"message":"API rate limit exceeded"}"#.to_vec())),
                "https://github.com/mattxslv/annex/releases/latest" => Ok((200, tag.into(), vec![])),
                "https://github.com/mattxslv/annex/releases/expanded_assets/v1.0.1" => Ok((200,url.into(),format!(r#"<ul><li><a href="/mattxslv/annex/releases/download/v1.0.1/AnnexSetup-1.0.1.exe">AnnexSetup-1.0.1.exe</a><span>sha256:{hash}</span></li><li><a href="/mattxslv/annex/archive/refs/tags/v1.0.1.zip">Source code</a></li></ul>"#).into_bytes())),
                _ => panic!("unexpected request: {url}")
            }
        }).unwrap();
        assert_eq!(release.tag_name, "v1.0.1");
        assert_eq!(release.assets.len(), 1);
        assert_eq!(release.assets[0].name, "AnnexSetup-1.0.1.exe");
        assert_eq!(release.assets[0].digest, Some(format!("sha256:{hash}")));
    }
    #[test]
    fn reuses_only_an_intact_saved_download() {
        let root = env::temp_dir().join(format!("obtanium-saved-{}", std::process::id()));
        let old = root.join("123").join("Tool.exe");
        let dest = root.join("a_b_v1").join("Tool.exe");
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        fs::write(&old, b"abc").unwrap();
        let mut asset = Asset { id: Some(123), name: "Tool.exe".into(), browser_download_url: String::new(), size: Some(3),
            digest: Some("sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into()) };
        assert_eq!(saved_copy(&root, &dest, &asset), Some(old.clone()));
        fs::write(&old, b"abd").unwrap();
        assert_eq!(saved_copy(&root, &dest, &asset), None);
        asset.digest = None;
        assert_eq!(saved_copy(&root, &dest, &asset), None);
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(&dest, b"abc").unwrap();
        assert_eq!(saved_copy(&root, &dest, &asset), Some(dest.clone()));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn installer_wait_ignores_programs_it_leaves_running() {
        let script = env::temp_dir().join(format!("obtanium-installer-{}.cmd", std::process::id()));
        // Like an installer that launches the installed app and then exits.
        let run = |code: u32| {
            fs::write(&script, format!("@start \"\" /min ping.exe -n 30 127.0.0.1\r\n@exit {code}\r\n")).unwrap();
            install_exe(&script)
        };
        let started = std::time::Instant::now();
        assert!(run(0).is_ok());
        assert!(run(5).unwrap_err().to_string().contains("Installer exit code 5"));
        assert!(started.elapsed().as_secs() < 20);
        fs::remove_file(script).unwrap();
    }
    #[test]
    fn names_release_folders_safely() {
        assert_eq!(release_folder("owner/repo", "v1.0"), "owner_repo_v1.0");
        assert_eq!(release_folder("owner/repo", r"a/..\b."), "owner_repo_a-..-b");
    }
    #[test]
    fn searches_with_an_encoded_query() {
        assert_eq!(search_url(" obs studio&page=2 ").unwrap(),
            "https://api.github.com/search/repositories?per_page=50&q=obs%20studio%26page%3D2");
        assert!(search_url("  ").is_err());
    }
    #[test]
    fn reads_search_results() {
        let body = br#"{"items":[{"full_name":"A/B","description":null,"language":"Rust","stargazers_count":7,"pushed_at":"2026-01-02T03:04:05Z"}]}"#;
        let found = parse_search((200, String::new(), body.to_vec())).unwrap();
        assert_eq!((found[0].full_name.as_str(), found[0].stargazers_count), ("A/B", 7));
        assert!(parse_search((403, String::new(), vec![])).is_err());
    }
    #[test]
    fn parses_only_repository_paths() {
        assert_eq!(repository("https://github.com/Owner/Repo.git/").unwrap(), "owner/repo");
        for input in ["../a","https://evil.test/a/b","a/b/releases","a/b?x=y"] { assert!(repository(input).is_err()); }
    }
    #[test]
    fn filenames_stay_inside_download_folder() {
        for name in ["../a.exe",r"a\b.zip","NUL.exe","COM1.test.msi","a:alt.exe","a.exe.cmd"] { assert!(!safe_name(name)); }
        assert!(safe_name("Tool Setup-x64.exe"));
    }
    #[test]
    fn tracks_architecture_across_versions() {
        assert_eq!(asset_key("App-1.2-x64.exe","v1.2"), asset_key("App-2.0-x64.exe","v2.0"));
        assert_ne!(asset_key("App-1.2-arm64.exe","v1.2"), asset_key("App-2.0-x64.exe","v2.0"));
    }
}
