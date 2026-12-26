//! Extensions from the repos you add. A repo's signing key is pinned when you add it, and every jar is checked against it.
//! Everything here blocks, so run it off the main thread.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Extensions installed before repos could be added came from keiyoushi, signed with this.
const OLD_KEY: &str = "9add655a78e96c4ec7a53ef89dccb557cb5d767489fac5e785d671a5a75d4da2";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Repo {
    /// The repo's index.json.
    pub url: String,
    pub name: String,
    /// SHA-256 of the signing certificate, as listed when the repo was added.
    pub key: String,
}

#[derive(Clone, Debug)]
pub struct Ext {
    pub pkg: String,
    pub name: String,
    pub version: String,
    /// "all" for multi-language extensions.
    pub langs: Vec<String>,
    pub nsfw: bool,
    /// Some of its sources are 18+, some aren't.
    pub mixed: bool,
    /// Ids of its sources, which is how a series saved from one finds it after the extension is removed.
    pub source_ids: Vec<String>,
    pub sites: Vec<String>,
    pub site: Option<String>,
    pub icon_url: String,
    jar_url: String,
    /// The signing key of the repo it came from.
    pub key: String,
    /// The originating repo index URL (used for strict store-locking on updates).
    pub repo_url: String,
}

impl Ext {
    /// An installed extension that none of your repos lists any more.
    pub fn orphan(pkg: &str, name: &str, version: &str, langs: Vec<String>, icon_url: String) -> Ext {
        Ext { pkg: pkg.into(), name: name.into(), version: version.into(), langs, nsfw: false, mixed: false, source_ids: vec![], sites: vec![], site: None, icon_url, jar_url: String::new(), key: String::new(), repo_url: String::new() }
    }

    #[cfg(test)]
    pub fn is_update_over(&self, have: &str) -> bool {
        self.is_update_over_from(have, None)
    }

    /// Strict store-locking: updates are only offered from the originating repo URL (never across repos
    /// and never over a sideloaded `"local"` extension). Legacy installs without a `.repo` sidecar fall
    /// back to signing-key enforcement in `install()` until their first locked update writes `.repo`.
    pub fn is_update_over_from(&self, have: &str, origin_repo: Option<&str>) -> bool {
        if self.key.is_empty() || self.version == have {
            return false;
        }
        match origin_repo.filter(|s| !s.is_empty()) {
            Some("local") => false,
            Some(orig) => !self.repo_url.is_empty() && self.repo_url == orig,
            None => true,
        }
    }
}

impl Ext {
    pub fn rows(&self) -> Vec<Ext> {
        if self.sites.is_empty() {
            return vec![self.clone()];
        }
        self.sites.iter().map(|s| Ext { name: s.clone(), site: Some(s.clone()), ..self.clone() }).collect()
    }
}

pub fn site_of(name: &str) -> String {
    match name.rsplit_once(" (") {
        Some((base, n)) if n.strip_suffix(')').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) => base.to_string(),
        _ => name.to_string(),
    }
}

fn split_sites(sources: &[(String, String)]) -> Vec<String> {
    let mut sites: Vec<String> = vec![];
    let mut split = false;
    for (lang, name) in sources {
        let site = site_of(name);
        split |= sources.iter().any(|(l, n)| l == lang && site_of(n) != site);
        if !sites.contains(&site) {
            sites.push(site);
        }
    }
    if split { sites } else { vec![] }
}

