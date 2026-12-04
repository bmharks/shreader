//! Opening links in a chosen Firefox profile.
//!
//! Handed a link the usual way (the desktop portal or `xdg-open`), Firefox
//! with several profiles asks which one to open it in. Started with
//! `--profile <dir>` it doesn't ask: the link opens in a new tab of that
//! profile's window if it's running, otherwise Firefox starts with it.
//!
//! Profiles are listed from `profiles.ini`, and from the profile manager's
//! database (`Profile Groups/<StoreID>.sqlite`) for profiles made with the
//! newer profile manager, which only appear there, under the names shown in
//! Firefox's own menu.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A Firefox profile: the name Firefox shows and its directory
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirefoxProfile {
    pub name: String,
    pub dir: PathBuf,
}

/// Where Firefox keeps its profiles: the XDG location newer versions use,
/// then the older ~/.mozilla
fn firefox_roots() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    config
        .map(|c| c.join("mozilla/firefox"))
        .into_iter()
        .chain(home.map(|h| h.join(".mozilla/firefox")))
        .collect()
}

/// The profiles of the Firefox installed for this user, in the order
/// Firefox lists them. Empty if there's no Firefox.
pub fn firefox_profiles() -> Vec<FirefoxProfile> {
    firefox_roots()
        .into_iter()
        .find(|root| root.join("profiles.ini").is_file())
        .map(|root| profiles_in(&root))
        .unwrap_or_default()
}

/// The profiles listed under `root` (a directory with a profiles.ini)
fn profiles_in(root: &Path) -> Vec<FirefoxProfile> {
    let Ok(ini) = std::fs::read_to_string(root.join("profiles.ini")) else {
        return Vec::new();
    };
    let sections = parse_ini(&ini);
    let mut profiles = Vec::new();

    // Profile manager groups first: their names are the ones Firefox shows
    let store_ids: HashSet<&str> =
        sections.iter().filter_map(|(_, keys)| value(keys, "StoreID")).collect();
    for store_id in store_ids {
        profiles.extend(group_profiles(root, store_id));
    }

    for (section, keys) in &sections {
        if !section.starts_with("Profile") {
            continue;
        }
        let (Some(name), Some(path)) = (value(keys, "Name"), value(keys, "Path")) else {
            continue;
        };
        let dir = if value(keys, "IsRelative") == Some("0") { PathBuf::from(path) } else { root.join(path) };
        if !profiles.iter().any(|p: &FirefoxProfile| p.dir == dir) {
            profiles.push(FirefoxProfile { name: name.to_string(), dir });
        }
    }
    profiles.retain(|p| p.dir.is_dir());
    profiles
}

/// The profiles in a profile manager group. Firefox may have the database
/// open: it's only read.
fn group_profiles(root: &Path, store_id: &str) -> Vec<FirefoxProfile> {
    use rusqlite::{Connection, OpenFlags};
    // A StoreID names a file: nothing that could reach outside the folder
    if store_id.is_empty() || !store_id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Vec::new();
    }
    let path = root.join("Profile Groups").join(format!("{}.sqlite", store_id));
    let read = || -> rusqlite::Result<Vec<FirefoxProfile>> {
        let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.busy_timeout(Duration::from_millis(500))?;
        let mut stmt = conn.prepare("SELECT name, path FROM Profiles ORDER BY id")?;
        let rows = stmt.query_map([], |row| {
            let (name, dir): (String, String) = (row.get(0)?, row.get(1)?);
            Ok(FirefoxProfile { name, dir: root.join(dir) })
        })?;
        rows.collect()
    };
    if !path.is_file() {
        return Vec::new();
    }
    read().unwrap_or_else(|e| {
        tracing::debug!("Couldn't read Firefox's profile list {}: {}", path.display(), e);
        Vec::new()
    })
}

/// `[Section]`s and their `key=value` lines, in order
fn parse_ini(ini: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for line in ini.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            sections.push((name.to_string(), Vec::new()));
        } else if let (Some((key, val)), Some((_, keys))) = (line.split_once('='), sections.last_mut()) {
            keys.push((key.trim().to_string(), val.trim().to_string()));
        }
    }
    sections
}

fn value<'a>(keys: &'a [(String, String)], key: &str) -> Option<&'a str> {
    keys.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// Opens `link` in the Firefox profile in `dir`. Doesn't wait for Firefox
/// to quit: started for the link, it's the browser window from then on.
pub async fn open_in_firefox(dir: &Path, link: &url::Url) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("The Firefox profile in {} no longer exists", dir.display()));
    }
    let mut command = tokio::process::Command::new("firefox");
    command
        .arg("--profile")
        .arg(dir)
        .arg(link.as_str())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // Its own process group, so it isn't stopped along with Shreader
        .process_group(0);
    let mut child = command.spawn().map_err(|e| format!("Couldn't start Firefox: {}", e))?;
    // With the profile already open, Firefox hands the link over and exits
    // at once; a failure shows the same way. Still running after a moment,
    // it's the new browser window.
    match tokio::time::timeout(Duration::from_secs(3), child.wait()).await {
        Ok(Ok(status)) if !status.success() => Err(format!("Firefox couldn't open the link ({})", status)),
        Ok(Err(e)) => Err(format!("Couldn't start Firefox: {}", e)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Profiles from profiles.ini and from a profile manager group, each
    /// once, under the group's names
    #[test]
    fn lists_profiles_from_the_ini_and_the_profile_manager() {
        let root = std::env::temp_dir().join(format!("shreader-firefox-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["aaa.default-release", "bbb.default", "ccc.Profile 1"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(
            root.join("profiles.ini"),
            "[General]\nStartWithLastProfile=1\n\n\
             [Profile0]\nName=default-release\nIsRelative=1\nPath=aaa.default-release\nStoreID=c0df0c58\n\n\
             [Profile1]\nName=default\nIsRelative=1\nPath=bbb.default\nDefault=1\n\n\
             [Profile2]\nName=gone\nIsRelative=1\nPath=zzz.gone\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("Profile Groups")).unwrap();
        let group = rusqlite::Connection::open(root.join("Profile Groups/c0df0c58.sqlite")).unwrap();
        group
            .execute_batch(
                "CREATE TABLE Profiles (id INTEGER PRIMARY KEY, path TEXT, name TEXT);
                 INSERT INTO Profiles VALUES (1, 'aaa.default-release', 'Original profile'), (2, 'ccc.Profile 1', 'Jobs');",
            )
            .unwrap();
        drop(group);

        let names: Vec<(String, PathBuf)> = profiles_in(&root).into_iter().map(|p| (p.name, p.dir)).collect();
        assert_eq!(
            names,
            [
                ("Original profile".to_string(), root.join("aaa.default-release")),
                ("Jobs".to_string(), root.join("ccc.Profile 1")),
                ("default".to_string(), root.join("bbb.default")),
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
