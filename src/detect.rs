//! Finds which version of a tracked project is installed on this PC.
use crate::tracker::{self, Project, Result};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Where a project's installed version is read from.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub enum Source {
    /// A registry key in Windows' list of installed programs.
    Program(String),
    /// A program file the user chose, for portable apps.
    File(String),
}

/// One entry in Windows' list of installed programs.
#[derive(Clone, Debug, Deserialize)]
pub struct Program {
    pub key: String,
    pub name: String,
    pub version: String,
    pub publisher: String,
    pub links: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct FileVersion {
    pub path: String,
    pub version: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Scan {
    pub programs: Vec<Program>,
    pub files: Vec<FileVersion>,
}

const SCAN: &str = r#"$ErrorActionPreference='Stop'
[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false
$roots = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall', 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall', 'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall'
$programs = @(foreach ($root in $roots) {
    foreach ($key in @(Get-ChildItem -LiteralPath $root -ErrorAction SilentlyContinue)) {
        # A damaged entry must not hide all the others.
        try { $p = Get-ItemProperty -LiteralPath $key.PSPath } catch { continue }
        if ($p.DisplayName -and $p.SystemComponent -ne 1) {
            @{ key = $key.Name; name = "$($p.DisplayName)"; version = "$($p.DisplayVersion)"; publisher = "$($p.Publisher)"
               links = @("$($p.URLInfoAbout)", "$($p.URLUpdateInfo)", "$($p.HelpLink)") }
        }
    }
})
$files = @(foreach ($path in ($env:OBTANIUM_DESKTOP_FILES -split "`n")) {
    if (-not $path) { continue }
    $version = ''
    try {
        $info = [Diagnostics.FileVersionInfo]::GetVersionInfo($path)
        $version = "$($info.ProductVersion)".Trim()
        if (-not $version) { $version = "$($info.FileVersion)".Trim() }
    } catch {}
    @{ path = $path; version = $version }
})
ConvertTo-Json -Depth 4 -Compress -InputObject @{ programs = $programs; files = $files }"#;

/// Reads the installed programs, and the version inside each of the given files.
pub fn scan(files: &[String]) -> Result<Scan> {
    let bytes = tracker::output(tracker::system(r"WindowsPowerShell\v1.0\powershell.exe")?
        .args(["-NoProfile", "-NonInteractive", "-Command", SCAN])
        .env("OBTANIUM_DESKTOP_FILES", files.join("\n")))?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// The program files that projects read their version from.
pub fn files(projects: &[Project]) -> Vec<String> {
    projects.iter().filter_map(|p| match &p.source {
        Some(Source::File(path)) => Some(path.clone()),
        _ => None,
    }).collect()
}

/// Splits a version or tag such as `nod-v0.10.6` into its numbers.
/// Returns None for anything else, including prereleases.
fn numbers(text: &str) -> Option<Vec<u64>> {
    let text = text.trim().split('+').next()?.replace(", ", ".");
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let prefix = &text[..start];
    if !(prefix.is_empty() || prefix.ends_with(['v', 'V', '-', '_', '@'])) { return None; }
    text[start..].split('.').map(|part| part.parse().ok()).collect()
}

/// How the installed version compares with a release tag, if the two can be compared.
pub fn compare(installed: &str, tag: &str) -> Option<Ordering> {
    let bare = |s: &str| s.trim().trim_start_matches(['v', 'V']).to_lowercase();
    if bare(installed) == bare(tag) { return Some(Ordering::Equal); }
    let (mut a, mut b) = (numbers(installed)?, numbers(tag)?);
    // A date such as 2026.01.30 says nothing about a version such as 1.4.
    if (a[0] >= 1900) != (b[0] >= 1900) { return None; }
    let length = a.len().max(b.len());
    a.resize(length, 0);
    b.resize(length, 0);
    Some(a.cmp(&b))
}

fn plain(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// A program's name without a trailing version or architecture, e.g. `Annex version 1.0.1`.
fn plain_name(name: &str) -> String {
    let words = name.split_whitespace().enumerate().take_while(|(i, word)| {
        let word = word.to_lowercase();
        let number = word.strip_prefix('v').unwrap_or(&word).starts_with(|c: char| c.is_ascii_digit());
        *i == 0 || !(number || word.starts_with('(') || word == "version")
    });
    plain(&words.map(|(_, word)| word).collect::<String>())
}

/// True if the program's own web addresses point at this repository.
fn links_to(program: &Program, repo: &str) -> bool {
    let target = format!("github.com/{repo}");
    program.links.iter().any(|link| {
        let link = link.to_ascii_lowercase();
        link.match_indices(&target).any(|(i, _)| {
            let rest = &link[i + target.len()..];
            rest.is_empty() || rest.starts_with(['/', '#', '?']) || rest == ".git"
        })
    })
}

fn named_like(program: &Program, repo: &str) -> bool {
    repo.split_once('/').is_some_and(|(_, name)| plain_name(&program.name) == plain(name))
}

fn link(project: &mut Project, program: &Program) {
    project.source = Some(Source::Program(program.key.clone()));
    project.detected = Some(program.version.clone());
}

/// Records the user's answer about a program that might be this project.
pub fn answer(project: &mut Project, program: &Program, yes: bool) {
    if yes { link(project, program); } else { project.declined.push(program.key.clone()); }
}

/// Updates the project's detected version from a scan. A program that only matches
/// by name is returned so the user can confirm it.
pub fn apply(project: &mut Project, scan: &Scan) -> Option<Program> {
    match &project.source {
        Some(Source::File(path)) => {
            // A file chosen after this scan started is not in it; leave that one alone.
            if let Some(file) = scan.files.iter().find(|f| f.path == *path) {
                project.detected = Some(file.version.clone()).filter(|v| !v.is_empty());
            }
            return None;
        }
        Some(Source::Program(key)) => {
            if let Some(program) = scan.programs.iter().find(|p| p.key == *key && !p.version.is_empty()) {
                project.detected = Some(program.version.clone());
                return None;
            }
            // Uninstalled, or an upgrade replaced the entry. Look for it again.
            project.source = None;
            project.detected = None;
        }
        None => {}
    }
    let versioned = || scan.programs.iter().filter(|p| !p.version.is_empty());
    if let Some(program) = versioned().find(|p| links_to(p, &project.repo)) {
        link(project, program);
        return None;
    }
    versioned().find(|p| named_like(p, &project.repo) && !project.declined.contains(&p.key)).cloned()
}

/// Like `apply`, using what an installation added or changed to identify the program.
pub fn apply_install(project: &mut Project, before: &Scan, after: &Scan) -> Option<Program> {
    let unlinked = match &project.source {
        None => true,
        Some(Source::Program(key)) => !after.programs.iter().any(|p| p.key == *key),
        Some(Source::File(_)) => false,
    };
    if !unlinked { return apply(project, after); }
    let changed: Vec<_> = after.programs.iter().filter(|new| !new.version.is_empty() &&
        !before.programs.iter().any(|old| old.key == new.key && old.version == new.version)).collect();
    if let Some(program) = changed.iter().find(|p| links_to(p, &project.repo) || named_like(p, &project.repo)) {
        link(project, program);
        return None;
    }
    let candidate = apply(project, after);
    // A single unfamiliar change is probably this app, but only the user knows.
    match changed[..] {
        [only] if project.source.is_none() => Some(only.clone()),
        _ => candidate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracker::Release;

    fn project(repo: &str) -> Project {
        Project { repo: repo.into(), prereleases: false, release: Release { tag_name: "v1.0".into(), assets: vec![] },
            installed: None, preferred_name: None, preferred_tag: String::new(), source: None, detected: None, declined: vec![], folder: None }
    }
    fn program(key: &str, name: &str, version: &str, link: &str) -> Program {
        Program { key: key.into(), name: name.into(), version: version.into(), publisher: String::new(), links: vec![link.into()] }
    }
    fn scanned(programs: Vec<Program>) -> Scan { Scan { programs, files: vec![] } }

    #[test]
    fn compares_versions_with_tags() {
        assert_eq!(compare("0.10.6", "nod-v0.10.6"), Some(Ordering::Equal));
        assert_eq!(compare("1.0.1.0", "v1.0.1"), Some(Ordering::Equal));
        assert_eq!(compare("1, 0, 1, 0", "v1.0.1"), Some(Ordering::Equal));
        assert_eq!(compare("1.0.1+abc123", "v1.0.1"), Some(Ordering::Equal));
        assert_eq!(compare("0.10.5", "nod-v0.10.6"), Some(Ordering::Less));
        assert_eq!(compare("0.9", "0.10"), Some(Ordering::Less));
        assert_eq!(compare("2.0", "v1.9"), Some(Ordering::Greater));
        assert_eq!(compare("1.0.0-beta.1", "v1.0.0-beta.1"), Some(Ordering::Equal));
        for (installed, tag) in [("1.0.0", "v1.0.0-beta.1"), ("1.4", "2026.01.30"), ("1.4", "2026-01-30"), ("1.4", "nightly"), ("2.0", "log4j-2.0")] {
            assert_eq!(compare(installed, tag), None, "{installed} {tag}");
        }
    }
    #[test]
    fn links_a_program_by_address_and_asks_about_a_name() {
        let scan = scanned(vec![
            program("other", "Annex Helper", "9.0", "https://github.com/mattxslv/annex-helper"),
            program("annex", "Something Else", "1.0.1", "https://github.com/MattXSLV/Annex/releases"),
            program("nod", "Nod 0.10.6", "0.10.6", ""),
        ]);
        let mut annex = project("mattxslv/annex");
        assert!(apply(&mut annex, &scan).is_none());
        assert_eq!((annex.source, annex.detected.as_deref()), (Some(Source::Program("annex".into())), Some("1.0.1")));

        let mut nod = project("n8n-io/nod");
        let found = apply(&mut nod, &scan).unwrap();
        assert_eq!((found.key.as_str(), nod.detected.is_none()), ("nod", true));
        answer(&mut nod, &found, false);
        assert!(apply(&mut nod, &scan).is_none() && nod.source.is_none());
        answer(&mut nod, &found, true);
        assert_eq!(nod.detected.as_deref(), Some("0.10.6"));
        // Uninstalling clears the detected version.
        assert!(apply(&mut nod, &scanned(vec![])).is_none());
        assert_eq!((nod.source, nod.detected), (None, None));
    }
    #[test]
    fn learns_the_program_from_an_installation() {
        let before = scanned(vec![program("a", "Runtime", "1", "")]);
        let after = scanned(vec![program("a", "Runtime", "1", ""), program("b", "Fancy Product", "2.0", "")]);
        let mut p = project("owner/tool");
        assert_eq!(apply_install(&mut p, &before, &after).unwrap().key, "b");
        let named = scanned(vec![program("a", "Runtime", "2", ""), program("c", "Tool", "2.0", "")]);
        assert!(apply_install(&mut p, &before, &named).is_none());
        assert_eq!(p.source, Some(Source::Program("c".into())));
    }
    #[test]
    fn keeps_a_chosen_file() {
        let mut p = project("owner/tool");
        p.source = Some(Source::File(r"C:\tool.exe".into()));
        let mut scan = scanned(vec![program("c", "Tool", "9", "")]);
        assert!(apply(&mut p, &scan).is_none());
        scan.files.push(FileVersion { path: r"C:\tool.exe".into(), version: "3.1".into() });
        apply(&mut p, &scan);
        assert_eq!(p.detected.as_deref(), Some("3.1"));
    }
    #[test]
    fn scans_this_computer() {
        let path = std::env::var("SystemRoot").unwrap() + r"\System32\curl.exe";
        let scan = scan(&[path.clone(), r"C:\no\such file.exe".into()]).unwrap();
        assert!(!scan.programs.is_empty());
        assert_eq!(scan.files[0].path, path);
        assert!(numbers(&scan.files[0].version).is_some());
        assert!(scan.files[1].version.is_empty());
    }
}