fn parse_url_scheme(raw: &str) -> Option<(&'static str, &str)> {
    let url = raw.trim();
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') {
        return None;
    }
    let (scheme, rest) = match url.get(..7).filter(|s| s.eq_ignore_ascii_case("http://")) {
        Some(_) => ("http", &url[7..]),
        None => {
            url.get(..8).filter(|s| s.eq_ignore_ascii_case("https://"))?;
            ("https", &url[8..])
        }
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = if authority.starts_with('[') {
        let end = authority.find(']')?;
        let inner = &authority[1..end];
        let after = &authority[end + 1..];
        if inner.is_empty() || (!after.is_empty() && !after.starts_with(':')) {
            return None;
        }
        inner
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() || host.contains("..") {
        return None;
    }
    Some((scheme, url))
}

fn is_http_url(raw: &str) -> bool {
    parse_url_scheme(raw).is_some()
}

fn is_https_url(raw: &str) -> bool {
    matches!(parse_url_scheme(raw), Some(("https", _)))
}

/// Extension icons come from a public HTTP(S) CDN, never from the local filesystem.
pub fn fetch_icon(url: &str) -> Result<Vec<u8>, String> {
    let Some((scheme, clean)) = parse_url_scheme(url) else {
        return Err(format!("Refusing non-HTTP icon URL: {url}"));
    };
    let profile = if scheme == "https" {
        crate::net::Profile::HttpsStrict
    } else {
        crate::net::Profile::IconHttp
    };
    let ag = crate::net::agent(profile);
    let res = crate::net::execute_with_retry(2, true, true, || {
        ag.get(clean).config().http_status_as_error(false).build().call()
    })
    .map_err(|e| format!("{}: {}", crate::net::redact_log(clean), crate::net::redact_log(&e.to_string())))?;
    crate::net::read_bytes_capped(res, 1024 * 1024)
}

/// Accepts index.min.json, repo.json or just the repo folder, since people paste any of them.
fn index_url(input: &str) -> String {
    let url = input.trim().trim_end_matches('/');
    let base = match url.rsplit_once('/') {
        Some((base, file)) if file.ends_with(".json") || file.ends_with(".pb") => base,
        _ => url,
    };
    format!("{base}/index.json")
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9" | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

fn is_valid_pkg(pkg: &str) -> bool {
    !pkg.is_empty()
        && pkg.len() <= 200
        && !pkg.starts_with('.')
        && !pkg.ends_with('.')
        && !pkg.contains("..")
        && pkg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_')
        && !is_windows_reserved(pkg)
}

fn sanitize_version(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 100
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.contains("..")
        || trimmed.contains(['/', '\\', ':', '\0'])
        || is_windows_reserved(trimmed)
    {
        return Err("Invalid extension version".into());
    }
    let clean = trimmed.replace('-', "_");
    if !clean.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'+') {
        return Err("Invalid extension version".into());
    }
    Ok(clean)
}

/// Reads a repo for the first time and remembers the key it's signed with.
pub fn add_repo(input: &str) -> Result<Repo, String> {
    let url = index_url(input);
    if !is_https_url(&url) {
        return Err("Repo addresses start with https://".into());
    }
    let text = get(&url)?.into_string()?;
    let index: Value = serde_json::from_str(&text).map_err(|_| format!("{url} isn't a repo index"))?;
    let key = index["signingKey"].as_str().filter(|k| is_hex64(k)).ok_or("This repo doesn't list a valid signing key")?.to_lowercase();
    let name = index["name"].as_str().unwrap_or("Repo").to_string();
    let list = parse_index(&text, &key, &url)?;
    if list.is_empty() {
        return Err(format!("This repo has no desktop (.jar) builds, so {} can't use its extensions", crate::ui::APP_NAME));
    }
    Ok(Repo { url, name, key })
}

/// Every repo's extensions, plus a line for each repo that failed.
pub fn fetch_index(repos: &[Repo], data_dir: &Path) -> (Vec<Ext>, Vec<String>) {
    let mut list = vec![];
    let mut errors = vec![];
    for repo in repos {
        let fetched = get(&repo.url).and_then(Body::into_string).and_then(|text| {
            let exts = parse_index(&text, &repo.key, &repo.url)?;
            save_index(&repo.url, &exts);
            Ok(exts)
        });
        match fetched {
            Ok(exts) => list.extend(exts),
            Err(e) => {
                errors.push(format!("{}: {e}", repo.name));
                list.extend(cached(repo, data_dir));
            }
        }
    }
    list.sort_by_key(|e| e.name.to_lowercase());
    (list, errors)
}

/// Lists in the cache database are one string with a line each.
fn lines(v: &[String]) -> String {
    v.join("\n")
}

fn unlines(s: String) -> Vec<String> {
    if s.is_empty() { vec![] } else { s.split('\n').map(str::to_string).collect() }
}

/// Remembers what a repo listed, in place of the last list.
fn save_index(url: &str, exts: &[Ext]) {
    crate::cache_db::with(|c| {
        let tx = c.unchecked_transaction()?;
        tx.execute("DELETE FROM repo_exts WHERE repo = ?1", [url])?;
        let mut put = tx.prepare(
            "INSERT INTO repo_exts(repo, pos, pkg, name, version, langs, nsfw, mixed, source_ids, sites, site, icon_url, jar_url, key) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        )?;
        for (i, e) in exts.iter().enumerate() {
            put.execute(rusqlite::params![url, i as i64, e.pkg, e.name, e.version, lines(&e.langs), e.nsfw, e.mixed, lines(&e.source_ids), lines(&e.sites), e.site, e.icon_url, e.jar_url, e.key])?;
        }
        drop(put);
        tx.commit()
    });
}

/// What a repo listed last time, only if it was listed under the key the repo has now.
fn load_index(url: &str, key: &str) -> Vec<Ext> {
    crate::cache_db::with(|c| {
        let mut q = c.prepare("SELECT pkg, name, version, langs, nsfw, mixed, source_ids, sites, site, icon_url, jar_url, key FROM repo_exts WHERE repo = ?1 AND key = ?2 ORDER BY pos")?;
        q.query_map([url, key], |r| {
            Ok(Ext {
                pkg: r.get(0)?,
                name: r.get(1)?,
                version: r.get(2)?,
                langs: unlines(r.get(3)?),
                nsfw: r.get(4)?,
                mixed: r.get(5)?,
                source_ids: unlines(r.get(6)?),
                sites: unlines(r.get(7)?),
                site: r.get(8)?,
                icon_url: r.get(9)?,
                jar_url: r.get(10)?,
                key: r.get(11)?,
                repo_url: url.to_string(),
            })
        })?
        .collect()
    })
    .unwrap_or_default()
}

/// The saved list, or the file older versions kept in its place, which is moved into the database the first time it's read.
fn cached(repo: &Repo, data_dir: &Path) -> Vec<Ext> {
    let saved = load_index(&repo.url, &repo.key);
    if !saved.is_empty() {
        return saved;
    }
    let file = legacy_file(data_dir, repo);
    let Some(exts) = std::fs::read_to_string(&file).ok().and_then(|t| parse_index(&t, &repo.key, &repo.url).ok()) else { return vec![] };
    save_index(&repo.url, &exts);
    let _ = std::fs::remove_file(file);
    exts
}

fn legacy_file(data_dir: &Path, repo: &Repo) -> PathBuf {
    let hash = crate::fnv(&repo.url);
    data_dir.join("repos").join(format!("{hash:016x}.json"))
}

pub fn cached_index(repos: &[Repo], data_dir: &Path) -> Vec<Ext> {
    let mut list: Vec<Ext> = repos.iter().flat_map(|r| cached(r, data_dir)).collect();
    list.sort_by_key(|e| e.name.to_lowercase());
    list
}

/// Extensions without a desktop build are left out, since the host only loads jars.
fn parse_index(text: &str, key: &str, repo_url: &str) -> Result<Vec<Ext>, String> {
    let index: Value = serde_json::from_str(text).map_err(|e| format!("repo index: {e}"))?;
    check_key(index["signingKey"].as_str(), key)?;
    let list: Vec<Ext> = index["extensionList"]["extensions"]
        .as_array()
        .ok_or("repo index has no extensions")?
        .iter()
        .filter_map(|e| {
            let mut langs: Vec<String> =
                e["sources"].as_array()?.iter().filter_map(|s| s["language"].as_str().map(str::to_string)).collect();
            let pairs: Vec<(String, String)> = e["sources"]
                .as_array()?
                .iter()
                .filter_map(|s| Some((s["language"].as_str()?.to_string(), s["name"].as_str()?.to_string())))
                .collect();
            langs.sort();
            langs.dedup();
            if langs.len() > 3 {
                langs = vec!["all".into()];
            }
            let pkg = e["packageName"].as_str()?.trim();
            if !is_valid_pkg(pkg) {
                return None;
            }
            let version = sanitize_version(e["versionName"].as_str()?).ok()?;
            let jar_url = e["resources"]["jarUrl"].as_str()?.trim();
            if !is_https_url(jar_url) {
                return None;
            }
            let raw_icon = e["resources"]["iconUrl"].as_str().unwrap_or_default().trim();
            let icon_url = if is_http_url(raw_icon) { raw_icon.to_string() } else { String::new() };
            Some(Ext {
                pkg: pkg.to_string(),
                name: e["name"].as_str()?.trim_start_matches("Tachiyomi: ").to_string(),
                version,
                langs,
                nsfw: e["contentWarning"] == "CONTENT_WARNING_NSFW",
                mixed: e["contentWarning"] == "CONTENT_WARNING_MIXED",
                source_ids: e["sources"].as_array()?.iter().filter_map(|s| s["id"].as_str().map(str::to_string)).collect(),
                sites: split_sites(&pairs),
                site: None,
                icon_url,
                jar_url: jar_url.to_string(),
                key: key.to_string(),
                repo_url: repo_url.to_string(),
            })
        })
        .collect();
    Ok(list)
}

fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("extensions")
}

/// Downloads the jar unless this version is already here, enforces strict store/key locking, and removes older versions.
pub fn install(ext: &Ext, data_dir: &Path) -> Result<PathBuf, String> {
    if !is_https_url(&ext.jar_url) {
        return Err("Refusing non-HTTPS extension download URL.".into());
    }
    if !is_hex64(&ext.key) {
        return Err("Refusing extension with an invalid signing key.".into());
    }
    check_origin_lock(&ext.pkg, &ext.repo_url, &ext.key, data_dir)?;
    let jar = jar_path(data_dir, &ext.pkg, &ext.version)?;
    if !jar.exists() || jar.with_extension("removed").exists() {
        let bytes = get(&ext.jar_url)?.into_bytes()?;
        write_jar(&jar, &bytes)?;
    }
    finish(&ext.pkg, &jar, &ext.key, &ext.repo_url, data_dir)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Local {
    pub path: PathBuf,
    pub pkg: String,
    pub name: String,
    pub version: String,
    pub key: String,
}

pub fn local_from(path: PathBuf, info: &Value) -> Result<Local, String> {
    let text = |k: &str| info[k].as_str().unwrap_or_default().to_string();
    let (pkg, key) = (text("pkg"), text("key"));
    let name = Some(text("name")).filter(|n| !n.is_empty()).unwrap_or_else(|| pkg.rsplit('.').next().unwrap_or(&pkg).to_string());
    // The file name is `<package>-<version>.jar`, so neither may hold a dash or traversal characters.
    let version = sanitize_version(&text("version")).map_err(|_| "This jar doesn't look like an extension")?;
    if !is_valid_pkg(&pkg) || !is_hex64(&key) {
        return Err("This jar doesn't look like an extension".into());
    }
    Ok(Local { path, pkg, name, version, key: key.to_lowercase() })
}

/// The icon is a URL or a file. Locks sideloaded extensions to `"local"` so repos can't overwrite them.
pub fn install_local(local: &Local, icon: &str, data_dir: &Path) -> Result<PathBuf, String> {
    check_origin_lock(&local.pkg, "local", &local.key, data_dir)?;
    let jar = jar_path(data_dir, &local.pkg, &local.version)?;
    if jar != local.path {
        write_jar(&jar, &std::fs::read(&local.path).map_err(|e| e.to_string())?)?;
    }
    let icon_file = jar.with_extension("icon");
    let _ = std::fs::remove_file(&icon_file);
    if !icon.trim().is_empty() {
        crate::fs_util::atomic_write(&icon_file, icon.trim()).map_err(|e| e.to_string())?;
    }
    finish(&local.pkg, &jar, &local.key, "local", data_dir)
}

fn check_origin_lock(pkg: &str, incoming_repo: &str, incoming_key: &str, data_dir: &Path) -> Result<(), String> {
    if incoming_repo.trim().is_empty() {
        return Err("Refusing extension install without an originating repo URL.".into());
    }
    for (p, existing) in installed(data_dir) {
        if p != pkg {
            continue;
        }
        let existing_key = key_for(&existing);
        if !existing_key.eq_ignore_ascii_case(incoming_key) {
            return Err("Extension is already installed with a different signing key; uninstall it first to switch sources.".into());
        }
        if let Some(orig) = repo_for(&existing) {
            if orig == "local" && incoming_repo != "local" {
                return Err("This extension was installed locally; uninstall it first before installing from a repo.".into());
            }
            if orig != "local" && incoming_repo == "local" {
                return Err("This extension came from a repo; uninstall it first before installing a local JAR.".into());
            }
            if orig != incoming_repo {
                return Err("Extension is locked to its originating repo; uninstall it first to switch repos.".into());
            }
        }
    }
    Ok(())
}

fn jar_path(data_dir: &Path, pkg: &str, version: &str) -> Result<PathBuf, String> {
    if !is_valid_pkg(pkg) {
        return Err("Invalid extension package name".into());
    }
    if version.contains('-') {
        return Err("Invalid extension version".into());
    }
    let clean_ver = sanitize_version(version)?;
    let dir = dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file_name = format!("{pkg}-{clean_ver}.jar");
    let path = dir.join(&file_name);
    if path.parent() != Some(dir.as_path()) || path.file_name().and_then(|f| f.to_str()) != Some(file_name.as_str()) {
        return Err("Extension path escapes extensions directory".into());
    }
    Ok(path)
}

fn write_jar(jar: &Path, bytes: &[u8]) -> Result<(), String> {
    crate::fs_util::atomic_write(jar, bytes).map_err(|e| e.to_string())
}

fn finish(pkg: &str, jar: &Path, key: &str, repo_url: &str, data_dir: &Path) -> Result<PathBuf, String> {
    let _ = std::fs::remove_file(jar.with_extension("removed"));
    crate::fs_util::atomic_write(&jar.with_extension("key"), key).map_err(|e| e.to_string())?;
    if !repo_url.trim().is_empty() {
        crate::fs_util::atomic_write(&jar.with_extension("repo"), repo_url.trim()).map_err(|e| e.to_string())?;
    }
    for (p, other) in installed(data_dir) {
        if p == pkg && other != jar {
            remove(&other);
        }
    }
    Ok(jar.to_path_buf())
}

fn remove(jar: &Path) {
    // Windows can't delete a jar the host has open, so it's marked here and swept at the next start
    if std::fs::remove_file(jar).is_err() && jar.exists() {
        let _ = crate::fs_util::atomic_write(&jar.with_extension("removed"), b"");
    } else {
        let _ = std::fs::remove_file(jar.with_extension("removed"));
    }
    let _ = std::fs::remove_file(jar.with_extension("key"));
    let _ = std::fs::remove_file(jar.with_extension("icon"));
    let _ = std::fs::remove_file(jar.with_extension("repo"));
}

/// Originating repo index URL (or `"local"` for sideloaded JARs), if recorded.
pub fn repo_for(jar: &Path) -> Option<String> {
    std::fs::read_to_string(jar.with_extension("repo")).ok().map(|r| r.trim().to_string()).filter(|r| !r.is_empty())
}

pub fn icon_for(jar: &Path) -> Option<String> {
    std::fs::read_to_string(jar.with_extension("icon")).ok().map(|i| i.trim().to_string()).filter(|i| !i.is_empty())
}

/// The key a jar must be signed with: the one its repo had when it was installed.
pub fn key_for(jar: &Path) -> String {
    std::fs::read_to_string(jar.with_extension("key")).map(|k| k.trim().to_lowercase()).unwrap_or_else(|_| OLD_KEY.into())
}

/// The version in `<package>-<version>.jar`.
pub fn version_of(jar: &Path) -> String {
    jar.file_stem().and_then(|f| f.to_str()).and_then(|f| f.rsplit_once('-')).map_or(String::new(), |(_, v)| v.to_string())
}

pub fn uninstall(pkg: &str, data_dir: &Path) {
    for (p, jar) in installed(data_dir) {
        if p == pkg {
            remove(&jar);
        }
    }
}

/// Retries deleting tombstoned JARs for `pkg` immediately after the host closes their classloader.
pub fn sweep_pkg(data_dir: &Path, pkg: &str) {
    for (p, jar) in jars(data_dir) {
        if p == pkg && jar.with_extension("removed").exists() {
            remove(&jar);
        }
    }
}

/// Installed jars, leaving out the ones waiting to be deleted.
pub fn installed(data_dir: &Path) -> Vec<(String, PathBuf)> {
    jars(data_dir).into_iter().filter(|(_, jar)| !jar.with_extension("removed").exists()).collect()
}

/// Deletes what couldn't be while the host had it open, so only call this before anything is loaded.
pub fn sweep(data_dir: &Path) {
    let all = jars(data_dir);
    let keyed = |jar: &Path| jar.with_extension("key").exists();
    for (pkg, jar) in &all {
        // Older builds lost the key but not the jar, which is only certain when another version has one
        let left_behind = !keyed(jar) && all.iter().any(|(p, other)| p == pkg && keyed(other));
        if left_behind || jar.with_extension("removed").exists() {
            remove(jar);
        }
    }
}

/// Every jar on disk, named `<package>-<version>.jar`.
fn jars(data_dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir(data_dir)) else { return vec![] };
    let mut list: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter_map(|p| Some((package_of(p.file_name()?.to_str()?)?, p)))
        .collect();
    list.sort();
    list
}

pub(crate) fn package_of(file: &str) -> Option<String> {
    Some(file.strip_suffix(".jar")?.rsplit_once('-')?.0.to_string())
}

/// A key other than the pinned one means the repo changed hands or was tampered with.
fn check_key(listed: Option<&str>, pinned: &str) -> Result<(), String> {
    if !is_hex64(pinned) {
        return Err("pinned signing key is invalid".into());
    }
    match listed {
        Some(k) if is_hex64(k) && k.eq_ignore_ascii_case(pinned) => Ok(()),
        Some(k) if !is_hex64(k) => Err("repo index has an invalid signingKey".into()),
        Some(k) => Err(format!(
            "this repo now lists a different signing key ({k}), so nothing from it will be installed. \
             It may have changed hands or been tampered with. Remove and re-add it only if you trust the new key."
        )),
        None => Err("repo index has no signingKey".into()),
    }
}

fn get(url: &str) -> Result<Body, String> {
    if !is_https_url(url) {
        return Err(format!("Refusing non-HTTPS URL: {url}"));
    }
    let ag = crate::net::agent(crate::net::Profile::Extension);
    crate::net::execute_with_retry(2, true, true, || {
        ag.get(url).config().http_status_as_error(false).build().call()
    })
    .map(Body)
    .map_err(|e| format!("{}: {}", crate::net::redact_log(url), crate::net::redact_log(&e.to_string())))
}

struct Body(ureq::http::Response<ureq::Body>);

impl Body {
    fn into_bytes(self) -> Result<Vec<u8>, String> {
        crate::net::read_bytes_capped(self.0, 64 * 1024 * 1024)
    }
    fn into_string(self) -> Result<String, String> {
        crate::net::read_string_capped(self.0, 64 * 1024 * 1024)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> Repo {
        Repo { url: "https://r.example/index.json".into(), name: "R".into(), key: "ab".repeat(32) }
    }

    /// Spelled out with no `..` so a new field stops this compiling until it's saved in `save_index` and read in `load_index`.
    fn ext(n: usize) -> Ext {
        Ext {
            pkg: format!("pkg.{n}"),
            name: format!("Ext {n}"),
            version: "1.4.2".into(),
            langs: vec!["en".into(), "ja".into()],
            nsfw: true,
            mixed: true,
            source_ids: vec!["11".into(), "22".into()],
            sites: vec!["a.example".into(), "b.example".into()],
            site: Some("a.example".into()),
            icon_url: "https://i.example/icon.png".into(),
            jar_url: "https://j.example/ext.jar".into(),
            key: repo().key,
            repo_url: repo().url,
        }
    }

    /// Opened once, since opening it again while another test is using it loses what that test saved
    fn open_test_cache() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| crate::cache_db::open(&std::env::temp_dir().join(format!("nano-cache-{}-exts.db", std::process::id()))));
    }

    #[test]
    fn a_saved_list_reads_back_whole_and_in_order() {
        open_test_cache();
        let list = vec![ext(2), ext(1), Ext { langs: vec![], source_ids: vec![], sites: vec![], site: None, nsfw: false, mixed: false, ..ext(3) }];
        save_index(&repo().url, &list);
        let back = load_index(&repo().url, &repo().key);
        assert_eq!(format!("{back:?}"), format!("{list:?}"), "a field was not saved, add it to save_index and load_index");
        save_index(&repo().url, &list[..1]);
        assert_eq!(load_index(&repo().url, &repo().key).len(), 1, "a new list replaces the old one");
        assert!(load_index(&repo().url, &"cd".repeat(32)).is_empty(), "a list saved under another key isn't trusted");
    }

    #[test]
    fn only_a_listed_extension_with_another_version_is_an_update() {
        assert!(ext(1).is_update_over("1.4.1"));
        assert!(!ext(1).is_update_over("1.4.2"));
        assert!(!Ext::orphan("p", "n", "1", vec![], String::new()).is_update_over("0.9"));
    }

    #[test]
    fn the_file_older_versions_kept_is_moved_into_the_database() {
        let dir = std::env::temp_dir().join(format!("nano-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = Repo { url: "https://legacy.example/index.json".into(), ..repo() };
        std::fs::create_dir_all(dir.join("repos")).unwrap();
        let index = serde_json::json!({ "signingKey": repo.key, "extensionList": { "extensions": [{
            "packageName": "pkg.old", "name": "Tachiyomi: Old", "versionName": "1.0",
            "sources": [{ "id": "5", "language": "en", "name": "Old" }], "resources": { "jarUrl": "https://j.example/old.jar" } }] } });
        let file = legacy_file(&dir, &repo);
        std::fs::write(&file, index.to_string()).unwrap();
        open_test_cache();
        assert_eq!(cached(&repo, &dir).iter().map(|e| e.pkg.as_str()).collect::<Vec<_>>(), ["pkg.old"]);
        assert!(!file.exists(), "the old file is gone once it's imported");
        assert_eq!(cached(&repo, &dir).len(), 1, "and the list now comes from the database");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_picked_jar_installs_under_its_own_key_and_replaces_older_versions() {
        let dir = std::env::temp_dir().join(format!("nano-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let picked = dir.join("mine.jar");
        std::fs::write(&picked, b"jar").unwrap();
        let info = |v: &str| serde_json::json!({ "pkg": "my.ext", "version": v, "name": "Mine", "key": "ab".repeat(32) });
        let old = local_from(picked.clone(), &info("1.0-beta")).unwrap();
        assert_eq!(old.version, "1.0_beta", "a dash would break the file name");
        install_local(&old, "", &dir).unwrap();
        let new = local_from(picked, &info("1.1")).unwrap();
        let jar = install_local(&new, " /tmp/icon.png ", &dir).unwrap();
        assert_eq!(installed(&dir), vec![("my.ext".to_string(), jar.clone())], "the older version is gone");
        assert_eq!(key_for(&jar), "ab".repeat(32));
        assert_eq!(icon_for(&jar).as_deref(), Some("/tmp/icon.png"));
        assert!(local_from(dir.join("x.jar"), &serde_json::json!({ "pkg": "../x", "key": "ab".repeat(32) })).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_the_pinned_key_is_accepted() {
        assert!(check_key(Some(OLD_KEY), OLD_KEY).is_ok());
        assert!(check_key(Some(&OLD_KEY.to_uppercase()), OLD_KEY).is_ok());
        assert!(check_key(Some("00".repeat(32).as_str()), OLD_KEY).unwrap_err().contains("different signing key"));
        assert!(check_key(None, OLD_KEY).is_err());
    }

    #[test]
    fn any_file_in_a_repo_folder_points_at_its_index() {
        let want = "https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.json";
        for input in [
            "https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.min.json",
            "https://raw.githubusercontent.com/keiyoushi/extensions/repo/repo.json",
            "https://raw.githubusercontent.com/keiyoushi/extensions/repo/",
            " https://raw.githubusercontent.com/keiyoushi/extensions/repo ",
        ] {
            assert_eq!(index_url(input), want);
        }
    }

    #[test]
    fn parses_the_index_and_jar_names() {
        let index = serde_json::json!({
            "signingKey": OLD_KEY,
            "extensionList": { "extensions": [
                { "name": "Tachiyomi: Zeta", "packageName": "a.zeta", "versionName": "1.4.2",
                  "contentWarning": "CONTENT_WARNING_NSFW", "resources": { "jarUrl": "https://x/z.jar" },
                  "sources": [{ "language": "en", "id": "11" }, { "language": "es" }, { "language": "en" }] },
                { "name": "Alpha", "packageName": "a.alpha", "versionName": "1.0",
                  "contentWarning": "CONTENT_WARNING_MIXED", "resources": { "jarUrl": "https://x/a.jar" },
                  "sources": [{ "language": "fr" }, { "language": "de" }, { "language": "it" }, { "language": "pt" }] }
            ]}
        });
        let mut list = parse_index(&index.to_string(), OLD_KEY, "https://r.example/index.json").unwrap();
        list.sort_by_key(|e| e.name.to_lowercase());
        assert_eq!(list.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["Alpha", "Zeta"]);
        assert_eq!(list[0].langs, ["all"]);
        assert_eq!(list[1].langs, ["en", "es"]);
        assert_eq!(list[1].source_ids, ["11"]);
        assert!(list[1].nsfw && !list[0].nsfw && list[0].mixed && !list[1].mixed);
        assert_eq!(package_of("eu.kanade.tachiyomi.extension.all.mangadex-1.6.4.jar").unwrap(), "eu.kanade.tachiyomi.extension.all.mangadex");
        assert_eq!(package_of("x.part"), None);
    }

    #[test]
    fn sweeps_jars_that_could_not_be_deleted() {
        let data = std::env::temp_dir().join(format!("nano-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(dir(&data)).unwrap();
        let file = |name: &str| dir(&data).join(name);
        for name in ["gone-1.jar", "gone-1.removed", "old-1.jar", "old-2.jar", "old-2.key", "legacy-1.jar"] {
            std::fs::write(file(name), "").unwrap();
        }
        let names = || installed(&data).into_iter().map(|(_, j)| j.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(), ["legacy-1.jar", "old-1.jar", "old-2.jar"]);
        sweep(&data);
        assert_eq!(names(), ["legacy-1.jar", "old-2.jar"]);
        assert!(!file("gone-1.jar").exists() && !file("gone-1.removed").exists() && !file("old-1.jar").exists());
        // A directory can't be removed as a file, which stands in for a locked jar
        std::fs::create_dir(file("held-1.jar")).unwrap();
        uninstall("held", &data);
        assert!(file("held-1.removed").exists() && !names().contains(&"held-1.jar".to_string()));
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn splits_sites_sharing_a_jar() {
        let src = |v: &[(&str, &str)]| v.iter().map(|(l, n)| (l.to_string(), n.to_string())).collect::<Vec<_>>();
        assert_eq!(split_sites(&src(&[("en", "LewdManhwa"), ("en", "Toonx"), ("en", "Toonz")])), ["LewdManhwa", "Toonx", "Toonz"]);
        assert!(split_sites(&src(&[("all", "Komga"), ("all", "Komga (2)"), ("all", "Komga (3)")])).is_empty());
        assert!(split_sites(&src(&[("en", "MangaToon"), ("es", "MangaToon"), ("fr", "MangaToon")])).is_empty());
        assert!(split_sites(&src(&[("en", "Site"), ("es", "Sitio")])).is_empty());
        assert_eq!(site_of("Shadow Manga (+18)"), "Shadow Manga (+18)");
    }

    #[test]
    fn blocks_local_and_malformed_icon_urls() {
        for bad in [
            r"C:\Windows\System32\drivers\etc\hosts",
            "/etc/passwd",
            r"\\attacker\share\icon.png",
            "file:///etc/passwd",
            "httpfoo://evil.example/icon.png",
            "https://user@evil.example/icon.png",
            "https://evil.example/icon.png\nX-Injected: 1",
            "",
        ] {
            assert!(!is_http_url(bad), "expected reject for {bad}");
            assert!(fetch_icon(bad).is_err(), "fetch_icon must reject {bad}");
        }
        assert!(is_http_url("http://cdn.example/icon.png"));
        assert!(is_http_url("https://cdn.example/icon.png"));
        assert!(is_https_url("https://cdn.example/icon.png"));
        assert!(!is_https_url("http://cdn.example/icon.png"));
    }

    #[test]
    fn rejects_traversal_reserved_and_insecure_repo_entries() {
        let index = serde_json::json!({
            "signingKey": OLD_KEY,
            "extensionList": { "extensions": [
                { "name": "BadPkg", "packageName": "../evil", "versionName": "1.0", "resources": { "jarUrl": "https://x/a.jar" }, "sources": [{ "language": "en", "name": "A" }] },
                { "name": "BadVer", "packageName": "a.ok", "versionName": "../1.0", "resources": { "jarUrl": "https://x/a.jar" }, "sources": [{ "language": "en", "name": "A" }] },
                { "name": "EmptyVer", "packageName": "a.ok2", "versionName": "", "resources": { "jarUrl": "https://x/a.jar" }, "sources": [{ "language": "en", "name": "A" }] },
                { "name": "Reserved", "packageName": "CON", "versionName": "1.0", "resources": { "jarUrl": "https://x/a.jar" }, "sources": [{ "language": "en", "name": "A" }] },
                { "name": "HttpJar", "packageName": "a.http", "versionName": "1.0", "resources": { "jarUrl": "http://x/a.jar" }, "sources": [{ "language": "en", "name": "A" }] },
                { "name": "Good", "packageName": "a.good", "versionName": "1.2-beta", "resources": { "jarUrl": "https://x/g.jar", "iconUrl": "/etc/passwd" }, "sources": [{ "language": "en", "name": "G" }] }
            ]}
        });
        let list = parse_index(&index.to_string(), OLD_KEY, "https://r.example/index.json").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].pkg, "a.good");
        assert_eq!(list[0].version, "1.2_beta");
        assert_eq!(list[0].icon_url, "", "local icon path in repo index must be stripped");

        let bad_key = "zz".repeat(32);
        assert!(check_key(Some(&bad_key), &bad_key).is_err());
        assert!(local_from(PathBuf::from("x.jar"), &serde_json::json!({ "pkg": "a.b", "version": "../1", "key": OLD_KEY })).is_err());
        assert!(local_from(PathBuf::from("x.jar"), &serde_json::json!({ "pkg": "a.b", "version": "1.0", "key": bad_key })).is_err());
        assert!(jar_path(Path::new("."), "a.b", "1.0/../../x").is_err());
        assert!(jar_path(Path::new("."), "a.b", "1.0-beta").is_err());
        assert!(get("http://insecure.example/index.json").is_err());
    }

    #[test]
    fn store_locking_blocks_cross_repo_and_local_overwrites() {
        let data = std::env::temp_dir().join(format!("nano-store-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(dir(&data)).unwrap();
        let jar_a = jar_path(&data, "pkg.lock", "1.0").unwrap();
        std::fs::write(&jar_a, b"jar").unwrap();
        finish("pkg.lock", &jar_a, OLD_KEY, "https://repo-a.example/index.json", &data).unwrap();
        assert_eq!(repo_for(&jar_a).as_deref(), Some("https://repo-a.example/index.json"));

        let same_repo = Ext { pkg: "pkg.lock".into(), version: "1.1".into(), key: OLD_KEY.into(), repo_url: "https://repo-a.example/index.json".into(), ..ext(1) };
        let other_repo = Ext { pkg: "pkg.lock".into(), version: "1.1".into(), key: OLD_KEY.into(), repo_url: "https://repo-b.example/index.json".into(), ..ext(1) };
        let diff_key = Ext { pkg: "pkg.lock".into(), version: "1.1".into(), key: "cd".repeat(32), repo_url: "https://repo-a.example/index.json".into(), ..ext(1) };

        assert!(same_repo.is_update_over_from("1.0", Some("https://repo-a.example/index.json")));
        assert!(!other_repo.is_update_over_from("1.0", Some("https://repo-a.example/index.json")));
        assert!(!same_repo.is_update_over_from("1.0", Some("local")));
        assert!(check_origin_lock("pkg.lock", "https://repo-a.example/index.json", OLD_KEY, &data).is_ok());
        assert!(check_origin_lock("pkg.lock", "https://repo-b.example/index.json", OLD_KEY, &data).is_err());
        assert!(check_origin_lock("pkg.lock", "", OLD_KEY, &data).is_err());
        assert!(check_origin_lock("pkg.lock", "local", OLD_KEY, &data).is_err());
        assert!(check_origin_lock("pkg.lock", "https://repo-a.example/index.json", &diff_key.key, &data).is_err());

        uninstall("pkg.lock", &data);
        assert!(!jar_a.with_extension("repo").exists());

        // Local install locks against repo updates.
        let picked = data.join("local.jar");
        std::fs::write(&picked, b"jar").unwrap();
        let local = Local { path: picked, pkg: "pkg.lock".into(), name: "Lock".into(), version: "1.0".into(), key: OLD_KEY.into() };
        let installed_local = install_local(&local, "", &data).unwrap();
        assert_eq!(repo_for(&installed_local).as_deref(), Some("local"));
        assert!(check_origin_lock("pkg.lock", "https://repo-a.example/index.json", OLD_KEY, &data).is_err());
        assert!(check_origin_lock("pkg.lock", "local", OLD_KEY, &data).is_ok());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    #[ignore = "needs the network"]
    fn adds_keiyoushi_from_its_mihon_address() {
        let repo = add_repo("https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.min.json").unwrap();
        assert_eq!(repo.key, OLD_KEY);
        let dir = std::env::temp_dir().join("nano-repo-test");
        let (list, errors) = fetch_index(&[repo], &dir);
        assert!(errors.is_empty() && list.len() > 100);
    }
}
