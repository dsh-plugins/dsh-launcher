// Plugin marketplace: fetches the plugin catalog from the market API and
// exposes per-channel versions (stable = releases/latest, beta =
// pre-releases/next, alpha = latest commit) plus install/enable plumbing.

use crate::config::{
    default_plugin_sources, new_id, sanitize_name, Confidence, DshInstance, PluginSourceConfig,
    SourceKind,
};
use crate::market_index::LocalizedText;
use crate::AppState;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use tauri::{AppHandle, Manager, State};

const NPM_REGISTRY: &str = "https://registry.npmjs.org";

/// Environment override for the enabled plugin sources (issue #46). Comma-
/// separated entries; each is either `url` or `id|kind|url`. Replaces the
/// persisted list for this process only (never written back to config.json).
const PLUGIN_SOURCES_ENV: &str = "DSHLAUNCHER_PLUGIN_SOURCES";

/// Public OAuth App client id used to boost unauthenticated GitHub API quota
/// from 60 to 5000 requests/hour (an anonymous client-id parameter, no
/// authorization or token storage required). App: "DSH Launcher".
const GITHUB_CLIENT_ID: &str = "Ov23li6vtlVd83282YL6";

/// Build a GitHub API URL with the anonymous client-id quota boost.
/// `pub(crate)` so `update.rs` (launcher self-update check) can reuse the
/// same quota-boosted endpoint instead of the rate-limited `releases.atom`.
pub(crate) fn github_api_url(path: &str) -> String {
    let sep = if path.contains('?') { '&' } else { '?' };
    format!("https://api.github.com{path}{sep}client_id={GITHUB_CLIENT_ID}")
}

// ---------------------------------------------------------------------------
// Market catalog
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarketPluginDescription {
    pub language: String,
    pub content: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarketPluginUrls {
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub issues: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarketPluginRelationship {
    /// The market JSON uses `type`; we expose it to the frontend as `kind`.
    #[serde(alias = "type")]
    pub kind: String,
    pub id: String,
    pub versions: serde_json::Value,
}

/// description can be a plain string or a localized list; normalise both.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MarketDescription {
    Plain(String),
    Localized(Vec<MarketPluginDescription>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarketPlugin {
    #[serde(default)]
    pub catalog: Option<crate::market_index::IndexPlugin>,
    pub id: String,
    /// 官方索引与插件市场可以给出多语言名称，社区目录只提供单语言文本。
    #[serde(default)]
    pub name: LocalizedText,
    #[serde(default)]
    pub description: Option<MarketDescription>,
    #[serde(default)]
    pub support_versions: Option<serde_json::Value>,
    #[serde(default)]
    pub urls: Option<MarketPluginUrls>,
    #[serde(default)]
    pub relationship: Option<Vec<MarketPluginRelationship>>,
    /// Id of the source this entry came from (issue #46): a built-in id like
    /// "dsh-plugins" / "awesome-dsh-plugin" / "dshget" / "github-topic", or a
    /// user-defined id. Defaults to the primary catalog so old cached/frontend
    /// payloads without the field stay valid.
    #[serde(default = "default_source_id")]
    pub source: String,
    /// Credibility tier of the winning source; see `Confidence`.
    #[serde(default)]
    pub confidence: Confidence,
    /// Every source id that lists this plugin (attribution union after dedup).
    #[serde(default)]
    pub sources: Vec<String>,
    /// `owner/repo` hint so version resolution (alpha channel) and alpha
    /// installs work for entries that are not in any static catalog.
    #[serde(default)]
    pub repo: Option<String>,
    /// Upstream verification status (dshget), passed through verbatim.
    #[serde(default)]
    pub verification: Option<String>,
    /// Community-catalog extras (absent for the primary catalog).
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub stars: Option<u64>,
    #[serde(default)]
    pub downloads: Option<u64>,
}

/// 来源刷新失败时保留来源标识及缓存状态，供市场页面说明数据完整性。
#[derive(Clone, Debug, Serialize)]
pub struct MarketSourceWarning {
    pub source_id: String,
    pub error: String,
    pub cached: bool,
}

/// 插件列表和本次刷新警告一起返回，部分来源失败时仍可浏览其余插件。
#[derive(Debug, Serialize)]
pub struct MarketResult {
    pub plugins: Vec<MarketPlugin>,
    pub warnings: Vec<MarketSourceWarning>,
}

fn default_source_id() -> String {
    "dsh-plugins".to_string()
}

// ---------------------------------------------------------------------------
// Community catalog (awesome-dsh-plugin.com)
// ---------------------------------------------------------------------------

/// One entry in the awesome-dsh-plugin catalog. Only the fields the launcher
/// consumes are modelled; the rest (page/url/added/…) are ignored.
#[derive(Clone, Debug, Deserialize)]
struct AwesomePlugin {
    name: String,
    #[serde(default)]
    url: Option<String>,
    /// Bilingual description { en, zh }.
    #[serde(default)]
    description: Option<AwesomeDescription>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    stars: Option<u64>,
    #[serde(default)]
    downloads: Option<u64>,
    /// The install command line, e.g.
    /// `dsh plugin --profile web add @scope/pkg` (npm) or
    /// `dsh plugin --profile web add github:owner/repo` (GitHub).
    install: String,
}

#[derive(Clone, Debug, Deserialize)]
struct AwesomeDescription {
    #[serde(default)]
    en: Option<String>,
    #[serde(default)]
    zh: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct AwesomeCatalog {
    #[serde(default)]
    plugins: Vec<AwesomePlugin>,
}

/// Parses the `install` command line of an awesome-dsh-plugin entry into the
/// launcher's plugin id: an npm package spec (`@scope/pkg`), a GitHub spec
/// (`github:owner/repo`, optionally with `#path:<subdir>` for a plugin living
/// in a monorepo subdirectory), or a tarball URL (`tgz:https://…x.tgz`).
/// Returns None for anything we cannot drive.
///
/// The recognised shape is `dsh plugin --profile <name> add <target>` with
/// arbitrary flags tolerated; `<target>` is taken verbatim (surrounding
/// quotes stripped), so a trailing `@version` on an npm target is kept (the
/// version resolver splits it later).
fn parse_awesome_install(install: &str) -> Option<String> {
    let tokens: Vec<&str> = install.split_whitespace().collect();
    // Find the `add` subcommand; the install target is the next token.
    let pos = tokens.iter().position(|t| *t == "add")?;
    let target = tokens
        .get(pos + 1)?
        .trim()
        .trim_matches('"')
        .trim_matches('\'');
    if target.is_empty() {
        return None;
    }
    if let Some(rest) = target.strip_prefix("github:") {
        let (repo, subpath) = parse_github_body(rest)?;
        return Some(match subpath {
            Some(p) => format!("github:{repo}#path:{p}"),
            None => format!("github:{repo}"),
        });
    }
    // URL tarball (e.g. a GitHub release asset): pnpm installs it verbatim,
    // but it has no registry/channel metadata — the id is `tgz:<url>`.
    if (target.starts_with("https://") || target.starts_with("http://"))
        && (target.ends_with(".tgz") || target.ends_with(".tar.gz"))
    {
        return Some(format!("tgz:{target}"));
    }
    // npm target: a bare or scoped package name, optionally @version.
    // Reject anything with a scheme/host (not a plain registry spec).
    if target.contains("://") || target.contains(' ') {
        return None;
    }
    Some(target.to_string())
}

/// Splits the body of a `github:` spec (`owner/repo`, optionally followed by
/// `#path:<subdir>`) into its repo and subdirectory parts. Returns None when
/// the repo part is not exactly `owner/repo`, or when the fragment is
/// anything other than a `path:` — a committish is install-time state, not
/// part of the plugin's identity.
fn parse_github_body(body: &str) -> Option<(String, Option<String>)> {
    let (repo, frag) = match body.split_once('#') {
        Some((r, f)) => (r, Some(f)),
        None => (body, None),
    };
    let repo = repo.trim_end_matches(".git").trim_end_matches('/');
    // Must be owner/repo with both parts present.
    let mut parts = repo.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(o), Some(r), None) if !o.is_empty() && !r.is_empty() => {}
        _ => return None,
    }
    let subpath = match frag {
        None => None,
        Some(f) => {
            let p = f.strip_prefix("path:")?.trim_matches('/');
            if p.is_empty() {
                return None;
            }
            Some(p.to_string())
        }
    };
    Some((repo.to_string(), subpath))
}

/// Parses a launcher plugin id of the form `github:owner/repo` or
/// `github:owner/repo#path:<subdir>` into (repo, subdir).
pub(crate) fn parse_github_id(id: &str) -> Option<(String, Option<String>)> {
    parse_github_body(id.strip_prefix("github:")?)
}

/// Builds the pnpm install spec for a git-hosted plugin: the repo at `git_ref`
/// (a commit sha for alpha, a release tag for stable/beta), plus
/// `&path:<subdir>` for monorepo plugins (pnpm splits the fragment on '&').
pub(crate) fn github_install_spec(repo: &str, git_ref: &str, subpath: Option<&str>) -> String {
    match subpath {
        Some(p) => format!("github:{repo}#{git_ref}&path:{p}"),
        None => format!("github:{repo}#{git_ref}"),
    }
}

/// Builds a localized bilingual description out of an `{ en, zh }` pair.
fn description_from(en: Option<&str>, zh: Option<&str>) -> Option<MarketDescription> {
    let mut list = Vec::new();
    if let Some(en) = en {
        list.push(MarketPluginDescription {
            language: "en".to_string(),
            content: en.to_string(),
        });
    }
    if let Some(zh) = zh {
        list.push(MarketPluginDescription {
            language: "zh".to_string(),
            content: zh.to_string(),
        });
    }
    if list.is_empty() {
        None
    } else {
        Some(MarketDescription::Localized(list))
    }
}

/// Best-effort `owner/repo` hint from a catalog entry: the install target id
/// (for `github:` ids) or the entry's repository/page URL.
fn repo_hint_of(id: &str, url: Option<&str>) -> Option<String> {
    if let Some((repo, _)) = parse_github_id(id) {
        return Some(repo);
    }
    let url = url?;
    if let Some(pos) = url.find("github.com/") {
        let tail = &url[pos + "github.com/".len()..];
        let tail = tail.trim_end_matches(".git").trim_end_matches('/');
        let mut parts = tail.split('/');
        if let (Some(owner), Some(name)) = (parts.next(), parts.next()) {
            if !owner.is_empty() && !name.is_empty() {
                return Some(format!("{owner}/{name}"));
            }
        }
    }
    None
}

/// 数组目录的语言键可能带地区大小写，展示前统一为小写；空名称回退为包名。
fn normalized_name(mut plugin: MarketPlugin) -> MarketPlugin {
    plugin.name = plugin.name.normalized();
    if plugin.name.is_empty() {
        plugin.name = LocalizedText::Text(plugin.id.clone());
    }
    plugin
}

/// Stamps an entry with the source it came from and that source's credibility.
fn tag_entry(mp: &mut MarketPlugin, src: &PluginSourceConfig) {
    mp.source = src.id.clone();
    mp.confidence = src.confidence;
    if !mp.sources.contains(&src.id) {
        mp.sources.insert(0, src.id.clone());
    }
}

/// Converts one awesome-dsh-plugin entry into a `MarketPlugin`, or None when
/// its `install` line cannot be resolved to a drivable plugin id.
fn awesome_to_market(p: &AwesomePlugin) -> Option<MarketPlugin> {
    let id = parse_awesome_install(&p.install)?;
    let description = p
        .description
        .as_ref()
        .and_then(|d| description_from(d.en.as_deref(), d.zh.as_deref()));
    let urls = p.url.as_ref().map(|u| MarketPluginUrls {
        homepage: None,
        repository: Some(u.clone()),
        issues: None,
    });
    let repo = repo_hint_of(&id, p.url.as_deref());
    Some(MarketPlugin {
        catalog: None,
        id,
        name: LocalizedText::Text(p.name.clone()),
        description,
        support_versions: None,
        urls,
        relationship: None,
        source: default_source_id(),
        confidence: Confidence::default(),
        sources: Vec::new(),
        repo,
        verification: None,
        category: p.category.clone(),
        stars: p.stars,
        downloads: p.downloads,
    })
}

// ---------------------------------------------------------------------------
// DSH Get catalog (dshget-data/catalog.json)
// ---------------------------------------------------------------------------

/// One entry in the DSH Get aggregated catalog. Only the fields the launcher
/// consumes are modelled; `install` uses the same shape as awesome's, so
/// `parse_awesome_install` handles it directly.
#[derive(Clone, Debug, Deserialize)]
struct DshGetPlugin {
    name: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    description: Option<AwesomeDescription>,
    #[serde(default)]
    stars: Option<u64>,
    /// e.g. `dsh plugin --profile web add github:owner/repo`.
    install: String,
    /// Upstream catalogs this entry was aggregated from (attribution).
    #[serde(default)]
    sources: Vec<String>,
    #[serde(default)]
    verification: Option<String>,
    #[serde(default = "default_true")]
    installable: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct DshGetCatalog {
    #[serde(default)]
    plugins: Vec<DshGetPlugin>,
}

fn default_true() -> bool {
    true
}

/// Converts one DSH Get entry into a `MarketPlugin`. Entries the catalog marks
/// as not installable are dropped, and so are entries dshget's own review
/// pipeline rejected: a "rejected" verdict is an active negative signal, so
/// they must not surface as installable Aggregated entries (issue #46 review;
/// the live catalog carries 200+ rejected-but-installable entries).
fn dshget_to_market(p: &DshGetPlugin) -> Option<MarketPlugin> {
    if !p.installable {
        return None;
    }
    if p.verification
        .as_deref()
        .map(|v| v.trim().eq_ignore_ascii_case("rejected"))
        .unwrap_or(false)
    {
        return None;
    }
    let id = parse_awesome_install(&p.install)?;
    let description = p
        .description
        .as_ref()
        .and_then(|d| description_from(d.en.as_deref(), d.zh.as_deref()));
    let urls = p.url.as_ref().map(|u| MarketPluginUrls {
        homepage: None,
        repository: Some(u.clone()),
        issues: None,
    });
    let repo = repo_hint_of(&id, p.url.as_deref());
    Some(MarketPlugin {
        catalog: None,
        id,
        name: LocalizedText::Text(p.name.clone()),
        description,
        support_versions: None,
        urls,
        relationship: None,
        source: default_source_id(),
        confidence: Confidence::default(),
        sources: p.sources.clone(),
        repo,
        verification: p.verification.clone(),
        category: p.category.clone(),
        stars: p.stars,
        downloads: None,
    })
}

// ---------------------------------------------------------------------------
// GitHub topic live discovery (issue #46, channel C)
// ---------------------------------------------------------------------------

const TOPIC_QUERY: &str = "topic:dsh-plugin";
const TOPIC_PER_PAGE: u32 = 100;
/// Page budget: the search API is heavily rate-limited (~30 req/min), so we
/// never page deeper than this per refresh.
const TOPIC_MAX_PAGES: u32 = 2;
/// Probe budget: repos whose name is not self-identifying are checked against
/// their raw manifest, but only this many per refresh.
const TOPIC_MAX_PROBES: usize = 30;

/// Repos/orgs that carry the topic but are not installable plugins: DeepSeek's
/// own core repos, catalogs/aggregators, and the launcher itself. Matched
/// case-insensitively against `owner/repo` (exact, or as an owner prefix).
const TOPIC_DENYLIST: &[&str] = &[
    "deepseek-ai",
    "dsh-plugins/dsh-launcher",
    "bobby-sheng/dshget-data",
    "bobby-sheng/dshget-plugin",
    "omdsh-dev/dsh-hub-workshop",
    "hrhgit/deepseek-harness-plugin-manager",
];

fn topic_denied(full_name: &str) -> bool {
    let lower = full_name.to_lowercase();
    let owner = lower.split('/').next().unwrap_or("");
    TOPIC_DENYLIST.iter().any(|d| {
        let d = d.to_lowercase();
        lower == d || owner == d || lower.starts_with(&format!("{d}/"))
    })
}

/// Strong heuristic: the repo name announces itself as a DSH plugin.
fn name_looks_like_plugin(name: &str) -> bool {
    let n = name.to_lowercase();
    n.starts_with("dsh-") || n.starts_with("dsh_") || n.contains("dsh-plugin")
}

/// Pure denoise decision for one topic candidate: it must not be denylisted and
/// must either self-identify by name or carry a DSH plugin manifest (checked
/// separately over the network).
fn topic_entry_accepted(name: &str, owner: &str, has_manifest: bool) -> bool {
    let full = format!("{owner}/{name}");
    if topic_denied(&full) || is_core_package(&format!("github:{full}")) {
        return false;
    }
    name_looks_like_plugin(name) || has_manifest
}

/// Fetches one search page with bounded exponential backoff.
async fn topic_search_page(page: u32) -> Result<Vec<serde_json::Value>, String> {
    let url = github_api_url(&format!(
        "/search/repositories?q={TOPIC_QUERY}&sort=updated&order=desc&per_page={TOPIC_PER_PAGE}&page={page}"
    ));
    let mut delay_ms = 1000u64;
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            delay_ms *= 2;
        }
        match fetch_json(&url, 8 * 1024 * 1024).await {
            Ok(v) => {
                return Ok(v
                    .get("items")
                    .and_then(|i| i.as_array())
                    .cloned()
                    .unwrap_or_default())
            }
            Err(e) => {
                crate::log_warn!(
                    "GitHub topic 搜索第 {page} 页失败(第 {} 次): {e}",
                    attempt + 1
                );
                last_err = e;
            }
        }
    }
    Err(last_err)
}

/// Probes a repo's default branch (`HEAD` on raw.githubusercontent, so no extra
/// API call) for a DSH plugin manifest: `package.json` declaring a `dsh.bundle`,
/// or a `cordis.patch.yml`.
async fn repo_has_dsh_manifest(full_name: &str) -> bool {
    // Probes are best-effort and numerous, so use a much shorter timeout than
    // the catalog fetches: a stalled CDN must not stall the whole refresh.
    let Ok(builder) = crate::proxy::apply(reqwest::Client::builder()) else {
        return false;
    };
    let Ok(client) = builder
        .timeout(std::time::Duration::from_secs(8))
        .user_agent("dsh-launcher")
        .build()
    else {
        return false;
    };
    let pkg_url = format!("https://cdn.jsdelivr.net/gh/{full_name}@HEAD/package.json");
    if let Ok(resp) = client.get(&pkg_url).send().await {
        if resp.status().is_success() {
            if let Ok(bytes) = resp.bytes().await {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                    let has_bundle = v.get("dsh.bundle").is_some()
                        || v.get("dsh")
                            .and_then(|d| d.get("bundle"))
                            .is_some_and(|b| !b.is_null());
                    if has_bundle {
                        return true;
                    }
                }
            }
        }
    }
    let patch_url = format!("https://cdn.jsdelivr.net/gh/{full_name}@HEAD/cordis.patch.yml");
    matches!(client.get(&patch_url).send().await, Ok(r) if r.status().is_success())
}

/// Live discovery over `topic:dsh-plugin`. Pages are budgeted with backoff; a
/// later page failing keeps the pages already collected (resume semantics)
/// instead of discarding the refresh, and the caller's cache wrapper handles
/// TTL + last-good.
async fn fetch_github_topic() -> Result<Vec<MarketPlugin>, String> {
    let mut repos: Vec<serde_json::Value> = Vec::new();
    for page in 1..=TOPIC_MAX_PAGES {
        match topic_search_page(page).await {
            Ok(items) => {
                let full_page = items.len() == TOPIC_PER_PAGE as usize;
                repos.extend(items);
                if !full_page {
                    break;
                }
            }
            Err(e) => {
                if repos.is_empty() {
                    return Err(e);
                }
                crate::log_warn!(
                    "topic 第 {page} 页失败，保留已获取的 {} 条候选: {e}",
                    repos.len()
                );
                break;
            }
        }
    }
    if repos.is_empty() {
        return Err("GitHub topic 搜索未返回结果".to_string());
    }

    let mut out = Vec::new();
    let mut probes = 0usize;
    let mut probed_out = 0usize;
    for r in &repos {
        let name = r.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let full_name = r.get("full_name").and_then(|v| v.as_str()).unwrap_or("");
        if name.is_empty() || full_name.is_empty() {
            continue;
        }
        let mut accepted = name_looks_like_plugin(name);
        if !accepted && !topic_denied(full_name) {
            if probes < TOPIC_MAX_PROBES {
                probes += 1;
                accepted = repo_has_dsh_manifest(full_name).await;
            } else {
                probed_out += 1;
                continue;
            }
        }
        let owner = full_name.split('/').next().unwrap_or("");
        if !topic_entry_accepted(name, owner, accepted) {
            continue;
        }
        let description = r
            .get("description")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let html = r.get("html_url").and_then(|v| v.as_str());
        out.push(MarketPlugin {
            catalog: None,
            id: format!("github:{full_name}"),
            name: LocalizedText::Text(name.to_string()),
            description: description.map(|d| MarketDescription::Plain(d.to_string())),
            support_versions: None,
            urls: html.map(|u| MarketPluginUrls {
                homepage: None,
                repository: Some(u.to_string()),
                issues: None,
            }),
            relationship: None,
            source: default_source_id(),
            confidence: Confidence::default(),
            sources: Vec::new(),
            repo: Some(full_name.to_string()),
            verification: None,
            category: None,
            stars: r.get("stargazers_count").and_then(|v| v.as_u64()),
            downloads: None,
        });
    }
    if probed_out > 0 {
        crate::log_warn!("topic 通道探测预算用尽，{probed_out} 个候选未验证被跳过");
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Version channels
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PluginChannel {
    /// Releases / npm latest.
    Stable,
    /// Pre-releases / npm next.
    Beta,
    /// Latest commit on the default branch.
    Alpha,
}

#[derive(Clone, Debug, Serialize)]
pub struct PluginVersionInfo {
    /// The raw version identifier passed to the installer: a semver version
    /// for stable/beta, a commit hash for alpha.
    pub version: String,
    pub channel: PluginChannel,
    /// Short human label (e.g. the commit date or release tag).
    pub label: Option<String>,
    /// ISO publish/commit time; used by the UI to sort the mixed list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    /// Whether this is the channel's default (latest) entry.
    pub is_default: bool,
}

/// A page of versions. `has_more` is true when pagination can continue
/// (used by the alpha / commit channel).
#[derive(Clone, Debug, Serialize)]
pub struct PluginVersionPage {
    pub versions: Vec<PluginVersionInfo>,
    pub has_more: bool,
}

// ---------------------------------------------------------------------------
// Installed plugin (per instance/profile)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct InstalledPlugin {
    /// Package name / id (e.g. "@dsh-plugin/dsh-auxiliary").
    pub id: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub name: BTreeMap<String, String>,
    /// Installed version spec as recorded in the profile manifest.
    pub version: Option<String>,
    /// Whether the plugin is currently enabled (not disabled in cordis.patch.yml).
    pub enabled: bool,
    /// The cordis plugin id used in cordis.patch.yml (disables/insert rows).
    pub cordis_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallPluginInput {
    pub plugin_id: String,
    pub version: String,
    pub channel: PluginChannel,
    pub instance_id: String,
    pub profile: String,
    /// `owner/repo` (or a GitHub URL) hint for alpha installs of npm-id plugins
    /// that live in a repo; required for entries found via a live source.
    #[serde(default)]
    pub repo: Option<String>,
    /// In-distro scratch copy of a `tgz:` tarball (issue #49 Q3). pnpm inside
    /// the distro cannot read a Windows path, so the launcher copies the file
    /// into `~/.dsh-launcher/tmp` and references the Linux path; the copy is
    /// deleted once the install settles (success or failure). `None` for every
    /// other install source.
    #[serde(default)]
    pub wsl_scratch: Option<String>,
    #[serde(default)]
    pub install_source: Option<crate::market_index::InstallSource>,
    /// Explicit install-wizard approval for persisting a scope mapping.
    #[serde(default)]
    pub scoped_registry_catalog: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetPluginsEnabledInput {
    pub instance_id: String,
    pub profile: String,
    pub plugin_ids: Vec<String>,
    pub enabled: bool,
}

// ---------------------------------------------------------------------------
// HTTP helpers
// ---------------------------------------------------------------------------

fn http_client_builder() -> Result<reqwest::ClientBuilder, String> {
    Ok(crate::proxy::apply(reqwest::Client::builder())?
        .timeout(std::time::Duration::from_secs(30))
        .user_agent("dsh-launcher"))
}

async fn fetch_json(url: &str, cap: usize) -> Result<serde_json::Value, String> {
    let client = http_client_builder()?
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {e}"))?;
    fetch_json_request(client.get(url), url, cap).await
}

/// 逐块限制响应大小，避免先读取完整的超限响应再拒绝。
async fn fetch_json_request(
    request: reqwest::RequestBuilder,
    url: &str,
    cap: usize,
) -> Result<serde_json::Value, String> {
    let mut resp = request
        .send()
        .await
        .map_err(|e| format!("请求失败 {url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("请求失败 {url}: HTTP {}", resp.status()));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("读取响应失败 {url}: {e}"))?
    {
        if chunk.len() > cap.saturating_sub(bytes.len()) {
            return Err(format!(
                "响应过大 {url}: 已读取至少 {} 字节，上限 {cap} 字节",
                bytes.len() + chunk.len()
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("解析 JSON 失败 {url}: {e}"))
}

/// `pub(crate)` so `commands.rs` (GitHub release tag listing) can reuse the
/// same HTTP client and size cap.
pub(crate) async fn fetch_json_pub(url: &str, cap: usize) -> Result<serde_json::Value, String> {
    fetch_json(url, cap).await
}

// ---------------------------------------------------------------------------
// Commands: catalog
// ---------------------------------------------------------------------------

/// Stamps a whole listing with its source. Every adapter funnels through this,
/// so a new adapter cannot forget to attribute its entries (which would make
/// them masquerade as the official catalog).
fn tag_all(src: &PluginSourceConfig, mut list: Vec<MarketPlugin>) -> Vec<MarketPlugin> {
    for p in &mut list {
        tag_entry(p, src);
    }
    list
}

const CATALOG_MAX_BYTES: usize = 32 * 1024 * 1024;

/// 目录适配后统一添加来源与可信度，缓存由调用方保存。
async fn fetch_catalog(src: &PluginSourceConfig) -> Result<Vec<MarketPlugin>, String> {
    match src.kind {
        SourceKind::Primary => {
            let v = fetch_json(&src.url, CATALOG_MAX_BYTES).await?;
            let list: Vec<MarketPlugin> = if v.is_array() {
                let list: Vec<MarketPlugin> =
                    serde_json::from_value(v).map_err(|e| format!("解析主源数据失败: {e}"))?;
                list.into_iter().map(normalized_name).collect()
            } else {
                crate::market_index::parse_index(v, &src.url)?
            };
            Ok(tag_all(src, list))
        }
        SourceKind::Awesome => {
            let v = fetch_json(&src.url, CATALOG_MAX_BYTES).await?;
            let cat: AwesomeCatalog =
                serde_json::from_value(v).map_err(|e| format!("解析 awesome 数据失败: {e}"))?;
            let mut out = Vec::new();
            for aw in &cat.plugins {
                match awesome_to_market(aw) {
                    Some(mp) => out.push(mp),
                    None => crate::log_warn!(
                        "awesome 条目「{}」install 行无法解析，跳过: {}",
                        aw.name,
                        aw.install
                    ),
                }
            }
            Ok(tag_all(src, out))
        }
        SourceKind::DshGet => {
            let v = fetch_json(&src.url, CATALOG_MAX_BYTES).await?;
            let cat: DshGetCatalog =
                serde_json::from_value(v).map_err(|e| format!("解析 dshget 数据失败: {e}"))?;
            let mut out = Vec::new();
            for p in &cat.plugins {
                if let Some(mp) = dshget_to_market(p) {
                    out.push(mp);
                }
            }
            Ok(tag_all(src, out))
        }
        SourceKind::GithubTopic => Ok(tag_all(src, fetch_github_topic().await?)),
    }
}

// Per-source last-good disk cache, so an unreachable source degrades instead of
// disappearing from the market. Live sources reuse a fresh cache to respect the
// GitHub search rate limit.
const TOPIC_CACHE_TTL_SECS: i64 = 24 * 60 * 60;

#[derive(Serialize, Deserialize)]
struct SourceCache {
    saved_at: i64,
    plugins: Vec<MarketPlugin>,
}

fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Cache file for one source. The id is sanitised for filesystem safety AND
/// hashed: ids are user-supplied and distinct ids can sanitise to the same name
/// (e.g. `a/b` and `a_b`), which would let sources serve each other's cache.
fn cache_file(cache_dir: &std::path::Path, id: &str) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(id.as_bytes());
    let hash = digest
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    cache_dir.join(format!("{}-{hash}.json", sanitize_name(id)))
}

fn read_source_cache(cache_dir: &std::path::Path, id: &str) -> Option<SourceCache> {
    let raw = std::fs::read_to_string(cache_file(cache_dir, id)).ok()?;
    serde_json::from_str::<SourceCache>(&raw).ok()
}

fn write_source_cache(cache_dir: &std::path::Path, id: &str, plugins: &[MarketPlugin]) {
    if std::fs::create_dir_all(cache_dir).is_err() {
        return;
    }
    let payload = SourceCache {
        saved_at: now_ts(),
        plugins: plugins.to_vec(),
    };
    if let Ok(raw) = serde_json::to_string(&payload) {
        let _ = std::fs::write(cache_file(cache_dir, id), raw);
    }
}

fn source_failure(
    src: &PluginSourceConfig,
    cache_dir: Option<&std::path::Path>,
    error: String,
) -> MarketResult {
    let cache = cache_dir.and_then(|dir| read_source_cache(dir, &src.id));
    let cached = cache.is_some();
    let plugins = cache.map(|value| value.plugins).unwrap_or_default();
    crate::log_warn!(
        "插件源「{}」刷新失败，缓存可用: {cached}，返回 {} 条: {error}",
        src.id,
        plugins.len()
    );
    MarketResult {
        plugins,
        warnings: vec![MarketSourceWarning {
            source_id: src.id.clone(),
            error,
            cached,
        }],
    }
}

/// 来源刷新失败时返回最近成功的数据，并携带本次失败原因。
async fn fetch_source(
    src: &PluginSourceConfig,
    cache_dir: Option<&std::path::Path>,
) -> MarketResult {
    if src.kind == SourceKind::GithubTopic {
        if let Some(dir) = cache_dir {
            if let Some(c) = read_source_cache(dir, &src.id) {
                if now_ts() - c.saved_at < TOPIC_CACHE_TTL_SECS {
                    return MarketResult {
                        plugins: c.plugins,
                        warnings: Vec::new(),
                    };
                }
            }
        }
    }
    match fetch_catalog(src).await {
        Ok(plugins) => {
            if let Some(dir) = cache_dir {
                write_source_cache(dir, &src.id, &plugins);
            }
            MarketResult {
                plugins,
                warnings: Vec::new(),
            }
        }
        Err(error) => source_failure(src, cache_dir, error),
    }
}

/// Whether `owner/repo` belongs to DeepSeek's own org.
fn is_core_repo(repo: &str) -> bool {
    repo.split('/')
        .next()
        .is_some_and(|owner| owner.eq_ignore_ascii_case("deepseek-ai"))
}

/// The grain red line (issue #46): never surface DeepSeek's own core packages
/// as installable marketplace plugins, whatever source produced them. Matching
/// is normalised (trimmed, `npm:` prefix stripped, case-insensitive) so a
/// source cannot slip one past with cosmetic differences.
fn is_core_package(id: &str) -> bool {
    let id = id.trim();
    let id = id.strip_prefix("npm:").unwrap_or(id);
    if id.to_lowercase().starts_with("@deepseek-ai/") {
        return true;
    }
    parse_github_id(id).is_some_and(|(repo, _)| is_core_repo(&repo))
}

/// Drops an entry if either its install id or its repo hint points at a core
/// package: the hint is what alpha resolution/installs follow, so a benign id
/// paired with a core repo must not get through.
fn entry_is_core(p: &MarketPlugin) -> bool {
    is_core_package(&p.id)
        || p.repo.as_deref().is_some_and(is_core_repo)
        || p.catalog.as_ref().is_some_and(|catalog| {
            catalog
                .versions
                .iter()
                .any(|version| match &version.source {
                    crate::market_index::InstallSource::Git { url, .. } => {
                        normalize_repo_ref(url).as_deref().is_some_and(is_core_repo)
                    }
                    crate::market_index::InstallSource::Npm { .. } => false,
                })
        })
}

/// Drops core packages from one source's listing, logging each drop.
fn drop_core_packages(src_id: &str, list: Vec<MarketPlugin>) -> Vec<MarketPlugin> {
    list.into_iter()
        .filter(|p| {
            if entry_is_core(p) {
                crate::log_warn!("插件源「{src_id}」返回核心包「{}」，已丢弃", p.id);
                false
            } else {
                true
            }
        })
        .collect()
}

fn max_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

/// Merges catalogs in source-priority order. A duplicate id keeps the highest
/// credibility tier's identity fields; stars/downloads take the max while
/// attribution, category and the repo hint are unioned/filled in.
fn merge_plugins(collected: Vec<(u32, Vec<MarketPlugin>)>) -> Vec<MarketPlugin> {
    let mut ordered = collected;
    ordered.sort_by_key(|(order, _)| *order);
    let mut out: Vec<MarketPlugin> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (_, list) in ordered {
        for mut mp in list {
            if !mp.sources.contains(&mp.source) {
                mp.sources.insert(0, mp.source.clone());
            }
            match index.get(&mp.id).copied() {
                Some(i) => merge_into(&mut out[i], mp),
                None => {
                    index.insert(mp.id.clone(), out.len());
                    out.push(mp);
                }
            }
        }
    }
    out
}

fn merge_into(dst: &mut MarketPlugin, src: MarketPlugin) {
    for s in std::iter::once(src.source.clone()).chain(src.sources.iter().cloned()) {
        if !dst.sources.contains(&s) {
            dst.sources.push(s);
        }
    }
    dst.stars = max_opt(dst.stars, src.stars);
    dst.downloads = max_opt(dst.downloads, src.downloads);
    if dst.category.is_none() {
        dst.category = src.category;
    }
    if src.confidence > dst.confidence {
        // The more trustworthy source wins wholesale — including its repo hint,
        // which alpha resolution and alpha installs both follow. Keeping a
        // lower-trust source's `repo` would make the installed/queried repo
        // disagree with the entry the user selected.
        dst.catalog = src.catalog;
        dst.confidence = src.confidence;
        dst.source = src.source;
        dst.name = src.name;
        dst.description = src.description;
        dst.urls = src.urls;
        dst.relationship = src.relationship;
        dst.support_versions = src.support_versions;
        dst.verification = src.verification;
        dst.repo = src.repo;
    } else if dst.repo.is_none() {
        // Equal or lower tier: only fill a gap we cannot otherwise resolve.
        dst.repo = src.repo;
    }
}

fn matches_query(p: &MarketPlugin, q: &str) -> bool {
    if p.id.to_lowercase().contains(q)
        || p.name
            .texts()
            .iter()
            .any(|text| text.to_lowercase().contains(q))
    {
        return true;
    }
    match &p.description {
        Some(MarketDescription::Plain(s)) => s.to_lowercase().contains(q),
        Some(MarketDescription::Localized(list)) => {
            list.iter().any(|d| d.content.to_lowercase().contains(q))
        }
        None => false,
    }
}

const MARKET_FETCH_BUDGET: std::time::Duration = std::time::Duration::from_secs(45);

/// 并发刷新各来源，超时来源使用缓存，警告独立于搜索结果返回。
async fn fetch_market_impl(
    sources: Vec<PluginSourceConfig>,
    cache_dir: Option<std::path::PathBuf>,
    query: Option<String>,
    budget: std::time::Duration,
) -> MarketResult {
    let mut all_enabled: Vec<PluginSourceConfig> =
        sources.into_iter().filter(|s| s.enabled).collect();
    all_enabled.sort_by_key(|s| s.order);
    let mut set = tokio::task::JoinSet::new();
    let mut task_sources = std::collections::HashMap::new();
    for src in all_enabled.iter().cloned() {
        let dir = cache_dir.clone();
        let id = src.id.clone();
        let task = set.spawn(async move {
            let result = fetch_source(&src, dir.as_deref()).await;
            (src.order, src.id, result)
        });
        task_sources.insert(task.id(), id);
    }
    let mut collected = Vec::new();
    let mut warnings = Vec::new();
    let mut finished = std::collections::HashSet::new();
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        let joined = match tokio::time::timeout_at(deadline, set.join_next()).await {
            Ok(Some(joined)) => joined,
            Ok(None) => break,
            Err(_) => break,
        };
        match joined {
            Ok((order, id, result)) => {
                finished.insert(id.clone());
                collected.push((order, drop_core_packages(&id, result.plugins)));
                warnings.extend(result.warnings);
            }
            Err(error) => {
                crate::log_warn!("插件源任务异常: {error}");
                if let Some(src) = task_sources
                    .get(&error.id())
                    .and_then(|id| all_enabled.iter().find(|src| &src.id == id))
                {
                    finished.insert(src.id.clone());
                    let result = source_failure(
                        src,
                        cache_dir.as_deref(),
                        format!("插件源任务异常: {error}"),
                    );
                    collected.push((src.order, drop_core_packages(&src.id, result.plugins)));
                    warnings.extend(result.warnings);
                }
            }
        }
    }
    set.abort_all();
    for src in &all_enabled {
        if finished.contains(&src.id) {
            continue;
        }
        let error = format!("获取超时，超过 {} 秒刷新时限", budget.as_secs_f64());
        let result = source_failure(src, cache_dir.as_deref(), error);
        collected.push((src.order, drop_core_packages(&src.id, result.plugins)));
        warnings.extend(result.warnings);
    }
    warnings.sort_by_key(|warning| {
        all_enabled
            .iter()
            .position(|src| src.id == warning.source_id)
    });
    let mut plugins = merge_plugins(collected);
    if let Some(query) = query
        .as_deref()
        .map(str::trim)
        .filter(|query| !query.is_empty())
    {
        let query = query.to_lowercase();
        plugins.retain(|plugin| matches_query(plugin, &query));
    }
    MarketResult { plugins, warnings }
}

/// The source list the launcher actually uses: the `DSHLAUNCHER_PLUGIN_SOURCES`
/// override when present and parseable, else the persisted settings (with the
/// built-in defaults for configs written before issue #46).
fn effective_plugin_sources(state: &AppState) -> Vec<PluginSourceConfig> {
    if let Ok(raw) = std::env::var(PLUGIN_SOURCES_ENV) {
        let parsed = parse_sources_env(&raw);
        if !parsed.is_empty() {
            return parsed;
        }
        crate::log_warn!("{PLUGIN_SOURCES_ENV} 未解析出有效源，回退到设置");
    }
    let mut list = state.config.lock().unwrap().settings.plugin_sources.clone();
    if list.is_empty() {
        list = default_plugin_sources();
    }
    list.sort_by_key(|s| s.order);
    list
}

fn parse_source_kind(s: &str) -> Option<SourceKind> {
    match s {
        "primary" => Some(SourceKind::Primary),
        "awesome" => Some(SourceKind::Awesome),
        "dsh-get" | "dshget" => Some(SourceKind::DshGet),
        "github-topic" => Some(SourceKind::GithubTopic),
        _ => None,
    }
}

fn infer_source_kind(url: &str) -> SourceKind {
    if url.contains("dsh-plug.in") {
        SourceKind::Primary
    } else if url.contains("awesome-dsh-plugin") {
        SourceKind::Awesome
    } else {
        SourceKind::DshGet
    }
}

fn confidence_for(kind: SourceKind) -> Confidence {
    match kind {
        SourceKind::Primary => Confidence::Official,
        SourceKind::Awesome => Confidence::Curated,
        SourceKind::DshGet => Confidence::Aggregated,
        SourceKind::GithubTopic => Confidence::Unverified,
    }
}

fn derive_source_id(url: &str) -> String {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("source");
    format!("custom-{}", sanitize_name(host).to_lowercase())
}

/// Parses `DSHLAUNCHER_PLUGIN_SOURCES`: comma-separated entries, each either a
/// bare `url` or `id|kind|url`. Invalid entries are logged and skipped.
fn parse_sources_env(raw: &str) -> Vec<PluginSourceConfig> {
    let mut out = Vec::new();
    for (i, item) in raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .enumerate()
    {
        let parts: Vec<&str> = item.split('|').map(str::trim).collect();
        let (id, kind, url) = match parts.as_slice() {
            [url] => (None, infer_source_kind(url), *url),
            [id, kind, url] => match parse_source_kind(kind) {
                Some(k) => (Some(*id), k, *url),
                None => {
                    crate::log_warn!("忽略未知插件源 kind「{kind}」: {item}");
                    continue;
                }
            },
            _ => {
                crate::log_warn!("忽略格式非法的插件源条目(需 url 或 id|kind|url): {item}");
                continue;
            }
        };
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            crate::log_warn!("忽略非 http(s) 的插件源: {item}");
            continue;
        }
        let id = match id.filter(|s| !s.is_empty()) {
            Some(id) => id.to_string(),
            None => derive_source_id(url),
        };
        out.push(PluginSourceConfig {
            id,
            url: url.to_string(),
            kind,
            enabled: true,
            confidence: confidence_for(kind),
            order: i as u32,
        });
    }
    out
}

/// Lists the configured plugin catalog sources (issue #46); the frontend uses
/// this for the market's source filter and the settings editor.
#[tauri::command]
pub fn list_plugin_sources(state: State<'_, AppState>) -> Result<Vec<PluginSourceConfig>, String> {
    Ok(effective_plugin_sources(state.inner()))
}

/// 合并已启用来源，并返回失败原因与缓存状态。
#[tauri::command(rename_all = "snake_case")]
pub async fn fetch_plugin_market(
    state: State<'_, AppState>,
    query: Option<String>,
) -> Result<MarketResult, String> {
    let cache_dir = state.data_dir.join("plugin-cache");
    let sources = effective_plugin_sources(state.inner());
    Ok(fetch_market_impl(sources, Some(cache_dir), query, MARKET_FETCH_BUDGET).await)
}

// ---------------------------------------------------------------------------
// Commands: versions per channel
// ---------------------------------------------------------------------------

/// Normalises a caller-supplied repo reference to `owner/repo`: accepts
/// `owner/repo`, `https://github.com/owner/repo[.git]`, and
/// `git@github.com:owner/repo.git`. Returns None for anything else.
fn normalize_repo_ref(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let body = if let Some(rest) = raw
        .strip_prefix("https://github.com/")
        .or_else(|| raw.strip_prefix("http://github.com/"))
        .or_else(|| raw.strip_prefix("git@github.com:"))
    {
        rest
    } else if raw.contains("://") || raw.contains('@') || raw.contains(':') {
        return None;
    } else {
        raw
    };
    let body = body.trim_end_matches(".git").trim_end_matches('/');
    let mut parts = body.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(o), Some(r), None) if !o.is_empty() && !r.is_empty() => Some(format!("{o}/{r}")),
        _ => None,
    }
}

/// Resolves the GitHub repo for a plugin: the caller's hint (market entry's
/// `repo` field or repository URL) wins, then a `github:` plugin id. Returns
/// None when neither yields a repo — nothing else is a reliable source.
fn resolve_repo(plugin_id: &str, repo_hint: Option<&str>) -> Option<String> {
    if let Some(hint) = repo_hint {
        if let Some(repo) = normalize_repo_ref(hint) {
            return Some(repo);
        }
    }
    parse_github_id(plugin_id).map(|(repo, _)| repo)
}

/// Fetches versions for a plugin across the requested channel.
/// - stable/beta read the npm registry dist-tags (latest / next) and fall
///   back to the version list ordered by publish time (all at once).
/// - alpha pages through the GitHub commit history (30 per page); `page` is
///   1-based and defaults to 1. `has_more` tells the UI to lazy-load more.
///
/// `repo` is the market entry's `owner/repo` (or repository URL) hint. Alpha
/// needs it because live/unverified entries are not in any static catalog, so
/// the repo cannot be looked up server-side.
#[tauri::command(rename_all = "snake_case")]
pub async fn fetch_plugin_versions(
    plugin_id: String,
    channel: PluginChannel,
    page: Option<u32>,
    repo: Option<String>,
) -> Result<PluginVersionPage, String> {
    // URL tarballs have no registry/channels: a single pseudo-version on
    // stable; other channels are empty.
    if plugin_id.starts_with("tgz:") {
        let versions = match channel {
            PluginChannel::Stable => vec![PluginVersionInfo {
                version: "latest".to_string(),
                channel: channel.clone(),
                label: Some(plugin_id.clone()),
                published_at: None,
                is_default: true,
            }],
            _ => Vec::new(),
        };
        return Ok(PluginVersionPage {
            versions,
            has_more: false,
        });
    }
    match channel {
        PluginChannel::Stable | PluginChannel::Beta => {
            // Git-hosted plugins have no npm registry entry; their release
            // channels come from the repo's GitHub releases instead (stable
            // = full releases, beta = prereleases).
            if plugin_id.starts_with("github:") {
                return github_release_versions(&plugin_id, &channel).await;
            }
            let versions = npm_versions(&plugin_id, &channel).await?;
            Ok(PluginVersionPage {
                versions,
                has_more: false,
            })
        }
        PluginChannel::Alpha => alpha_commit(&plugin_id, page.unwrap_or(1), repo.as_deref()).await,
    }
}

/// Fetches GitHub releases as versions for a `github:` plugin, newest first:
/// stable keeps full releases, beta keeps prereleases. The release's tag name
/// becomes the install ref; the channel's newest entry is the default.
async fn github_release_versions(
    plugin_id: &str,
    channel: &PluginChannel,
) -> Result<PluginVersionPage, String> {
    let (repo, _subpath) = parse_github_id(plugin_id)
        .ok_or_else(|| format!("无法解析 GitHub 插件 id: {plugin_id}"))?;
    let url = github_api_url(&format!("/repos/{repo}/releases?per_page=30"));
    let doc = fetch_json(&url, 4 * 1024 * 1024).await?;
    let want_prerelease = matches!(channel, PluginChannel::Beta);
    let mut out: Vec<PluginVersionInfo> = Vec::new();
    if let Some(arr) = doc.as_array() {
        for rel in arr {
            if rel.get("draft").and_then(|v| v.as_bool()).unwrap_or(false) {
                continue;
            }
            let prerelease = rel
                .get("prerelease")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if prerelease != want_prerelease {
                continue;
            }
            let tag = rel
                .get("tag_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if tag.is_empty() {
                continue;
            }
            let name = rel
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            let date = rel.get("published_at").and_then(|v| v.as_str());
            let label = match (name, date) {
                (Some(n), Some(d)) => Some(format!("{d} · {n}")),
                (Some(n), None) => Some(n.to_string()),
                (None, Some(d)) => Some(d.to_string()),
                _ => None,
            };
            out.push(PluginVersionInfo {
                version: tag,
                channel: channel.clone(),
                label,
                published_at: date.map(|d| d.to_string()),
                is_default: false,
            });
        }
    }
    if let Some(first) = out.first_mut() {
        first.is_default = true;
    }
    Ok(PluginVersionPage {
        versions: out,
        has_more: false,
    })
}

// npm 以主机、端口和路径绑定凭证。同一域名下的不同仓库可能使用不同账号。
fn private_registry_auth(
    registry: &str,
    npmrc: &str,
) -> Result<Option<reqwest::header::HeaderValue>, String> {
    let scope = registry
        .strip_prefix("https:")
        .ok_or("私有 npm 源需要 HTTPS")?;
    let bearer_key = format!("{scope}:_authToken");
    let basic_key = format!("{scope}:_auth");
    let mut token = None;
    let mut basic = None;
    for (key, value) in npmrc
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|line| line.split_once('='))
    {
        let value = value.trim().trim_matches(['"', '\'']);
        let key = key.trim().trim_matches(['"', '\'']);
        if key == bearer_key {
            token = (!value.is_empty()).then_some(value);
        } else if key == basic_key {
            basic = (!value.is_empty()).then_some(value);
        }
    }
    let Some((scheme, value)) = token
        .map(|t| ("Bearer", t))
        .or_else(|| basic.map(|b| ("Basic", b)))
    else {
        return Ok(None);
    };
    if value.contains("${") {
        return Ok(None);
    }
    let mut auth = reqwest::header::HeaderValue::from_str(&format!("{scheme} {value}"))
        .map_err(|_| "私有 npm 源的认证项格式无效")?;
    auth.set_sensitive(true);
    Ok(Some(auth))
}

async fn private_npm_metadata(
    id: &str,
    registry: &str,
    npmrc: &str,
) -> Result<serde_json::Value, String> {
    let registry = crate::market_index::scoped_registry_url(registry)?;
    let npm = crate::market_index::InstallSource::Npm { registry: None };
    npm.install_spec(id, "0.0.0")?;
    let url = format!("{registry}{}", id.replace('/', "%2f"));
    let client = http_client_builder()?
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("创建私有 npm 源客户端失败: {e}"))?;
    let mut request = client.get(&url);
    if let Some(auth) = private_registry_auth(&registry, npmrc)? {
        request = request.header(reqwest::header::AUTHORIZATION, auth);
    }
    fetch_json_request(request, &url, 16 * 1024 * 1024).await
}

async fn npm_versions(
    plugin_id: &str,
    channel: &PluginChannel,
) -> Result<Vec<PluginVersionInfo>, String> {
    // Scoped npm packages must be URL-encoded (@dsh-plugin/x -> @dsh-plugin%2fx).
    let encoded = plugin_id.replace('/', "%2f");
    let url = format!("{NPM_REGISTRY}/{encoded}");
    let doc = fetch_json(&url, 16 * 1024 * 1024).await?;

    let dist_tags = doc
        .get("dist-tags")
        .cloned()
        .unwrap_or(serde_json::json!({}));
    let tag_name = match channel {
        PluginChannel::Stable => "latest",
        PluginChannel::Beta => "next",
        PluginChannel::Alpha => unreachable!(),
    };

    // The channel's default (dist-tag) version, if present.
    let default_version = dist_tags
        .get(tag_name)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    // Collect all published versions with their release time, newest first.
    let time = doc.get("time").cloned().unwrap_or(serde_json::json!({}));
    let mut versions: Vec<(String, String)> = Vec::new();
    if let Some(obj) = time.as_object() {
        for (ver, ts) in obj {
            if ver == "created" || ver == "modified" {
                continue;
            }
            let ts = ts.as_str().unwrap_or("").to_string();
            versions.push((ver.clone(), ts));
        }
    }
    versions.sort_by(|a, b| b.1.cmp(&a.1)); // newest first by ISO time

    // Publish time of the dist-tag default, for the synthetic fallback entry.
    let default_ts = default_version.as_deref().and_then(|def| {
        versions
            .iter()
            .find(|(v, _)| v == def)
            .map(|(_, ts)| ts.clone())
            .filter(|ts| !ts.is_empty())
    });

    // Filter per channel: stable = no pre-release tag, beta = pre-release tag.
    let is_prerelease = |v: &str| v.contains('-');
    let mut out: Vec<PluginVersionInfo> = Vec::new();
    for (ver, ts) in versions {
        let include = match channel {
            PluginChannel::Stable => !is_prerelease(&ver),
            PluginChannel::Beta => is_prerelease(&ver),
            PluginChannel::Alpha => unreachable!(),
        };
        if !include {
            continue;
        }
        let is_default = default_version.as_deref() == Some(ver.as_str());
        out.push(PluginVersionInfo {
            version: ver,
            channel: channel.clone(),
            label: if ts.is_empty() {
                None
            } else {
                Some(ts.clone())
            },
            published_at: if ts.is_empty() { None } else { Some(ts) },
            is_default,
        });
    }

    // Make sure the dist-tag default is present even if it didn't pass the
    // filter (e.g. a `latest` that is itself a pre-release).
    if let Some(def) = default_version {
        if !out.iter().any(|v| v.version == def) {
            out.insert(
                0,
                PluginVersionInfo {
                    version: def,
                    channel: channel.clone(),
                    label: Some("dist-tag".to_string()),
                    published_at: default_ts.clone(),
                    is_default: true,
                },
            );
        }
    }
    Ok(out)
}

/// Fetches one page of the commit history (alpha channel). GitHub commits
/// API returns up to `per_page` items; `has_more` is true when a full page
/// came back. `is_default` marks the first commit of page 1.
async fn alpha_commit(
    plugin_id: &str,
    page: u32,
    repo_hint: Option<&str>,
) -> Result<PluginVersionPage, String> {
    // Alpha needs the GitHub repo. For a `github:` id the id itself is
    // authoritative (it also carries the monorepo subpath that must match the
    // commits queried); the frontend's repo hint is only used for ids that
    // cannot name a repo on their own, e.g. live-discovered npm packages.
    let repo = if let Some((repo, _)) = parse_github_id(plugin_id) {
        repo
    } else {
        resolve_repo(plugin_id, repo_hint)
            .ok_or_else(|| format!("插件 {plugin_id} 没有可用的 GitHub 仓库地址"))?
    };

    // Monorepo plugins (`github:owner/repo#path:<subdir>`): restrict the
    // commit list to commits touching the plugin's own directory.
    let path_filter = parse_github_id(plugin_id)
        .and_then(|(_, subpath)| subpath)
        .map(|p| format!("&path={p}"))
        .unwrap_or_default();

    const PER_PAGE: u32 = 30;
    let url = github_api_url(&format!(
        "/repos/{repo}/commits?per_page={PER_PAGE}&page={page}{path_filter}"
    ));
    let doc = fetch_json(&url, 4 * 1024 * 1024).await?;
    let mut out: Vec<PluginVersionInfo> = Vec::new();
    if let Some(arr) = doc.as_array() {
        for (i, commit) in arr.iter().enumerate() {
            let sha = commit
                .get("sha")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if sha.is_empty() {
                continue;
            }
            let message = commit
                .pointer("/commit/message")
                .and_then(|v| v.as_str())
                .map(|s| s.lines().next().unwrap_or("").to_string());
            let date = commit
                .pointer("/commit/committer/date")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let label = match (&message, &date) {
                (Some(m), Some(d)) => Some(format!("{d} · {m}")),
                (Some(m), None) => Some(m.clone()),
                (None, Some(d)) => Some(d.clone()),
                _ => None,
            };
            out.push(PluginVersionInfo {
                version: sha,
                channel: PluginChannel::Alpha,
                label,
                published_at: date,
                is_default: page == 1 && i == 0,
            });
        }
    }
    let has_more = out.len() as u32 == PER_PAGE;
    Ok(PluginVersionPage {
        versions: out,
        has_more,
    })
}

// ---------------------------------------------------------------------------
// Profile manifest helpers (read/write package.json + cordis.patch.yml)
// ---------------------------------------------------------------------------

/// Path of a profile dir under a DSH_HOME.
fn profile_dir(home_path: &std::path::Path, profile: &str) -> std::path::PathBuf {
    home_path.join("profiles").join(profile)
}

/// `pub(crate)` for the modpack module (issue #5).
pub(crate) fn profile_dir_pub(home_path: &std::path::Path, profile: &str) -> std::path::PathBuf {
    profile_dir(home_path, profile)
}

/// Read the profile package.json (dsh.profile.bundles + dependencies).
fn read_profile_manifest(dir: &std::path::Path) -> Result<serde_json::Value, String> {
    let path = dir.join("package.json");
    if !path.exists() {
        return Ok(serde_json::json!({
            "private": true,
            "dependencies": {},
            "dsh": { "profile": { "bundles": [] } },
        }));
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| format!("读取 package.json 失败: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("解析 package.json 失败: {e}"))
}

/// cordis id for a package: bundles register under their unscoped short name
/// (dsh-auxiliary) unless the package declares otherwise. We default to the
/// last path segment without the scope.
pub fn cordis_id_of(package: &str) -> String {
    let last = package.rsplit('/').next().unwrap_or(package);
    last.to_string()
}

/// Collects every entry id declared under `- insert:` blocks of a bundle
/// patch. Those are the ids the loader actually registers — the enable/disable
/// patch layer matches entry ids exactly, and a declared id often has no
/// relation to the package name (issue #62: `dsh-cost-meter` → `cost-meter`).
fn insert_entry_ids(raw: &str) -> Vec<String> {
    let lines: Vec<&str> = raw.lines().collect();
    let n = lines.len();
    let is_top = |idx: usize| -> bool {
        let t = lines[idx].trim();
        !t.is_empty() && !t.starts_with('#') && t != "[]" && indent_of(lines[idx]) == 0
    };
    let mut out: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < n {
        let t = lines[i].trim();
        if (t == "- insert" || t == "- insert:") && indent_of(lines[i]) == 0 {
            let mut end = i + 1;
            while end < n && !is_top(end) {
                end += 1;
            }
            let container_child = if i + 1 < n && indent_of(lines[i + 1]) > 0 {
                indent_of(lines[i + 1])
            } else {
                2
            };
            for line in lines.iter().take(end).skip(i + 1) {
                let tm = line.trim();
                if (tm.starts_with("- id:") || tm.starts_with("id:"))
                    && indent_of(line) >= container_child
                {
                    if let Some(id) = line_id(tm) {
                        // Strip YAML quoting (`id: 'foo'` / `id: "foo"`).
                        let id = id.trim_matches(|c| c == '\'' || c == '"');
                        if !id.is_empty() && !out.iter().any(|x| x == id) {
                            out.push(id.to_string());
                        }
                    }
                }
            }
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

/// Resolves the real cordis entry id(s) an installed package declares in its
/// own bundle patch (`node_modules/<pkg>/cordis.patch.yml` insert children).
/// A package may declare several entries (e.g. approve-for-me + permission);
/// every one is returned so a disable hits them all. Falls back to the
/// unscoped package name when the package has no patch or declares no id —
/// the pre-#62 behavior, kept for packages without a bundle patch.
pub(crate) fn package_entry_ids(profile_dir: &std::path::Path, package: &str) -> Vec<String> {
    let patch = profile_dir
        .join("node_modules")
        .join(package)
        .join("cordis.patch.yml");
    if let Ok(raw) = std::fs::read_to_string(&patch) {
        let ids = insert_entry_ids(&raw);
        if !ids.is_empty() {
            return ids;
        }
    }
    vec![cordis_id_of(package)]
}

fn installed_plugin_names(package: &std::path::Path) -> BTreeMap<String, String> {
    let locale = package.join("locale");
    ["zh", "en"]
        .into_iter()
        .filter_map(|language| {
            let mut raw = Vec::new();
            std::fs::File::open(locale.join(format!("{language}.json")))
                .ok()?
                .take(1024 * 1024)
                .read_to_end(&mut raw)
                .ok()?;
            let json = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
            let metadata: serde_json::Value = serde_json::from_slice(json).ok()?;
            let title = metadata.pointer("/meta/title")?.as_str()?.trim();
            (!title.is_empty()).then(|| (language.to_string(), title.to_string()))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Commands: installed plugin listing (per instance + profile)
// ---------------------------------------------------------------------------

/// Lists plugins installed into an instance's profile, excluding core
/// @deepseek-ai/* packages. Reads the profile manifest (dependencies +
/// bundles) and cordis.patch.yml (disabled rows).
#[tauri::command(rename_all = "snake_case")]
pub async fn list_installed_plugins(
    state: State<'_, AppState>,
    instance_id: String,
    profile: String,
) -> Result<Vec<InstalledPlugin>, String> {
    let (home_path, version_path) = resolve_instance(&state, &instance_id)?;
    let dir = profile_dir(&home_path, &profile);
    // Reads go through \\wsl$\ for WSL instances, where each call can block for
    // milliseconds; keep the runtime free while a profile is scanned
    // (issue #49 G3).
    let (manifest, disabled) = {
        let dir = dir.clone();
        crate::wsl::run_blocking(move || {
            Ok::<_, String>((read_profile_manifest(&dir)?, read_disabled_ids(&dir)))
        })
        .await??
    };

    let mut ids: Vec<String> = Vec::new();
    let mut versions: std::collections::HashMap<String, String> = std::collections::HashMap::new();

    if let Some(deps) = manifest.get("dependencies").and_then(|d| d.as_object()) {
        for (name, spec) in deps {
            if name.starts_with("@deepseek-ai/") {
                continue;
            }
            ids.push(name.clone());
            versions.insert(name.clone(), spec.as_str().unwrap_or("").to_string());
        }
    }
    if let Some(bundles) = manifest
        .pointer("/dsh/profile/bundles")
        .and_then(|b| b.as_array())
    {
        for b in bundles {
            if let Some(name) = b.as_str() {
                if name.starts_with("@deepseek-ai/") || ids.iter().any(|i| i == name) {
                    continue;
                }
                ids.push(name.to_string());
            }
        }
    }
    ids.sort();
    ids.dedup();

    // Bundle patches and locale files can also be on a WSL UNC share.
    crate::wsl::run_blocking(move || {
        ids.into_iter()
            .map(|id| {
                let cordis_id = cordis_id_of(&id);
                let entry_disabled = package_entry_ids(&dir, &id)
                    .iter()
                    .any(|entry| disabled.contains(entry));
                let enabled =
                    !entry_disabled && !disabled.contains(&cordis_id) && !disabled.contains(&id);
                let version = versions.remove(&id);
                let name = crate::compatibility::installed_package(
                    &dir,
                    &version_path,
                    &id,
                    version.is_none(),
                )
                .map(|package| installed_plugin_names(&package))
                .unwrap_or_default();
                InstalledPlugin {
                    name,
                    version,
                    enabled,
                    cordis_id: Some(cordis_id),
                    id,
                }
            })
            .collect()
    })
    .await
}

/// Parse disabled cordis ids from a profile's cordis.patch.yml.
///
/// A block-aware scan that understands the two shapes a plugin entry can
/// take: a plain top-level `- id:` row (bundle-provided plugins that the user
/// layer merely overrides) and an `- insert:` block whose child `- id:` rows
/// mount first-party/out-of-tree plugins. `disabled: true` can appear on either
/// kind of row, and we collect the id they belong to.
fn read_disabled_ids(dir: &std::path::Path) -> std::collections::HashSet<String> {
    let mut set = std::collections::HashSet::new();
    let path = dir.join("cordis.patch.yml");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return set;
    };
    set.extend(disabled_ids(&raw));
    set
}

/// Extract the ids that carry a `disabled: true` row as a *direct child* of
/// their entry.
///
/// Block-aware: a `disabled:` line is attributed to the entry whose `- id:` /
/// `id:` row the scan is inside, at that entry's child indentation. A deeper
/// `disabled:` inside the entry's own `config:` mapping is NOT an entry toggle
/// and is ignored (it would otherwise report a plugin as disabled that the
/// loader still runs).
fn disabled_ids(raw: &str) -> Vec<String> {
    let lines: Vec<&str> = raw.lines().collect();
    let mut out = Vec::new();
    // Current entry's id and its direct-child indentation.
    let mut current_id: Option<String> = None;
    let mut current_child_indent: usize = 0;
    let mut inside_config: Option<usize> = None; // indent of the `config:` key

    for line in &lines {
        let t = line.trim();
        let ind = indent_of(line);

        // A row whose first key is `id` starts/continues an entry.
        if let Some(rest) = t.strip_prefix("- id:") {
            current_id = Some(rest.trim().to_string());
            current_child_indent = ind + 2;
            inside_config = None;
            continue;
        }
        // A bare `id:` key only counts at the top level: a nested `id:` (e.g.
        // `config: { server: { id: fake } }` in an MCP-style config) must NOT
        // reset the current entry, or a deeper `disabled: true` would be
        // attributed to a fabricated id.
        if ind == 0 {
            if let Some(rest) = t.strip_prefix("id:") {
                current_id = Some(rest.trim().to_string());
                current_child_indent = ind + 2;
                inside_config = None;
                continue;
            }
        }

        // A `config:` key opens a nested mapping; anything deeper is not a
        // direct child of the entry.
        if let Some(rest) = t.strip_prefix("config:") {
            if rest.trim().is_empty() || rest.trim() == "true" {
                inside_config = Some(ind);
                continue;
            }
        }

        // A key at or above the `config:` key's own indent is a SIBLING of
        // config (an entry-level key), not its child: close the config block.
        // Without this, an entry-level `disabled: true` written AFTER the
        // config mapping (legal YAML) keeps `inside_config` open forever and
        // is misread as config-internal.
        if let Some(cfg) = inside_config {
            if !t.is_empty() && !t.starts_with('#') && ind <= cfg {
                inside_config = None;
            }
        }

        // A disabled row: only when it is a direct child of the entry (not
        // nested under config) does it gate the entry.
        if let Some(val) = t.strip_prefix("disabled:") {
            let on = val.trim().eq_ignore_ascii_case("true");
            if on && inside_config.is_none() && ind >= current_child_indent && current_id.is_some()
            {
                if let Some(id) = current_id.take() {
                    out.push(id);
                }
                continue;
            }
            continue;
        }

        // Any other list item (a sibling entry, an `- insert:` wrapper, or a
        // deeper nested list) ends the current association.
        if t.starts_with("- ") && !t.starts_with("- id:") && !t.starts_with("- insert") {
            current_id = None;
            inside_config = None;
            continue;
        }
    }
    out
}

/// Resolve an instance to (home_path, version_dir) as Windows-fs-accessible
/// paths: local homes pass through, WSL homes map to their `\\wsl$\` UNC
/// share (distro must be running — callers doing UNC work should ensure it
/// via `wsl::ensure_distro_running` first). In-distro commands (plugin
/// install/remove, which run pnpm inside the distro) need the *Linux* paths
/// instead: use `resolve_instance_linux` for those.
pub(crate) fn resolve_instance(
    state: &State<'_, AppState>,
    instance_id: &str,
) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let cfg = state.config.lock().unwrap();
    let inst: &DshInstance = cfg
        .instances
        .iter()
        .find(|i| i.id == instance_id)
        .ok_or_else(|| "实例不存在".to_string())?;
    let home = cfg
        .homes
        .iter()
        .find(|h| h.id == inst.home_id)
        .ok_or_else(|| "DSH_HOME 不存在".to_string())?;
    let version = cfg
        .versions
        .iter()
        .find(|v| v.id == inst.version_id)
        .ok_or_else(|| "版本不存在".to_string())?;
    Ok((
        crate::wsl::home_fs_path(home),
        crate::wsl::version_fs_path(version),
    ))
}

/// Resolve an instance to its *Linux* (in-distro) paths plus the distro
/// name, for commands that must execute inside the WSL distro (pnpm installs
/// pull Linux platform binaries). The distro is `None` for local Windows
/// instances, where callers keep using `resolve_instance`.
pub(crate) fn resolve_instance_linux(
    state: &State<'_, AppState>,
    instance_id: &str,
) -> Result<(std::path::PathBuf, std::path::PathBuf, Option<String>), String> {
    let cfg = state.config.lock().unwrap();
    let inst: &DshInstance = cfg
        .instances
        .iter()
        .find(|i| i.id == instance_id)
        .ok_or_else(|| "实例不存在".to_string())?;
    let home = cfg
        .homes
        .iter()
        .find(|h| h.id == inst.home_id)
        .ok_or_else(|| "DSH_HOME 不存在".to_string())?;
    let version = cfg
        .versions
        .iter()
        .find(|v| v.id == inst.version_id)
        .ok_or_else(|| "版本不存在".to_string())?;
    Ok((home.path.clone(), version.dir.clone(), home.wsl.clone()))
}

// ---------------------------------------------------------------------------
// Commands: update check (issue #27)
// ---------------------------------------------------------------------------

/// Update availability for one installed plugin.
#[derive(Clone, Debug, Serialize)]
pub struct PluginUpdateInfo {
    pub id: String,
    /// Resolved installed version (node_modules), or — for npm dependencies
    /// only — the manifest spec with range prefixes stripped.
    pub current: Option<String>,
    /// Newest version matching the update channel; None when no source lists
    /// the plugin and the registry lookup failed or does not apply.
    pub latest: Option<String>,
    pub has_update: bool,
    /// 提供 `latest` 的市场目录 ID，直接从 npm 仓库取得版本时为空。
    pub source: Option<String>,
    /// Exact install source of `latest` in the catalog index; Git updates use
    /// the pinned commit instead of a moving tag.
    pub install_source: Option<crate::market_index::InstallSource>,
    /// Channel the update task must install with (`stable` / `beta`).
    pub channel: PluginChannel,
}

/// Version preference of the update check: Release installs stable versions
/// only, Beta also accepts pre-releases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateChannel {
    Release,
    Beta,
}

impl UpdateChannel {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "release" => Some(Self::Release),
            "beta" => Some(Self::Beta),
            _ => None,
        }
    }

    fn includes_prerelease(self) -> bool {
        self == Self::Beta
    }

    /// Update task channel: a Git/npm install must follow the same preference.
    fn plugin_channel(self) -> PluginChannel {
        match self {
            Self::Release => PluginChannel::Stable,
            Self::Beta => PluginChannel::Beta,
        }
    }
}

/// Compares two version strings; true when `latest` is strictly newer.
/// Tolerates a leading `v` on either side.
fn semver_newer(latest: &str, current: &str) -> bool {
    let parse = |s: &str| semver::Version::parse(s.trim().trim_start_matches('v')).ok();
    match (parse(latest), parse(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// Strips npm range prefixes (`^`, `~`, `>=`, …) from a manifest spec so it
/// can serve as a fallback "current version" when node_modules is unreadable.
/// Returns None for wildcard / dist-tag specs that carry no version.
fn spec_to_version(spec: &str) -> Option<String> {
    let s = spec
        .trim()
        .trim_start_matches(['^', '~'])
        .trim_start_matches(">=")
        .trim_start_matches("<=")
        .trim_start_matches('=')
        .trim();
    if s.is_empty() || s == "*" || s == "latest" {
        None
    } else {
        Some(s.to_string())
    }
}

/// The real installed version recorded in `node_modules/<pkg>/package.json`.
fn node_modules_version(dir: &std::path::Path, id: &str) -> Option<String> {
    let pkg_json = dir.join("node_modules").join(id).join("package.json");
    let raw = std::fs::read_to_string(&pkg_json).ok()?;
    let doc = serde_json::from_str::<serde_json::Value>(&raw).ok()?;
    doc.get("version")
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// The installed version of a package in a profile: the real version from
/// `node_modules/<pkg>/package.json`, falling back to the cleaned spec.
fn installed_version_of(dir: &std::path::Path, id: &str, spec: &str) -> Option<String> {
    node_modules_version(dir, id).or_else(|| spec_to_version(spec))
}

/// How a profile dependency can be version-checked: only npm specs have a
/// registry fallback, Git specs rely on the configured catalog indexes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DepKind {
    Npm,
    Git,
    Other,
}

fn dep_kind(spec: &str) -> DepKind {
    let spec = spec.trim();
    if spec.starts_with("github:") || spec.starts_with("git+") || spec.starts_with("git@") {
        DepKind::Git
    } else if spec.contains(':') || spec.ends_with(".tgz") || spec.ends_with(".tar.gz") {
        DepKind::Other
    } else {
        DepKind::Npm
    }
}

/// 插件更新候选，保留精确安装来源及提供该版本的目录。
#[derive(Clone, Debug)]
struct SourceVersion {
    version: String,
    source: crate::market_index::InstallSource,
    source_id: Option<String>,
}

impl SourceVersion {
    fn from_registry(
        registry: String,
        metadata: &serde_json::Value,
        channel: UpdateChannel,
    ) -> Option<Self> {
        Some(Self {
            version: private_channel_version(metadata, channel)?,
            source: crate::market_index::InstallSource::Npm {
                registry: Some(registry),
            },
            source_id: None,
        })
    }
}

/// Newest version of a plugin that the channel accepts. Pre-releases are
/// skipped for Release; Beta takes the highest version overall. Equal versions
/// keep the first entry, so the source order decides the install source.
fn newest_version(versions: &[SourceVersion], channel: UpdateChannel) -> Option<&SourceVersion> {
    let mut best: Option<(semver::Version, &SourceVersion)> = None;
    for entry in versions {
        let Ok(parsed) = semver::Version::parse(&entry.version) else {
            continue;
        };
        if !channel.includes_prerelease() && !parsed.pre.is_empty() {
            continue;
        }
        let higher = match &best {
            Some((current, _)) => parsed.cmp_precedence(current).is_gt(),
            None => true,
        };
        if higher {
            best = Some((parsed, entry));
        }
    }
    best.map(|(_, entry)| entry)
}

/// Budget for reading catalog indexes during an update check: a slow source
/// must not hold the plugin list hostage.
const UPDATE_SOURCE_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

/// 单个插件向索引登记的 npm 源查询版本的预算：慢源不能拖住整次检查。
const DECLARED_REGISTRY_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

/// 每个插件最多查询的登记源数量，防止异常索引放大请求量。
const MAX_DECLARED_REGISTRIES: usize = 3;

#[derive(Default)]
struct UpdateIndex {
    versions: HashMap<String, Vec<SourceVersion>>,
    public_names: HashSet<String>,
}

impl UpdateIndex {
    fn add(&mut self, source: &PluginSourceConfig, plugins: Vec<MarketPlugin>) {
        let builtin_public = source.id == crate::config::BUILTIN_PLUGIN_SOURCE_ID
            && matches!(
                source.url.as_str(),
                crate::config::BUILTIN_PLUGIN_DIRECTORY
                    | crate::config::BUILTIN_PLUGIN_VERSION_INDEX
            );
        for plugin in plugins {
            if builtin_public
                && match &plugin.catalog {
                    None => source.url == crate::config::BUILTIN_PLUGIN_DIRECTORY,
                    Some(catalog) => catalog.versions.iter().any(|entry| {
                        npm_source_registry(&entry.source)
                            .is_some_and(|route| route.is_ok_and(|url| is_public_registry(&url)))
                    }),
                }
            {
                self.public_names.insert(plugin.id.clone());
            }
            if let Some(catalog) = plugin.catalog {
                self.versions.entry(plugin.id).or_default().extend(
                    catalog.versions.into_iter().map(|entry| SourceVersion {
                        version: entry.version,
                        source: entry.source,
                        source_id: Some(source.id.clone()),
                    }),
                );
            }
        }
    }
}

fn companion_version_index(source: &PluginSourceConfig) -> Option<PluginSourceConfig> {
    (source.id == crate::config::BUILTIN_PLUGIN_SOURCE_ID
        && source.url == crate::config::BUILTIN_PLUGIN_DIRECTORY
        && source.kind == SourceKind::Primary)
        .then(|| PluginSourceConfig {
            url: crate::config::BUILTIN_PLUGIN_VERSION_INDEX.to_string(),
            ..source.clone()
        })
}

/// 提取更新信息；旧版公开描述符与配套版本索引独立加载并共享超时预算。
async fn source_versions(
    sources: Vec<PluginSourceConfig>,
    budget: std::time::Duration,
) -> UpdateIndex {
    let mut ordered = sources;
    ordered.sort_by_key(|source| source.order);
    let mut set = tokio::task::JoinSet::new();
    let endpoints = ordered.into_iter().flat_map(|source| {
        let companion = companion_version_index(&source);
        std::iter::once(source).chain(companion)
    });
    for (order, source) in endpoints.enumerate() {
        set.spawn(async move {
            let result = fetch_catalog(&source).await;
            (order, source, result)
        });
    }
    let deadline = tokio::time::Instant::now() + budget;
    let mut collected = Vec::new();
    loop {
        let joined = match tokio::time::timeout_at(deadline, set.join_next()).await {
            Ok(Some(joined)) => joined,
            Ok(None) => break,
            Err(_) => break,
        };
        match joined {
            Ok((order, source, Ok(plugins))) => collected.push((order, source, plugins)),
            Ok((_, source, Err(error))) => {
                crate::log_warn!("插件更新检查读取来源「{}」失败: {error}", source.id);
            }
            Err(error) => crate::log_warn!("插件更新检查来源任务异常: {error}"),
        }
    }
    set.abort_all();
    // 完成顺序取决于网络，按来源顺序重排后同一版本才能稳定归因到高优先级来源。
    collected.sort_by_key(|(order, _, _)| *order);

    let mut index = UpdateIndex::default();
    for (_, source, plugins) in collected {
        index.add(&source, plugins);
    }
    index
}

fn is_public_registry(normalized: &str) -> bool {
    normalized.strip_suffix('/') == Some(NPM_REGISTRY)
}

fn npm_source_registry(
    source: &crate::market_index::InstallSource,
) -> Option<Result<String, String>> {
    matches!(source, crate::market_index::InstallSource::Npm { .. }).then(|| {
        crate::market_index::scoped_registry_url(source.registry().unwrap_or(NPM_REGISTRY))
    })
}

fn allow_public_npm_update(
    id: &str,
    kind: DepKind,
    scope_route: Option<&Option<String>>,
    known_private: bool,
    listed_public: bool,
) -> bool {
    if kind != DepKind::Npm || known_private {
        return false;
    }
    match scope_route {
        Some(Some(route)) => is_public_registry(route),
        Some(None) => false,
        None => !id.starts_with('@') || listed_public,
    }
}

/// 索引候选自己登记的 npm 源。更新检查默认向这些源各查一次版本，即使 profile
/// 的 `.npmrc` / `pnpm-workspace.yaml` 没有配置该 scope：索引只记录目录制作时的
/// 版本，源上的新发布不会自动反映到索引里。
///
/// 公开 npm 与已由 profile 路由覆盖的源不在此列——前者受 `allow_public_npm_update`
/// 门禁约束，后者由 `check_plugin_updates` 的私有源分支查询，重复请求没有意义。
fn declared_update_registries(
    versions: &[SourceVersion],
    scope_route: Option<&Option<String>>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in versions {
        let Some(route) = npm_source_registry(&entry.source) else {
            continue;
        };
        let route = match route {
            Ok(route) => route,
            Err(error) => {
                crate::log_warn!("插件索引登记的 npm 源无效，已跳过: {error}");
                continue;
            }
        };
        if is_public_registry(&route)
            || matches!(scope_route, Some(Some(covered)) if covered == &route)
            || out.contains(&route)
        {
            continue;
        }
        out.push(route);
    }
    if out.len() > MAX_DECLARED_REGISTRIES {
        crate::log_warn!(
            "插件登记了 {} 个 npm 源，只查询前 {MAX_DECLARED_REGISTRIES} 个",
            out.len()
        );
        out.truncate(MAX_DECLARED_REGISTRIES);
    }
    out
}

/// One npm dist-tag target: the version it points at, plus when that version
/// was published (absent when the registry omits the publish time).
#[derive(Clone, Debug, PartialEq, Eq)]
struct DistTagVersion {
    version: String,
    published_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Reads one dist-tag's version and publish time from a registry document.
fn dist_tag(doc: &serde_json::Value, tag: &str) -> Option<DistTagVersion> {
    let version = doc
        .get("dist-tags")
        .and_then(|tags| tags.get(tag))
        .and_then(|value| value.as_str())?
        .to_string();
    let published_at = doc
        .get("time")
        .and_then(|time| time.get(&version))
        .and_then(|value| value.as_str())
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .map(|time| time.with_timezone(&chrono::Utc));
    Some(DistTagVersion {
        version,
        published_at,
    })
}

/// Beta 偏好下同时存在 `latest` 与 `next` 时取发布时间更晚的目标：`next`
/// 落后于正式版时不能把更新倒退回旧的预发布版本。缺少发布时间时沿用 Beta
/// 优先 `next` 的行为，同一时刻也保留 `next`。
fn later_dist_tag(
    latest: Option<DistTagVersion>,
    next: Option<DistTagVersion>,
) -> Option<DistTagVersion> {
    match (latest, next) {
        (Some(latest), Some(next)) => {
            let next_is_newer = match (&latest.published_at, &next.published_at) {
                (Some(latest_at), Some(next_at)) => next_at >= latest_at,
                _ => true,
            };
            Some(if next_is_newer { next } else { latest })
        }
        (Some(only), None) | (None, Some(only)) => Some(only),
        (None, None) => None,
    }
}

/// 按更新渠道选择私有 npm 仓库的版本。
fn private_channel_version(doc: &serde_json::Value, channel: UpdateChannel) -> Option<String> {
    let parse = |text: &str| {
        semver::Version::parse(text)
            .ok()
            .filter(|version| channel.includes_prerelease() || version.pre.is_empty())
    };
    let tag = |name| dist_tag(doc, name).filter(|tag| parse(&tag.version).is_some());
    let target = match channel {
        UpdateChannel::Release => tag("latest"),
        UpdateChannel::Beta => later_dist_tag(tag("latest"), tag("next")),
    };
    if let Some(target) = target {
        return Some(target.version);
    }

    doc.get("versions")?
        .as_object()?
        .keys()
        .filter_map(|text| parse(text))
        .max_by(semver::Version::cmp_precedence)
        .map(|version| version.to_string())
}

/// Reads both release tags of a package in one registry request.
async fn npm_dist_tags(
    id: &str,
) -> Result<(Option<DistTagVersion>, Option<DistTagVersion>), String> {
    // Scoped npm packages must be URL-encoded (@dsh-plugin/x -> @dsh-plugin%2fx).
    let encoded = id.replace('/', "%2f");
    let doc = fetch_json(&format!("{NPM_REGISTRY}/{encoded}"), 16 * 1024 * 1024).await?;
    Ok((dist_tag(&doc, "latest"), dist_tag(&doc, "next")))
}

/// The channel's version from npm, used when no configured index lists the
/// plugin. Beta compares `latest` and `next` by publish time and keeps the
/// later one; the version list remains the fallback when both tags are absent.
async fn npm_channel_version(id: &str, channel: UpdateChannel) -> Option<String> {
    if channel == UpdateChannel::Beta {
        match npm_dist_tags(id).await {
            Ok((latest, next)) => {
                if let Some(picked) = later_dist_tag(latest, next) {
                    return Some(picked.version);
                }
            }
            Err(e) => crate::log_warn!("查询插件 {id} 发布标签失败: {e}"),
        }
    }
    let candidates = match channel {
        UpdateChannel::Release => vec![PluginChannel::Stable],
        UpdateChannel::Beta => vec![PluginChannel::Beta, PluginChannel::Stable],
    };
    for candidate in candidates {
        match npm_versions(id, &candidate).await {
            Ok(versions) => {
                if let Some(version) = versions
                    .iter()
                    .find(|v| v.is_default)
                    .or(versions.first())
                    .map(|v| v.version.clone())
                {
                    return Some(version);
                }
            }
            Err(e) => crate::log_warn!("查询插件 {id} 最新版本失败: {e}"),
        }
    }
    None
}

/// 按 Profile 的作用域配置和更新渠道检查已安装插件。私有 npm 源与匹配的目录
/// 一起参与版本比较，单个来源查询失败时继续使用其余可用候选。
#[tauri::command(rename_all = "snake_case")]
pub async fn check_plugin_updates(
    state: State<'_, AppState>,
    instance_id: String,
    profile: String,
) -> Result<Vec<PluginUpdateInfo>, String> {
    let (home_path, _version) = resolve_instance(&state, &instance_id)?;
    let dir = profile_dir(&home_path, &profile);
    // Manifest + node_modules probes go through \\wsl$\ for WSL instances;
    // keep them off the runtime workers (issue #49 G3).
    let (manifest, npmrc, workspace) = {
        let dir = dir.clone();
        crate::wsl::run_blocking(move || -> Result<_, String> {
            Ok((
                read_profile_manifest(&dir)?,
                read_optional_profile_file(&dir.join(".npmrc"))?.unwrap_or_default(),
                read_optional_profile_file(&dir.join("pnpm-workspace.yaml"))?.unwrap_or_default(),
            ))
        })
        .await??
    };

    let channel = {
        let configured = state
            .config
            .lock()
            .unwrap()
            .settings
            .plugin_update_channel
            .clone();
        UpdateChannel::parse(&configured).unwrap_or(UpdateChannel::Release)
    };

    let mut deps: Vec<(String, DepKind, String)> = Vec::new();
    if let Some(entries) = manifest.get("dependencies").and_then(|d| d.as_object()) {
        for (name, spec) in entries {
            if name.starts_with("@deepseek-ai/") {
                continue;
            }
            let spec = spec.as_str().unwrap_or("").trim().to_string();
            let kind = dep_kind(&spec);
            if kind == DepKind::Other {
                continue;
            }
            deps.push((name.clone(), kind, spec));
        }
    }
    deps.sort_by(|left, right| left.0.cmp(&right.0));

    let sources: Vec<PluginSourceConfig> = effective_plugin_sources(state.inner())
        .into_iter()
        .filter(|source| source.enabled && source.kind == SourceKind::Primary)
        .collect();
    let indexed = source_versions(sources, UPDATE_SOURCE_BUDGET).await;
    let npmrc = std::sync::Arc::<str>::from(npmrc);

    let mut set = tokio::task::JoinSet::new();
    for (id, kind, spec) in deps {
        let dir = dir.clone();
        let mut versions = indexed.versions.get(&id).cloned().unwrap_or_default();
        let scope_route = (kind == DepKind::Npm)
            .then(|| profile_update_scope(&id, &npmrc, &workspace))
            .flatten();
        // 必须在 retain 之前收集：retain 会按 profile 路由清空不匹配的索引候选，
        // 而登记源正是要覆盖"profile 没有配置该 scope"的情况。
        let declared = if kind == DepKind::Npm {
            declared_update_registries(&versions, scope_route.as_ref())
        } else {
            Vec::new()
        };
        let known_private = versions.iter().any(|entry| {
            npm_source_registry(&entry.source)
                .is_some_and(|route| !route.is_ok_and(|url| is_public_registry(&url)))
        });
        if kind == DepKind::Npm {
            versions.retain(|entry| {
                let catalog_route = npm_source_registry(&entry.source);
                match &scope_route {
                    Some(Some(route)) => catalog_route.and_then(Result::ok).as_ref() == Some(route),
                    Some(None) => false,
                    None if known_private && id.starts_with('@') => false,
                    None => catalog_route
                        .is_none_or(|route| route.is_ok_and(|url| is_public_registry(&url))),
                }
            });
        }
        let can_query_public = allow_public_npm_update(
            &id,
            kind,
            scope_route.as_ref(),
            known_private,
            indexed.public_names.contains(&id),
        );
        let private_registry = scope_route.flatten().filter(|url| !is_public_registry(url));
        let npmrc = npmrc.clone();
        set.spawn(async move {
            let probe_dir = dir.clone();
            let probe_id = id.clone();
            let probe_spec = spec.clone();
            let current = crate::wsl::run_blocking(move || match kind {
                DepKind::Npm => installed_version_of(&probe_dir, &probe_id, &probe_spec),
                _ => node_modules_version(&probe_dir, &probe_id),
            })
            .await
            .unwrap_or_else(|e| {
                crate::log_warn!("读取插件 {id} 已装版本失败: {e}");
                None
            });

            if let Some(registry) = private_registry {
                match private_npm_metadata(&id, &registry, &npmrc).await {
                    Ok(metadata) => {
                        versions.extend(SourceVersion::from_registry(registry, &metadata, channel));
                    }
                    Err(error) => crate::log_warn!("查询插件 {id} 的私有 npm 源失败: {error}"),
                }
            }
            // 索引登记源在 profile 私有源之后追加：同版本仍归因到索引条目，优先级
            // 不变；索引落后时由这里提供更高版本。
            for registry in declared {
                let metadata = match tokio::time::timeout(
                    DECLARED_REGISTRY_BUDGET,
                    private_npm_metadata(&id, &registry, &npmrc),
                )
                .await
                {
                    Ok(Ok(metadata)) => metadata,
                    Ok(Err(error)) => {
                        crate::log_warn!("查询插件 {id} 在 {} 的版本失败: {error}", registry);
                        continue;
                    }
                    Err(_) => {
                        crate::log_warn!("查询插件 {id} 在 {} 的版本超时", registry);
                        continue;
                    }
                };
                versions.extend(SourceVersion::from_registry(registry, &metadata, channel));
            }
            let picked = newest_version(&versions, channel).map(|entry| {
                (
                    Some(entry.version.clone()),
                    entry.source_id.clone(),
                    Some(entry.source.clone()),
                )
            });
            let (latest, source, install_source) = match picked {
                Some(found) => found,
                None if can_query_public => {
                    let npm = crate::market_index::InstallSource::Npm { registry: None };
                    if npm.install_spec(&id, "0.0.0").is_err() {
                        (None, None, None)
                    } else {
                        let latest = npm_channel_version(&id, channel).await;
                        let install_source =
                            (id.starts_with('@') && latest.is_some()).then_some(npm);
                        (latest, None, install_source)
                    }
                }
                None => (None, None, None),
            };
            let has_update = match (&current, &latest) {
                (Some(c), Some(l)) => semver_newer(l, c),
                _ => false,
            };
            PluginUpdateInfo {
                id,
                current,
                latest,
                has_update,
                source,
                install_source,
                channel: channel.plugin_channel(),
            }
        });
    }

    let mut out = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(info) = res {
            out.push(info);
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

// ---------------------------------------------------------------------------
// Commands: enable / disable (cordis.patch.yml disabled rows)
// ---------------------------------------------------------------------------

/// Sets plugins enabled/disabled in a profile's cordis.patch.yml by adding or
/// removing `disabled: true` rows. Batch-capable via plugin_ids.
#[tauri::command(rename_all = "snake_case")]
pub async fn set_plugins_enabled(
    state: State<'_, AppState>,
    input: SetPluginsEnabledInput,
) -> Result<(), String> {
    let (home_path, _) = resolve_instance(&state, &input.instance_id)?;
    let dir = profile_dir(&home_path, &input.profile);
    let lock = profile_lock(&state, &dir).await;
    let _guard = lock.lock().await;
    let patch_path = dir.join("cordis.patch.yml");

    let mut raw = if patch_path.exists() {
        // A WSL profile reaches cordis.patch.yml through \\wsl$\, so the read
        // goes to the blocking pool (issue #49 G3).
        let p = patch_path.clone();
        crate::wsl::run_blocking(move || {
            std::fs::read_to_string(&p).map_err(|e| format!("读取 cordis.patch.yml 失败: {e}"))
        })
        .await??
    } else {
        String::new()
    };

    // Resolve every package's real entry id(s) from its own bundle patch
    // (issue #62) before editing: the loader matches patch rows by entry id
    // exactly, so a row keyed by the package name is silently ignored. UNC
    // reads for WSL profiles go to the blocking pool (issue #49 G3).
    let resolve_dir = dir.clone();
    let resolve_packages = input.plugin_ids.clone();
    let entry_ids = crate::wsl::run_blocking(move || {
        resolve_packages
            .iter()
            .map(|p| package_entry_ids(&resolve_dir, p))
            .collect::<Vec<_>>()
    })
    .await?;

    for ids in &entry_ids {
        for entry_id in ids {
            raw = set_disabled_row(raw.as_str(), entry_id, input.enabled);
        }
    }

    // One blocking hop for the whole write-back (mkdir + write) so a UNC round
    // trip never parks a runtime worker (issue #49 G3).
    let write = crate::wsl::run_blocking(move || {
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建 profile 目录失败: {e}"))?;
        std::fs::write(&patch_path, raw).map_err(|e| format!("写入 cordis.patch.yml 失败: {e}"))
    })
    .await?;
    write?;
    Ok(())
}

/// Input for uninstalling a plugin from a profile.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallPluginInput {
    pub instance_id: String,
    pub profile: String,
    pub plugin_id: String,
}

/// Uninstalls a plugin from an instance's profile through
/// `dsh plugin --profile <name> remove <id>` (the CLI removes the dependency
/// and reconciles dsh.profile.bundles), then drops the plugin's
/// cordis.patch.yml rows (insert / disabled), which the CLI does not manage.
#[tauri::command(rename_all = "snake_case")]
pub async fn uninstall_plugin(
    app: AppHandle,
    state: State<'_, AppState>,
    input: UninstallPluginInput,
) -> Result<(), String> {
    let (home_path, version_dir, wsl) = resolve_instance_linux(&state, &input.instance_id)?;
    let fs_home = match &wsl {
        Some(distro) => {
            crate::wsl::ensure_distro_running(&state, distro).await?;
            crate::wsl::unc_path(distro, &home_path.to_string_lossy())
        }
        None => home_path.clone(),
    };
    let dir = profile_dir(&fs_home, &input.profile);
    {
        // UNC metadata call on the blocking pool (issue #71).
        let dir = dir.clone();
        if !crate::wsl::run_blocking(move || dir.exists()).await? {
            return Err(format!("Profile「{}」不存在", input.profile));
        }
    }

    // 0. Same profile serialization as installs: a removal also rewrites the
    //    manifest, so it must not race an install into the same profile.
    let lock = profile_lock(&state, &dir).await;
    let _guard = lock.lock().await;

    // 0b. Capture the package's declared entry id(s) NOW (issue #62): the CLI
    //     remove below deletes node_modules, after which the bundle patch is
    //     gone and its ids unrecoverable. Targets also include the legacy
    //     derived id and the raw package id for patches written pre-#62.
    let strip_ids = {
        let dir = dir.clone();
        let plugin_id = input.plugin_id.clone();
        crate::wsl::run_blocking(move || {
            let mut v = package_entry_ids(&dir, &plugin_id);
            if !v.contains(&plugin_id) {
                v.push(plugin_id);
            }
            v
        })
        .await?
    };

    // 1. `dsh plugin remove <id>` through the instance's own CLI: it removes
    //    the dependency and reconciles dsh.profile.bundles (a name that is no
    //    longer an installed bundle leaves the layer stack), so the manifest is
    //    never edited by hand here.
    run_dsh_plugin(
        &app,
        &state,
        "uninstall",
        &PluginCliTarget {
            version_dir: &version_dir,
            home_path: &home_path,
            profile: &input.profile,
            wsl: wsl.as_deref(),
        },
        &PluginCliOp {
            subcommand: "remove",
            spec: &input.plugin_id,
            loglevel: "warn",
            scoped_registry: None,
        },
    )
    .await?;

    // 2. Drop the plugin's rows from cordis.patch.yml (insert rows mount the
    //    plugin; disabled rows gate it). Reuse the block-stripping logic in
    //    set_disabled_row by removing any block whose id matches. The CLI
    //    remove above already deleted node_modules, so the entry ids were
    //    captured before it ran (issue #62).
    let patch_path = dir.join("cordis.patch.yml");
    // Read + rewrite on the blocking pool: for a WSL profile these are UNC
    // round trips, not local file operations (issue #49 G3).
    crate::wsl::run_blocking(move || -> Result<(), String> {
        if !patch_path.exists() {
            return Ok(());
        }
        let raw = std::fs::read_to_string(&patch_path)
            .map_err(|e| format!("读取 cordis.patch.yml 失败: {e}"))?;
        let cleaned = strip_cordis_rows(&raw, &strip_ids);
        if cleaned != raw {
            std::fs::write(&patch_path, &cleaned)
                .map_err(|e| format!("写入 cordis.patch.yml 失败: {e}"))?;
        }
        Ok(())
    })
    .await??;

    Ok(())
}

/// Number of leading spaces/tabs of a line.
fn indent_of(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ' || *c == '\t').count()
}

/// Extract the id from a raw `- id: <id>` / `id: <id>` line's trimmed text.
fn line_id(t: &str) -> Option<&str> {
    if let Some(rest) = t.strip_prefix("- id:") {
        return Some(rest.trim());
    }
    if let Some(rest) = t.strip_prefix("id:") {
        return Some(rest.trim());
    }
    None
}

/// Whether a document holds no real entry (only comments / blank / `[]`).
fn is_doc_empty(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .all(|line| line.is_empty() || line.starts_with('#') || line == "[]")
}

/// Replace the `[]` placeholder of an empty document with nothing (it would be
/// a second YAML document next to real entries) and restore it when the body
/// became empty — the shape ensure_cordis_insert and the toggle rely on.
fn replace_placeholder(text: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in text.lines() {
        if line.trim() == "[]" {
            continue;
        }
        out.push(line);
    }
    let joined = out.join("\n");
    let mut result = joined.trim_end().to_string();
    if !result.is_empty() {
        result.push('\n');
    }
    if is_doc_empty(&result) {
        result = "[]\n".to_string();
    }
    result
}

/// A row (line range) of one plugin entry in a cordis.patch.yml document.
///
/// `start`/`end` bound the entry's lines (the `- id:`/`id:` row plus its child
/// keys such as `name:`, `config:`, `disabled:`); `child_indent` is the
/// indentation of those child keys, so a toggled `disabled:` line can be
/// written at the correct level whether the entry sits at the top level or
/// inside an `- insert:` block.
struct EntryRef {
    start: usize,
    end: usize,
    child_indent: usize,
}

impl EntryRef {
    /// Match every row whose id equals one of `ids`. A top-level `- id:` /
    /// `id:` row maps to its whole following block; an `- insert:` block's
    /// child `- id:` rows map to just that child row. Rows nested inside a
    /// `config:` mapping are not top-level entries and are ignored.
    fn find_all(lines: &[&str], ids: &[&str]) -> Vec<EntryRef> {
        let mut out = Vec::new();
        let n = lines.len();
        let is_top = |idx: usize| -> bool {
            let t = lines[idx].trim();
            !t.is_empty() && !t.starts_with('#') && t != "[]" && indent_of(lines[idx]) == 0
        };

        let mut i = 0usize;
        while i < n {
            let t = lines[i].trim();
            let ind = indent_of(lines[i]);
            if ind == 0 && !t.is_empty() && !t.starts_with('#') && t != "[]" {
                if t == "- insert" || t == "- insert:" {
                    // Container end = next top-level entry or EOF.
                    let mut end = i + 1;
                    while end < n && !is_top(end) {
                        end += 1;
                    }
                    let container_child = if i + 1 < n && indent_of(lines[i + 1]) > 0 {
                        indent_of(lines[i + 1])
                    } else {
                        ind + 2
                    };
                    // Child rows inside the container.
                    let mut m = i + 1;
                    while m < end {
                        let tm = lines[m].trim();
                        let indm = indent_of(lines[m]);
                        if (tm.starts_with("- id:") || tm.starts_with("id:"))
                            && indm >= container_child
                        {
                            if let Some(id) = line_id(tm) {
                                if ids.contains(&id) {
                                    let mut child_end = m + 1;
                                    while child_end < end {
                                        let te = lines[child_end].trim();
                                        let inde = indent_of(lines[child_end]);
                                        if !te.is_empty() && !te.starts_with('#') && inde <= indm {
                                            break;
                                        }
                                        child_end += 1;
                                    }
                                    out.push(EntryRef {
                                        start: m,
                                        end: child_end,
                                        child_indent: indm + 2,
                                    });
                                }
                            }
                        }
                        m += 1;
                    }
                    i = end;
                    continue;
                }
                if let Some(id) = line_id(t) {
                    if ids.contains(&id) {
                        let mut end = i + 1;
                        while end < n && !is_top(end) {
                            end += 1;
                        }
                        out.push(EntryRef {
                            start: i,
                            end,
                            child_indent: ind + 2,
                        });
                    }
                }
                // Skip past this top-level block.
                let mut j = i + 1;
                while j < n && !is_top(j) {
                    j += 1;
                }
                i = j;
                continue;
            }
            i += 1;
        }
        out
    }

    /// All entries whose id equals `id` (convenience wrapper).
    fn from_id(lines: &[&str], id: &str) -> Vec<EntryRef> {
        Self::find_all(lines, &[id])
    }

    /// A `BTreeSet` of line indices inside the given entries.
    fn drop_mask(entries: &[EntryRef]) -> std::collections::BTreeSet<usize> {
        let mut set = std::collections::BTreeSet::new();
        for e in entries {
            for idx in e.start..e.end {
                set.insert(idx);
            }
        }
        set
    }
}

/// Strips every cordis.patch.yml block whose id equals one of `ids` (matching
/// plain `- id:` / `id:` rows, including `- insert:` wrappers) and restores
/// the `[]` placeholder when the document becomes empty.
///
/// Block-aware: removing a top-level `- id:` entry drops its whole child block
/// (its `config:`, `disabled: true`); removing an insert child drops just that
/// child row. Everything else — headers, `!!js` scalars, unrelated entries,
/// blank separators — is preserved byte-for-byte.
fn strip_cordis_rows(raw: &str, ids: &[String]) -> String {
    let lines: Vec<&str> = raw.lines().collect();
    let refs: Vec<&str> = ids.iter().map(|s| s.as_str()).collect();
    let targets = EntryRef::find_all(&lines, &refs);
    let drop = EntryRef::drop_mask(&targets);
    let kept: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter(|(index, _)| !drop.contains(index))
        .map(|(_, line)| *line)
        .collect();
    let mut result = kept.join("\n");
    if !result.is_empty() {
        result.push('\n');
    }
    if is_doc_empty(&result) {
        result = "[]\n".to_string();
    }
    result
}

/// Add or remove a `disabled: true` row for a cordis id in cordis.patch.yml.
///
/// The edit is block-aware: `disabled: true` is set/cleared on the targeted
/// entry's own row — both a plain top-level `- id:` entry and an `- insert:`
/// block's child `- id:` row are recognized, and the insert wrapper itself is
/// never touched. All other lines (comments, `!!js` scalars, unrelated blocks,
/// blank separators) are preserved byte-for-byte, so the document keeps
/// defeating neither the YAML parser nor the loader's `applyEntryPatches`
/// (which must see the inserted entry before the `disabled` override).
///
/// For a top-level entry that exists in the document (either a plain `- id:`
/// row or an `- insert:` child), the `disabled:` line is toggled on that row.
/// When the id occurs nowhere in the document and `enabled` is false a fresh
/// `- id:` + `disabled: true` override is appended (bundle-provided entries
/// are disabled exactly this way — the loader applies bundle layers first,
/// then this user layer). When `enabled` is true and the id is absent there is
/// nothing to clear, so the document is returned unchanged.
pub(crate) fn set_disabled_row(raw: &str, cordis_id: &str, enabled: bool) -> String {
    let lines: Vec<&str> = raw.lines().collect();
    let targets = EntryRef::from_id(&lines, cordis_id);

    if targets.is_empty() {
        // No row for this id in the document.
        if enabled {
            // Nothing to clear; still route through replace_placeholder so an
            // empty document keeps its `[]` placeholder instead of "\n".
            return replace_placeholder(&(raw.trim_end().to_string() + "\n"));
        }
        // Append a fresh `- id:` + `disabled: true` override for a
        // bundle-provided entry (the loader applies the bundle layer first,
        // then this user layer, so the override hits).
        let mut base = raw.trim_end().to_string();
        if !base.is_empty() {
            base.push('\n');
        }
        base.push_str("- id: ");
        base.push_str(cordis_id);
        base.push_str("\n  disabled: true\n");
        return replace_placeholder(&base);
    }

    // Edit each matched entry. Distinguish a pure `disabled:` gate (id row +
    // only a `disabled:` line, no other keys) from an entry with real content
    // (it also carries `name:` / `config:` and should keep them):
    // - disabling: ensure `disabled: true` (flip a `false`, add one if absent);
    // - enabling a pure gate: drop the block entirely (it exists only to gate);
    // - enabling a content entry: keep it, remove only the `disabled:` line.
    //
    // Edits are absolute line indices into `lines`. A `to_insert` entry anchors
    // at `t.start` (the id row): the `disabled: true` line is emitted right
    // after that row, at the entry's child indentation. A `to_delete` entry is
    // a line to drop.
    let mut to_delete: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    let mut to_insert: Vec<(usize, String)> = Vec::new(); // (anchor idx, line)
    for t in &targets {
        // Direct children of the entry (between its id row and the next
        // entry). `disabled:` may appear among them.
        let start = t.start;
        let end = t.end;

        // Collect the entry's own child keys, ignoring nested `config:`.
        let mut has_disabled = false;
        let mut disabled_on = false;
        let mut has_other = false;
        for (_idx, line) in lines.iter().enumerate().take(end).skip(start + 1) {
            let tl = line.trim();
            if tl.is_empty() || tl.starts_with('#') || indent_of(line) < t.child_indent {
                // Blank / comment / back to a shallower (non-child) level.
                continue;
            }
            if indent_of(line) != t.child_indent {
                // Deeper nesting (e.g. a `disabled:` key inside the plugin's
                // own `config:` mapping — common for MCP server options) is
                // not an entry-level toggle: ignore it entirely. Missing this
                // guard made disabling such a plugin a silent no-op.
                continue;
            }
            if let Some(value) = tl.strip_prefix("disabled:") {
                has_disabled = true;
                disabled_on = value.trim().eq_ignore_ascii_case("true");
            } else {
                has_other = true;
            }
        }

        if enabled {
            if !has_disabled {
                continue;
            }
            if has_other {
                // Keep the entry, drop only its direct disable line.
                for (idx, line) in lines.iter().enumerate().take(end).skip(start + 1) {
                    if indent_of(line) == t.child_indent && line.trim().starts_with("disabled:") {
                        to_delete.insert(idx);
                    }
                }
            } else {
                // Pure gate: remove the whole block.
                for idx in start..end {
                    to_delete.insert(idx);
                }
            }
        } else if !has_disabled {
            // Add `disabled: true` right after the id row.
            to_insert.push((
                start,
                format!("{}disabled: true", " ".repeat(t.child_indent)),
            ));
        } else if !disabled_on {
            // Flip `disabled: false` -> `disabled: true`: drop the old line and
            // add a true one in its place.
            for (idx, line) in lines.iter().enumerate().take(end).skip(start + 1) {
                if indent_of(line) == t.child_indent && line.trim().starts_with("disabled:") {
                    to_delete.insert(idx);
                    to_insert.push((idx, format!("{}disabled: true", " ".repeat(t.child_indent))));
                }
            }
        }
    }

    let mut out: Vec<String> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        out.push(line.to_string());
        // Insertions anchored at this index are emitted right after it.
        for (anchor, text) in to_insert.iter().filter(|(anchor, _)| *anchor == index) {
            let _ = anchor;
            out.push(text.clone());
        }
        if to_delete.contains(&index) {
            // Remove the line we just pushed.
            out.pop();
            // (an insertion anchored here was already emitted above the line,
            // which matches the flip case: old line removed, true line added)
            for (anchor, text) in to_insert.iter().filter(|(anchor, _)| *anchor == index) {
                let _ = anchor;
                if !out.contains(text) {
                    out.push(text.clone());
                }
            }
        }
    }

    let mut result = out.join("\n");
    if !result.is_empty() {
        result.push('\n');
    }
    // A document emptied by enabling a pure gate falls back to the `[]`
    // placeholder so it stays a valid top-level YAML array.
    replace_placeholder(&result)
}

// ---------------------------------------------------------------------------
// Commands: install task
// ---------------------------------------------------------------------------

/// Enqueues an install task: pnpm add <pkg>@<version> into the profile dir,
/// register the bundle in package.json (dsh.profile.bundles) and cordis.patch
/// insert row for non-bundle plugins. Reuses the shared pnpm store and the
/// onlyBuiltDependencies build-script opt-in.
#[tauri::command(rename_all = "snake_case")]
pub async fn start_install_plugin_task(
    app: AppHandle,
    state: State<'_, AppState>,
    input: InstallPluginInput,
) -> Result<String, String> {
    if let Some(source) = &input.install_source {
        source.install_spec(&input.plugin_id, &input.version)?;
    }
    // Validate instance + profile early. The exists() check can hit a cold
    // \\wsl$\ share, so it runs on the blocking pool (issue #71).
    let (home_path, _version) = resolve_instance(&state, &input.instance_id)?;
    let instance_name = state
        .config
        .lock()
        .unwrap()
        .instances
        .iter()
        .find(|instance| instance.id == input.instance_id)
        .map(|instance| instance.name.clone())
        .ok_or_else(|| "实例不存在".to_string())?;
    let dir = profile_dir(&home_path, &input.profile);
    {
        let dir = dir.clone();
        if !crate::wsl::run_blocking(move || dir.exists()).await? {
            return Err(format!("Profile「{}」不存在", input.profile));
        }
    }

    let profile = &input.profile;
    let label = match input.plugin_id.strip_prefix("tgz:") {
        Some(target) => {
            let base = target.rsplit(['/', '\\']).next().unwrap_or(target);
            format!("安装插件包 {base} 到「{instance_name}」的 Profile「{profile}」")
        }
        None => format!(
            "安装插件 {}@{} 到「{instance_name}」的 Profile「{profile}」",
            input.plugin_id, input.version
        ),
    };
    let task = crate::tasks::TaskInfo {
        id: new_id("t"),
        kind: "install-plugin".to_string(),
        label,
        version: input.version.clone(),
        state: crate::tasks::TaskState::Running,
        percent: 0,
        created_at: crate::tasks::now_millis_pub(),
        message: None,
        instance_id: Some(input.instance_id.clone()),
        instance_name: None,
        version_id: None,
        reserved_home_path: None,
        dedicated_home_name: None,
        logs: Vec::new(),
        child: None,
    };
    let task_id = task.id.clone();
    state.tasks.lock().await.insert(task_id.clone(), task);
    crate::tasks::emit_progress_pub(
        &app,
        &task_id,
        crate::tasks::TaskState::Running,
        0,
        None,
        None,
    );

    let worker_app = app.clone();
    let worker_task_id = task_id.clone();
    let input = input.clone();
    tauri::async_runtime::spawn(async move {
        let state = worker_app.state::<AppState>();
        run_install_plugin_task(&worker_app, &state, &worker_task_id, input).await;
    });

    Ok(task_id)
}

/// Installs a plugin from a local `.tgz` tarball (file picker or drag-drop).
/// The tarball is handed to the instance's CLI verbatim (`pnpm add` accepts
/// local tarballs); the recorded dependency name is resolved back from the
/// profile manifest afterwards, same as registry/git installs.
#[tauri::command(rename_all = "snake_case")]
pub async fn start_install_plugin_file_task(
    app: AppHandle,
    state: State<'_, AppState>,
    instance_id: String,
    profile: String,
    path: String,
) -> Result<String, String> {
    let lower = path.to_lowercase();
    if !(lower.ends_with(".tgz") || lower.ends_with(".tar.gz")) {
        return Err("仅支持 .tgz / .tar.gz 插件包".to_string());
    }
    if !std::path::Path::new(&path).is_file() {
        return Err(format!("插件包不存在: {path}"));
    }
    // WSL (issue #19 follow-up): pnpm inside the distro cannot read a Windows
    // path. Copy the tarball into the distro's managed temp dir through the
    // \\wsl$\ UNC share, then reference the Linux path in the spec.
    let mut scratch: Option<String> = None;
    let spec_path = if let Ok((_, _, Some(distro))) = resolve_instance_linux(&state, &instance_id) {
        crate::wsl::ensure_distro_running(&state, &distro).await?;
        let root = crate::wsl::WslRoot::resolve(&distro).await?;
        let tmp_dir = format!("{}/tmp", root.0);
        crate::wsl::wsl_output(&distro, &["mkdir".into(), "-p".into(), tmp_dir.clone()]).await?;
        let base = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "plugin.tgz".to_string());
        // A unique suffix avoids colliding with a concurrent install of a
        // same-named tarball; the file stays in the launcher's managed tmp
        // scratch dir inside the distro (recreated on demand).
        let linux_target = format!("{tmp_dir}/{0}-{1}", base, uuid::Uuid::new_v4());
        let unc_target = crate::wsl::unc_path(&distro, &linux_target);
        // UNC copy on the blocking pool: a cold \\wsl$\ share can stall for
        // seconds and must not park the async runtime (issue #71).
        {
            let src = path.clone();
            let dst = unc_target.clone();
            crate::wsl::run_blocking(move || {
                std::fs::copy(&src, &dst).map_err(|e| format!("复制插件包到 WSL 失败: {e}"))
            })
            .await??;
        }
        scratch = Some(linux_target.clone());
        linux_target
    } else {
        // pnpm treats Windows paths more reliably with forward slashes.
        path.replace('\\', "/")
    };
    let input = InstallPluginInput {
        plugin_id: format!("tgz:{spec_path}"),
        version: "local".to_string(),
        channel: PluginChannel::Stable,
        instance_id,
        profile,
        repo: None,
        wsl_scratch: scratch,
        install_source: None,
        scoped_registry_catalog: None,
    };
    start_install_plugin_task(app, state, input).await
}

/// Deletes a `tgz:` install's in-distro scratch copy (issue #49 Q3).
///
/// Best-effort: a failure here must never turn a successful install into an
/// error, and the directory is the launcher's own managed scratch space, so a
/// leftover file is only wasted space (reclaimed by the next install).
async fn cleanup_wsl_scratch(state: &State<'_, AppState>, instance_id: &str, scratch_linux: &str) {
    let Ok((_, _, Some(distro))) = resolve_instance_linux(state, instance_id) else {
        return;
    };
    // Defence in depth: `scratch_linux` round-trips through an IPC-deserializable
    // struct, and this function deletes whatever it names inside the distro.
    // The launcher only ever creates scratch files under `<WslRoot>/tmp`, so
    // refuse anything else instead of trusting the caller (issue #49 A9).
    let Ok(root) = crate::wsl::WslRoot::resolve(&distro).await else {
        return;
    };
    let tmp_prefix = format!("{}/tmp/", root.0);
    if !scratch_linux.starts_with(&tmp_prefix) {
        crate::log_warn!("拒绝清理发行版内非临时路径: {scratch_linux}");
        return;
    }
    // The distro may have been shut down since the copy; do not boot it just to
    // delete a scratch file.
    let script = format!("rm -f {}", crate::wsl::sh_quote(scratch_linux));
    if let Err(e) = crate::wsl::wsl_output(&distro, &["bash".into(), "-lc".into(), script]).await {
        crate::log_warn!("清理 WSL 插件临时包失败（{scratch_linux}）: {e}");
    }
}

async fn run_install_plugin_task(
    app: &AppHandle,
    state: &State<'_, AppState>,
    task_id: &str,
    input: InstallPluginInput,
) {
    let result = do_install_plugin(app, state, task_id, &input).await;
    // Issue #49 Q3: drop the in-distro scratch copy of a local tarball once the
    // install has settled (success or failure). Without this every tgz install
    // leaves a file behind in ~/.dsh-launcher/tmp inside the distro.
    if let Some(scratch) = &input.wsl_scratch {
        cleanup_wsl_scratch(state, &input.instance_id, scratch).await;
    }
    let mut tasks = state.tasks.lock().await;
    if let Some(task) = tasks.get_mut(task_id) {
        if task.state == crate::tasks::TaskState::Cancelled {
            return;
        }
        match result {
            Ok(()) => {
                task.state = crate::tasks::TaskState::Done;
                task.percent = 100;
                crate::tasks::emit_progress_pub(
                    app,
                    task_id,
                    crate::tasks::TaskState::Done,
                    100,
                    None,
                    Some(input.instance_id.clone()),
                );
            }
            Err(msg) => {
                task.state = crate::tasks::TaskState::Error;
                task.message = Some(msg.clone());
                crate::tasks::push_log_locked_pub(task, &format!("error: {msg}"));
                let pct = task.percent;
                drop(tasks);
                crate::tasks::emit_progress_pub(
                    app,
                    task_id,
                    crate::tasks::TaskState::Error,
                    pct,
                    Some(msg),
                    None,
                );
            }
        }
    }
}

async fn do_install_plugin(
    app: &AppHandle,
    state: &State<'_, AppState>,
    task_id: &str,
    input: &InstallPluginInput,
) -> Result<(), String> {
    let (home_path, version_dir, wsl) = resolve_instance_linux(state, &input.instance_id)?;
    // Post-install reads (package.json, bundles, cordis rows) run through the
    // Windows-visible path: \\wsl$\ for WSL instances, the path itself for
    // local ones.
    let fs_home = match &wsl {
        Some(distro) => {
            crate::wsl::ensure_distro_running(state, distro).await?;
            crate::wsl::unc_path(distro, &home_path.to_string_lossy())
        }
        None => home_path.clone(),
    };
    let dir = profile_dir(&fs_home, &input.profile);

    // Spec: tarball ids (`tgz:`) install the URL/path verbatim; npm packages
    // use <pkg>@<version>; git-hosted (github:) plugins install the repo at a
    // ref — a commit sha for alpha, a release tag for stable/beta — plus an
    // optional `&path:<subdir>` for monorepo plugins.
    let spec = if let Some(source) = &input.install_source {
        source.install_spec(&input.plugin_id, &input.version)?
    } else {
        match input.plugin_id.strip_prefix("tgz:") {
            Some(target) => target.to_string(),
            None => match parse_github_id(&input.plugin_id) {
                Some((repo, subpath)) => {
                    github_install_spec(&repo, &input.version, subpath.as_deref())
                }
                None => match input.channel {
                    PluginChannel::Alpha => {
                        // Live/unverified entries have no catalog entry to look up;
                        // the frontend passes the repo hint with the install input.
                        let repo = resolve_repo(&input.plugin_id, input.repo.as_deref())
                            .ok_or_else(|| format!("插件 {} 没有 GitHub 仓库", input.plugin_id))?;
                        format!("github:{repo}#{}", input.version)
                    }
                    _ => format!("{}@{}", input.plugin_id, input.version),
                },
            },
        }
    };

    crate::tasks::push_task_log_pub(
        app,
        state,
        task_id,
        &format!("安装 {spec} 到 {}", dir.display()),
    )
    .await;

    // 0. Serialize against this profile: `dsh plugin` is a read-modify-write
    //    cycle over the profile's package.json (pnpm writes dependencies, then
    //    the CLI reconciles dsh.profile.bundles from the installed state), so
    //    parallel installs into one profile clobber each other and only the
    //    last plugin survives. Queue instead.
    let lock = profile_lock(state, &dir).await;
    let guard = match lock.try_lock() {
        Ok(g) => g,
        Err(_) => {
            // Queued behind another operation on this profile: reflect that in
            // the task state so the UI shows the queue depth instead of a row
            // of "running" tasks that are actually waiting.
            set_task_queued(app, state, task_id).await;
            crate::tasks::push_task_log_pub(
                app,
                state,
                task_id,
                "该 profile 正在执行其他插件操作，排队等待…",
            )
            .await;
            lock.lock().await
        }
    };
    let _guard = guard;
    // Cancelled while queued: stop before touching the profile.
    if task_cancelled(state, task_id).await {
        return Err("已取消".to_string());
    }
    set_task_running(app, state, task_id).await;
    let scoped_registry = scoped_install_registry(state.inner(), input).await?;

    // 1. `dsh plugin add <spec>` through the instance's own CLI: it installs
    //    into the profile dir and reconciles dsh.profile.bundles itself, so the
    //    launcher neither drives pnpm nor guesses the layer list.
    run_dsh_plugin(
        app,
        state,
        task_id,
        &PluginCliTarget {
            version_dir: &version_dir,
            home_path: &home_path,
            profile: &input.profile,
            wsl: wsl.as_deref(),
        },
        &PluginCliOp {
            subcommand: "add",
            spec: &spec,
            loglevel: "http",
            scoped_registry: scoped_registry.as_ref(),
        },
    )
    .await?;

    // 2. Resolve the real package name the plugin was recorded under. pnpm
    //    keys dependencies by package name: for npm installs that IS the
    //    plugin id, but for git-hosted installs the id is a `github:` spec
    //    and the spec lands in the dependency VALUE. Every downstream id use
    //    (bundles check, cordis mount row) needs the real name — mounting the
    //    raw github: spec makes cordis import it as an ESM URL and the whole
    //    profile fails to boot with ERR_UNSUPPORTED_ESM_URL_SCHEME.
    // UNC manifest read on the blocking pool (issue #71).
    let resolved_name = {
        let dir = dir.clone();
        let plugin_id = input.plugin_id.clone();
        let spec = spec.clone();
        crate::wsl::run_blocking(move || resolve_installed_name(&dir, &plugin_id, &spec)).await?
    };
    let installed_name = match resolved_name {
        Some(name) => {
            if input.install_source.is_some() && name != input.plugin_id {
                return Err(format!(
                    "安装包名 {name} 与索引声明 {} 不一致",
                    input.plugin_id
                ));
            }
            if name != input.plugin_id {
                crate::tasks::push_task_log_pub(
                    app,
                    state,
                    task_id,
                    &format!("插件已安装为包「{name}」"),
                )
                .await;
            }
            name
        }
        None => {
            if input.install_source.is_some() {
                return Err(format!(
                    "无法确认官方索引插件 {} 的安装结果",
                    input.plugin_id
                ));
            }
            if input.plugin_id.starts_with("github:") || input.plugin_id.starts_with("tgz:") {
                // Boot safety: never mount an unresolved github:/tgz: id.
                let msg = format!(
                    "无法在 package.json 中定位 {} 的已安装包名，跳过 cordis 挂载（请检查 profile）",
                    input.plugin_id
                );
                crate::log_warn!("{msg}");
                crate::tasks::push_task_log_pub(app, state, task_id, &msg).await;
                return Ok(());
            }
            input.plugin_id.clone()
        }
    };

    // 3. Bundle registration is the CLI's job (reconciled from the installed
    //    state). Read back its verdict: a package listed in
    //    dsh.profile.bundles is mounted as a profile layer, and adding a
    //    cordis.patch.yml insert row on top would mount it twice — the loader
    //    then fails with `duplicate loader entry id`. Only a plain package
    //    (no `dsh.bundle.patch`, so not reconciled into bundles) needs the
    //    explicit insert row.
    // UNC manifest read on the blocking pool (issue #71).
    let is_bundle_layer = {
        let dir = dir.clone();
        let name = installed_name.clone();
        crate::wsl::run_blocking(move || manifest_lists_bundle(&dir, &name)).await??
    };
    if is_bundle_layer {
        crate::tasks::push_task_log_pub(
            app,
            state,
            task_id,
            "CLI 已将插件登记为 profile 层（dsh.profile.bundles），跳过 cordis insert 行",
        )
        .await;
    } else {
        let dir = dir.clone();
        let name = installed_name.clone();
        crate::wsl::run_blocking(move || ensure_cordis_insert(&dir, &name)).await??;
        crate::tasks::push_task_log_pub(
            app,
            state,
            task_id,
            "插件未声明 dsh.bundle.patch，已写入 cordis.patch.yml insert 行以挂载",
        )
        .await;
    }

    Ok(())
}

/// Whether the profile manifest lists the package in `dsh.profile.bundles`
/// after the CLI reconciled it.
fn manifest_lists_bundle(profile_dir: &std::path::Path, plugin_id: &str) -> Result<bool, String> {
    let manifest = read_profile_manifest(profile_dir)?;
    Ok(manifest
        .pointer("/dsh/profile/bundles")
        .and_then(|b| b.as_array())
        .map(|arr| arr.iter().any(|b| b.as_str() == Some(plugin_id)))
        .unwrap_or(false))
}

/// Resolves the dependency key under which an install landed in the profile
/// manifest: the real package name of the installed plugin. npm installs key
/// by package name already; git-hosted installs record the `github:` spec as
/// the dependency VALUE under the real name. Returns None when nothing in
/// `dependencies` matches.
fn resolve_installed_name(dir: &std::path::Path, plugin_id: &str, spec: &str) -> Option<String> {
    let manifest = read_profile_manifest(dir).ok()?;
    let deps = manifest.get("dependencies")?.as_object()?;
    // pnpm records a git-hosted spec verbatim as the dependency value.
    for (name, value) in deps {
        if value.as_str() == Some(spec) {
            return Some(name.clone());
        }
    }
    // Tarball installs may be recorded with a normalized value (file:…,
    // resolved mirrors); fall back to matching the tarball's basename.
    if let Some(target) = plugin_id.strip_prefix("tgz:") {
        let base = target.rsplit(['/', '\\']).next().unwrap_or(target);
        for (name, value) in deps {
            if value.as_str().map(|v| v.ends_with(base)).unwrap_or(false) {
                return Some(name.clone());
            }
        }
        return None;
    }
    // npm install: the key is the package name (the spec may carry @version).
    let base = match plugin_id.rfind('@') {
        Some(i) if i > 0 => &plugin_id[..i],
        _ => plugin_id,
    };
    if deps.contains_key(base) {
        return Some(base.to_string());
    }
    // The CLI/pnpm may normalise the recorded value; accept any value that
    // starts with the github: repo part of the spec.
    if let Some((repo, _)) = spec.split('#').next().and_then(parse_github_id) {
        let prefix = format!("github:{repo}");
        for (name, value) in deps {
            if value.as_str().is_some_and(|v| v.starts_with(&prefix)) {
                return Some(name.clone());
            }
        }
    }
    None
}

/// Lock key for a profile directory. Windows filesystems are
/// case-insensitive, so the key is lowercased there: two instances that share
/// a DSH_HOME must contend for the same lock.
fn profile_lock_key(profile_dir: &std::path::Path) -> String {
    let raw = profile_dir.to_string_lossy().to_string();
    if cfg!(windows) {
        raw.to_lowercase()
    } else {
        raw
    }
}

/// The mutex guarding one profile directory, created on first use.
pub(crate) async fn profile_lock(
    state: &State<'_, AppState>,
    profile_dir: &std::path::Path,
) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let key = profile_lock_key(profile_dir);
    let mut locks = state.profile_locks.lock().await;
    locks.entry(key).or_default().clone()
}

/// Marks the task as waiting in the profile queue (no work started yet).
async fn set_task_queued(app: &AppHandle, state: &State<'_, AppState>, task_id: &str) {
    let mut tasks = state.tasks.lock().await;
    if let Some(task) = tasks.get_mut(task_id) {
        if task.state == crate::tasks::TaskState::Cancelled {
            return;
        }
        task.state = crate::tasks::TaskState::Queued;
        task.percent = 0;
    }
    drop(tasks);
    crate::tasks::emit_progress_pub(app, task_id, crate::tasks::TaskState::Queued, 0, None, None);
}

/// Promotes a queued task to running once it owns the profile lock.
async fn set_task_running(app: &AppHandle, state: &State<'_, AppState>, task_id: &str) {
    let mut tasks = state.tasks.lock().await;
    if let Some(task) = tasks.get_mut(task_id) {
        if task.state == crate::tasks::TaskState::Cancelled {
            return;
        }
        task.state = crate::tasks::TaskState::Running;
    }
    drop(tasks);
    crate::tasks::emit_progress_pub(
        app,
        task_id,
        crate::tasks::TaskState::Running,
        0,
        None,
        None,
    );
}

/// Whether the task was cancelled while it waited in the queue.
async fn task_cancelled(state: &State<'_, AppState>, task_id: &str) -> bool {
    state
        .tasks
        .lock()
        .await
        .get(task_id)
        .map(|t| t.state == crate::tasks::TaskState::Cancelled)
        .unwrap_or(false)
}

/// Which instance/profile a `dsh plugin` invocation targets. Paths are the
/// instance's *Linux* (in-distro) paths; for local Windows instances they
/// equal the Windows paths. `wsl` carries the distro when the instance runs
/// inside one (issue #19 follow-up): the CLI then executes through wsl.exe
/// with the distro's managed node/pnpm, and the pre/post file preparation
/// runs against the `\\wsl$\` UNC share.
struct PluginCliTarget<'a> {
    version_dir: &'a std::path::Path,
    home_path: &'a std::path::Path,
    profile: &'a str,
    wsl: Option<&'a str>,
}

/// What the invocation does: a pnpm subcommand (`add` / `remove`), its
/// package spec, and the pnpm log level to forward.
struct PluginCliOp<'a> {
    subcommand: &'a str,
    spec: &'a str,
    loglevel: &'a str,
    scoped_registry: Option<&'a ScopedRegistry>,
}

struct ScopedRegistry {
    key: String,
    url: String,
    may_configure: bool,
}

fn package_scope(name: &str) -> Option<&str> {
    let (scope, _) = name.split_once('/')?;
    scope.starts_with('@').then_some(scope)
}

fn cached_catalog_matches(
    cache: &SourceCache,
    source: &PluginSourceConfig,
    input: &InstallPluginInput,
) -> bool {
    cache.plugins.iter().any(|entry| {
        entry.id == input.plugin_id
            && entry.source == source.id
            && entry.catalog.as_ref().is_some_and(|catalog| {
                catalog.index_url == source.url
                    && catalog.versions.iter().any(|version| {
                        version.version == input.version
                            && Some(&version.source) == input.install_source.as_ref()
                    })
            })
    })
}

async fn scoped_install_registry(
    state: &AppState,
    input: &InstallPluginInput,
) -> Result<Option<ScopedRegistry>, String> {
    let Some(crate::market_index::InstallSource::Npm { registry }) = &input.install_source else {
        return Ok(None);
    };
    let url =
        crate::market_index::scoped_registry_url(registry.as_deref().unwrap_or(NPM_REGISTRY))?;
    let public = url == format!("{NPM_REGISTRY}/");
    if public && package_scope(&input.plugin_id).is_none() {
        return Ok(None);
    }
    let scope = package_scope(&input.plugin_id)
        .filter(|scope| !scope.eq_ignore_ascii_case("@deepseek-ai"))
        .ok_or("私有 npm 源只允许非 DSH 核心的 scoped 包")?;
    let may_configure = if public {
        false
    } else if let Some(id) = &input.scoped_registry_catalog {
        let source = effective_plugin_sources(state)
            .into_iter()
            .find(|src| src.enabled && src.kind == SourceKind::Primary && &src.id == id)
            .ok_or("插件来源不再是已启用的主目录，请刷新市场后重试")?;
        crate::market_index::catalog_https_url(&source.url)?;
        let cache_dir = state.data_dir.join("plugin-cache");
        let input = input.clone();
        let matched = crate::wsl::run_blocking(move || {
            read_source_cache(&cache_dir, &source.id)
                .as_ref()
                .is_some_and(|cache| cached_catalog_matches(cache, &source, &input))
        })
        .await?;
        if !matched {
            return Err("无法确认所选插件版本及其私有源，请刷新市场后重试".into());
        }
        true
    } else {
        false
    };
    Ok(Some(ScopedRegistry {
        key: format!("{scope}:registry"),
        url,
        may_configure,
    }))
}

fn read_optional_profile_file(path: &std::path::Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("读取 profile 配置失败: {error}")),
    }
}

fn scope_assignments<'a>(raw: &'a str, key: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    raw.lines().filter_map(move |line| {
        let line = line.trim_start_matches('\u{feff}').trim();
        let (name, value) = line.split_once('=')?;
        name.trim()
            .trim_matches(['"', '\''])
            .eq_ignore_ascii_case(key)
            .then(|| value.trim().trim_matches(['"', '\'']))
    })
}

// Some(None) denotes an existing ambiguous scope. Never send it to public npm.
fn profile_update_scope(package: &str, npmrc: &str, workspace: &str) -> Option<Option<String>> {
    let scope = package_scope(package)?;
    let key = format!("{scope}:registry");
    let mut expected = None;
    for value in scope_assignments(npmrc, &key) {
        let Ok(value) = crate::market_index::scoped_registry_url(value) else {
            return Some(None);
        };
        if expected.as_deref().is_some_and(|old| old != value.as_str()) {
            return Some(None);
        }
        expected = Some(value);
    }
    if !workspace.trim().is_empty() {
        let Ok(workspace) = serde_yaml::from_str::<serde_yaml::Value>(workspace) else {
            return Some(None);
        };
        if let Some(value) = workspace.get("registries").and_then(|v| v.get(scope)) {
            let Some(value) = value
                .as_str()
                .and_then(|url| crate::market_index::scoped_registry_url(url).ok())
            else {
                return Some(None);
            };
            if expected.as_deref().is_some_and(|old| old != value.as_str()) {
                return Some(None);
            }
            expected = Some(value);
        }
    }
    expected.map(Some)
}

fn scoped_npmrc_edit(raw: &str, registry: &ScopedRegistry) -> Result<Option<String>, String> {
    let mut present = false;
    for value in scope_assignments(raw, &registry.key) {
        if crate::market_index::scoped_registry_url(value)
            .ok()
            .as_deref()
            != Some(registry.url.as_str())
        {
            return Err(format!("profile 已为 {} 配置了其他 npm 源", registry.key));
        }
        present = true;
    }
    if present {
        return Ok(None);
    }
    let newline = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let separator = if raw.is_empty() || raw.ends_with('\n') {
        ""
    } else {
        newline
    };
    Ok(Some(format!(
        "{raw}{separator}{}={}{newline}",
        registry.key, registry.url
    )))
}

/// Query the exact pnpm binary the DSH process uses. pnpm 11's workspace
/// registries and other layers can override .npmrc; never log the output.
async fn effective_scoped_registry(
    target: &PluginCliTarget<'_>,
    dir: &std::path::Path,
    node: &std::path::Path,
    pnpm: &std::path::Path,
    key: &str,
) -> Result<Option<String>, String> {
    let mut cmd = if let Some(distro) = target.wsl {
        let node_dir = node.parent().ok_or("无法定位 WSL Node")?.to_string_lossy();
        let pnpm_dir = pnpm.parent().ok_or("无法定位 WSL pnpm")?.to_string_lossy();
        let home = target.home_path.to_string_lossy();
        let linux_dir = format!("{}/profiles/{}", home.trim_end_matches('/'), target.profile);
        let shell = format!(
            "export PATH={}:{}:\"$PATH\"; cd -- {} && {} config get {}",
            crate::wsl::sh_quote(&node_dir),
            crate::wsl::sh_quote(&pnpm_dir),
            crate::wsl::sh_quote(&linux_dir),
            crate::wsl::sh_quote(&pnpm.to_string_lossy()),
            crate::wsl::sh_quote(key)
        );
        crate::wsl::wsl_bash(distro, &shell)
    } else {
        let mut cmd = tokio::process::Command::new(pnpm);
        crate::process::hide_console(&mut cmd);
        cmd.current_dir(dir).args(["config", "get", key]);
        cmd
    };
    cmd.env("CI", "true").kill_on_drop(true);
    let result = tokio::time::timeout(std::time::Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| "读取 pnpm 生效的 npm 源配置超时")?
        .map_err(|_| "无法读取 pnpm 生效的 npm 源配置")?;
    if !result.status.success() {
        return Err("无法读取 pnpm 生效的 npm 源配置".into());
    }
    let value = std::str::from_utf8(&result.stdout)
        .map_err(|_| "无法解析 pnpm npm 源配置")?
        .trim();
    if matches!(value, "" | "undefined") {
        return Ok(None);
    }
    crate::market_index::scoped_registry_url(value)
        .map(Some)
        .map_err(|_| "pnpm 生效的 npm 源设置无效或含有凭据，已停止安装".into())
}

async fn ensure_scoped_registry(
    target: &PluginCliTarget<'_>,
    dir: &std::path::Path,
    node: &std::path::Path,
    pnpm: &std::path::Path,
    registry: &ScopedRegistry,
) -> Result<(), String> {
    let path = dir.join(".npmrc");
    let (before, edit) = {
        let path = path.clone();
        let registry = ScopedRegistry {
            key: registry.key.clone(),
            url: registry.url.clone(),
            may_configure: registry.may_configure,
        };
        crate::wsl::run_blocking(move || -> Result<_, String> {
            let before = read_profile_npmrc(&path)?;
            let edit = scoped_npmrc_edit(before.as_deref().unwrap_or_default(), &registry)?;
            Ok((before, edit))
        })
        .await??
    };
    let effective = effective_scoped_registry(target, dir, node, pnpm, &registry.key).await?;
    if effective.as_deref() == Some(registry.url.as_str())
        || (effective.is_none() && registry.url == format!("{NPM_REGISTRY}/") && edit.is_some())
    {
        return Ok(());
    }
    if effective.is_some() || edit.is_none() {
        return Err(format!("{} 的实际 pnpm 源与所选来源冲突", registry.key));
    }
    if !registry.may_configure {
        return Err(format!(
            "{} 尚未配置私有源，请在市场中明确确认后安装",
            registry.key
        ));
    }
    let edit = edit.expect("checked above");
    let (file, before, edit) = crate::wsl::run_blocking(move || -> Result<_, String> {
        let file = append_profile_scope(&path, before.as_deref(), &edit)?;
        Ok((file, before, edit))
    })
    .await??;
    let verified = effective_scoped_registry(target, dir, node, pnpm, &registry.key).await;
    if matches!(verified, Ok(Some(ref effective)) if effective == &registry.url) {
        return Ok(());
    }
    // Use the opened file, not the path: never follow a replacement symlink.
    crate::wsl::run_blocking(move || {
        rollback_profile_scope(file, before.as_deref().unwrap_or_default(), &edit)
    })
    .await??;
    Err(format!("{} 的私有 npm 源未生效，已停止安装", registry.key))
}

fn read_profile_npmrc(path: &std::path::Path) -> Result<Option<String>, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_file() => Err("profile .npmrc 不是普通文件".into()),
        Ok(_) => read_optional_profile_file(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("读取 profile .npmrc 失败: {error}")),
    }
}

/// Append only the approved setting, preserving existing bytes and file rights
/// without making a temporary copy of credentials.
fn append_profile_scope(
    path: &std::path::Path,
    before: Option<&str>,
    edit: &str,
) -> Result<std::fs::File, String> {
    use std::io::{Read, Seek, SeekFrom, Write};
    if read_profile_npmrc(path)?.as_deref() != before {
        return Err("profile .npmrc 已变化，请重试".into());
    }
    let expected = before.unwrap_or_default();
    let err = |e| format!("追加 profile .npmrc 失败: {e}");
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(before.is_none());
    let mut file = options.open(path).map_err(err)?;
    let mut actual = String::new();
    file.read_to_string(&mut actual).map_err(err)?;
    if actual != expected || read_profile_npmrc(path)?.as_deref() != Some(expected) {
        return Err("profile .npmrc 已变化，请重试".into());
    }
    let append = edit
        .strip_prefix(expected)
        .ok_or("无效的 profile .npmrc 追加")?;
    file.seek(SeekFrom::End(0)).map_err(err)?;
    if let Err(error) = file
        .write_all(append.as_bytes())
        .and_then(|()| file.sync_data())
    {
        let _ = rollback_profile_scope(file, expected, edit);
        return Err(err(error));
    }
    Ok(file)
}

fn rollback_profile_scope(mut file: std::fs::File, before: &str, edit: &str) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom};
    let err = |e| format!("恢复 profile .npmrc 失败: {e}");
    let mut actual = Vec::new();
    file.seek(SeekFrom::Start(0)).map_err(err)?;
    file.read_to_end(&mut actual).map_err(err)?;
    if actual.starts_with(before.as_bytes()) && edit.as_bytes().starts_with(&actual) {
        file.set_len(before.len() as u64).map_err(err)?;
        file.sync_data().map_err(err)?;
    }
    Ok(())
}

/// Runs one `dsh plugin --profile <name> <pnpm subcommand> <spec/id>` through
/// the instance's own CLI, streaming its output into the task log.
///
/// The launcher still prepares the two things the CLI does not: the
/// build-scripts opt-in (pnpm ≥10 `onlyBuiltDependencies` / pnpm 11
/// `allowBuilds`) and the profile `.npmrc` peer policy. When pnpm 11 blocks
/// build scripts it writes `set this to true or false` placeholders and fails
/// with ERR_PNPM_IGNORED_BUILDS; the placeholders are approved and the
/// invocation is retried once so native deps (node-pty, koffi, esbuild,
/// sharp…) actually build. The CLI prints the same advice for git-hosted
/// plugins, which this automates.
async fn run_dsh_plugin(
    app: &AppHandle,
    state: &State<'_, AppState>,
    task_id: &str,
    target: &PluginCliTarget<'_>,
    op: &PluginCliOp<'_>,
) -> Result<(), String> {
    let (version_dir, home_path, profile) = (target.version_dir, target.home_path, target.profile);
    let (subcommand, spec, loglevel) = (op.subcommand, op.spec, op.loglevel);

    // WSL (issue #19 follow-up): file preparation runs against the distro's
    // \\wsl$\ UNC share, the CLI runs inside the distro with the distro's
    // managed node/pnpm, and pnpm uses the distro-side store.
    let fs_home = match target.wsl {
        Some(distro) => {
            crate::wsl::ensure_distro_running(state, distro).await?;
            crate::wsl::unc_path(distro, &home_path.to_string_lossy())
        }
        None => home_path.to_path_buf(),
    };
    let dir = profile_dir(&fs_home, profile);
    // UNC round trips (WSL profiles) must not stall the async runtime (issue
    // #49 G3 / #71): directory creation + the two manifest fixups run on the
    // blocking pool.
    {
        let dir = dir.clone();
        crate::wsl::run_blocking(move || -> Result<(), String> {
            std::fs::create_dir_all(&dir).map_err(|e| format!("创建 profile 目录失败: {e}"))?;
            Ok(())
        })
        .await??;
    }

    // Resolve the CLI's node + pnpm: local uses the launcher-managed Windows
    // pnpm; WSL ensures the distro's node/pnpm are installed first.
    let (node_exe, pnpm_prog, linux_store) = match target.wsl {
        Some(distro) => {
            let root = crate::wsl::WslRoot::resolve(distro).await?;
            crate::wsl::ensure_node(app, state, task_id, distro, &root).await?;
            let pnpm = crate::wsl::ensure_pnpm(app, state, task_id, distro, &root).await?;
            let node = std::path::PathBuf::from(root.node_exe());
            (node, std::path::PathBuf::from(pnpm), root.pnpm_store())
        }
        None => (
            std::path::PathBuf::from(crate::process::node()),
            ensure_pnpm_for_plugins(app, state, task_id).await?,
            state
                .data_dir
                .join(".pnpm-store")
                .to_string_lossy()
                .to_string(),
        ),
    };
    // DSH metadata preflight, pnpm, and any store relink must agree.
    if let Some(registry) = op.scoped_registry {
        ensure_scoped_registry(target, &dir, &node_exe, &pnpm_prog, registry).await?;
    }
    {
        let dir = dir.clone();
        crate::wsl::run_blocking(move || -> Result<(), String> {
            ensure_build_scripts_allowed(&dir)?;
            ensure_profile_npmrc(&dir)
        })
        .await??;
    }
    let what = format!("dsh plugin {subcommand}");

    // A node_modules tree linked from a *different* pnpm store (e.g. the
    // profile was first populated by a manual `dsh plugin` run that used the
    // user's global store) makes every pnpm op fail with
    // ERR_PNPM_UNEXPECTED_STORE. Detect the mismatch up front — with
    // `--loglevel=warn` (removals) pnpm prints nothing the log matcher could
    // catch, so the log-based retry below would never fire — and relink.
    // UNC read on the blocking pool (issue #71).
    let linked_store = {
        let dir = dir.clone();
        crate::wsl::run_blocking(move || linked_store_dir(&dir)).await?
    };
    if let Some(linked) = linked_store {
        if !store_paths_match(&linked, &linux_store) {
            crate::tasks::push_task_log_pub(
                app,
                state,
                task_id,
                &format!(
                    "node_modules 链接自其他 pnpm store（{linked}），按 pnpm 提示重新链接后重试…"
                ),
            )
            .await;
            relink_profile_store(app, state, task_id, target, &node_exe, &pnpm_prog, loglevel)
                .await?;
        }
    }

    for attempt in 1..=2 {
        let mut args: Vec<String> = vec![subcommand.to_string(), spec.to_string()];
        args.extend(forwarded_pnpm_flags(loglevel, subcommand, &linux_store));
        let cmd = dsh_plugin_command(
            target.wsl,
            version_dir,
            home_path,
            profile,
            &args,
            &node_exe,
            &pnpm_prog,
        )
        .await?;

        match crate::tasks::run_streamed_command(app, state, task_id, cmd, &what).await {
            Ok(()) => return Ok(()),
            Err(_e) if attempt == 1 && task_log_mentions_ignored_builds(state, task_id) => {
                crate::tasks::push_task_log_pub(
                    app,
                    state,
                    task_id,
                    "pnpm 11 拦截了依赖构建脚本，正在批准 allowBuilds 后重试…",
                )
                .await;
                let dir = dir.clone();
                crate::wsl::run_blocking(move || ensure_build_scripts_allowed(&dir)).await??;
            }
            Err(_e) if attempt == 1 && task_log_mentions_unexpected_store(state, task_id) => {
                crate::tasks::push_task_log_pub(
                    app,
                    state,
                    task_id,
                    "pnpm 报告 store 位置不一致，正在重新链接 node_modules 后重试…",
                )
                .await;
                relink_profile_store(app, state, task_id, target, &node_exe, &pnpm_prog, loglevel)
                    .await?;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("attempt loop covers both attempts")
}

/// Reads the store a profile's `node_modules` is currently linked from, via
/// the `storeDir` line pnpm records in `node_modules/.modules.yaml`.
fn linked_store_dir(profile_dir: &std::path::Path) -> Option<String> {
    let raw =
        std::fs::read_to_string(profile_dir.join("node_modules").join(".modules.yaml")).ok()?;
    for line in raw.lines() {
        if let Some(v) = line.trim().strip_prefix("storeDir:") {
            let v = v.trim().trim_matches('"').trim_matches('\'');
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Whether two store paths point at the same store. pnpm records the
/// versioned subdirectory (`<store>/v11`) while the launcher pins the base
/// dir, so a path containing the other as a prefix also counts as a match.
/// Windows filesystems are case-insensitive and pnpm may emit either slash.
fn store_paths_match(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        let s = s.replace('/', "\\");
        let s = s.trim_end_matches('\\');
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            s.to_string()
        }
    };
    let (a, b) = (norm(a), norm(b));
    a == b || a.starts_with(&format!("{b}\\")) || b.starts_with(&format!("{a}\\"))
}

/// Whether the task's streamed log mentions pnpm's unexpected-store failure
/// (ERR_PNPM_UNEXPECTED_STORE / "Unexpected store location"). Fallback for
/// the proactive `linked_store_dir` check, which only covers stores pnpm
/// recorded in `.modules.yaml`.
fn task_log_mentions_unexpected_store(state: &State<'_, AppState>, task_id: &str) -> bool {
    let tasks = state.tasks.try_lock().map(|t| t.clone()).ok();
    tasks
        .and_then(|t| t.get(task_id).map(|t| t.logs.clone()))
        .map(|logs| {
            logs.iter().any(|l| {
                l.contains("ERR_PNPM_UNEXPECTED_STORE") || l.contains("Unexpected store location")
            })
        })
        .unwrap_or(false)
}

/// Relinks a profile's `node_modules` onto the launcher's pinned store.
/// pnpm's own remedy for ERR_PNPM_UNEXPECTED_STORE is a plain reinstall,
/// which re-imports the lockfile packages from the new store without
/// touching package.json; routing it through `dsh plugin install` keeps the
/// CLI's bundle reconciliation in the loop.
async fn relink_profile_store(
    app: &AppHandle,
    state: &State<'_, AppState>,
    task_id: &str,
    target: &PluginCliTarget<'_>,
    node_exe: &std::path::Path,
    pnpm_prog: &std::path::Path,
    loglevel: &str,
) -> Result<(), String> {
    let linux_store = match target.wsl {
        Some(distro) => crate::wsl::WslRoot::resolve(distro).await?.pnpm_store(),
        None => state
            .data_dir
            .join(".pnpm-store")
            .to_string_lossy()
            .to_string(),
    };
    let mut args: Vec<String> = vec!["install".to_string()];
    args.extend(forwarded_pnpm_flags(loglevel, "install", &linux_store));
    let cmd = dsh_plugin_command(
        target.wsl,
        target.version_dir,
        target.home_path,
        target.profile,
        &args,
        node_exe,
        pnpm_prog,
    )
    .await?;
    crate::tasks::run_streamed_command(
        app,
        state,
        task_id,
        cmd,
        "dsh plugin install（重新链接 store）",
    )
    .await
}

/// Whether the task's streamed log mentions pnpm's ignored-build-scripts
/// failure (ERR_PNPM_IGNORED_BUILDS / "Ignored build scripts"). The error
/// text returned by run_streamed_command only carries the last meaningful
/// line, so we inspect the full log instead.
fn task_log_mentions_ignored_builds(state: &State<'_, AppState>, task_id: &str) -> bool {
    let tasks = state.tasks.try_lock().map(|t| t.clone()).ok();
    tasks
        .and_then(|t| t.get(task_id).map(|t| t.logs.clone()))
        .map(|logs| {
            logs.iter().any(|l| {
                l.contains("ERR_PNPM_IGNORED_BUILDS") || l.contains("Ignored build scripts")
            })
        })
        .unwrap_or(false)
}

/// Builds a `dsh plugin --profile <name> <pnpm args…>` invocation for an
/// instance's own CLI version.
///
/// Profile plugin management is a CLI-private flow: `dsh plugin` initializes
/// the profile when needed, forwards the remaining arguments to pnpm with
/// cwd = the profile directory, and then reconciles `dsh.profile.bundles`
/// against the *installed* state (a dependency whose package declares
/// `dsh.bundle.patch` joins the layer stack; one that no longer does leaves
/// it). Driving pnpm ourselves would produce a tree the CLI does not expect
/// and would leave the layer list to be guessed at, so every install and
/// removal goes through the CLI of the version that instance runs.
///
/// The CLI resolves pnpm from PATH, so the launcher's pinned pnpm
/// (`REQUIRED_PNPM_MAJOR`) is prepended to PATH: the pin then also applies
/// inside the CLI's own pnpm invocation.
async fn dsh_plugin_command(
    distro: Option<&str>,
    version_dir: &std::path::Path,
    home_path: &std::path::Path,
    profile: &str,
    pnpm_args: &[String],
    node_exe: &std::path::Path,
    pnpm_prog: &std::path::Path,
) -> Result<tokio::process::Command, String> {
    // pnpm 的进度报告器不显示逐条 HTTP 请求，Undici 会将请求及状态码写入 stderr。
    let log_http = pnpm_args.iter().any(|arg| arg == "--loglevel=http");
    let bin = crate::process::version_bin(version_dir);
    let bin_ready = match distro {
        // WSL: the file lives inside the distro; probe through wsl.exe.
        Some(d) => crate::wsl::wsl_test(d, "-s", &bin.to_string_lossy()).await,
        None => crate::process::version_bin_ready(version_dir),
    };
    if !bin_ready {
        // Shared wording (issue #49): `bin` is the Linux path for WSL targets
        // and the Windows path otherwise, i.e. exactly the path the probe used.
        return Err(crate::process::version_missing_message(
            &version_dir.to_string_lossy(),
            &bin,
        ));
    }

    // WSL instances run the CLI through wsl.exe with the distro's managed
    // node/pnpm and Linux paths (issue #19 follow-up).
    if let Some(distro) = distro {
        let node_dir = node_exe
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let pnpm_dir = pnpm_prog
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        // {0}=node_dir {1}=pnpm_dir {2}=home {3}=node {4}=bin {5}=profile
        let mut script = format!(
            "export PATH={0}:{1}:\"$PATH\"; export CI=true; DSH_HOME={2} {3} {4} plugin --profile {5}",
            crate::wsl::sh_quote(&node_dir),
            crate::wsl::sh_quote(&pnpm_dir),
            crate::wsl::sh_quote(&home_path.to_string_lossy()),
            crate::wsl::sh_quote(&node_exe.to_string_lossy()),
            crate::wsl::sh_quote(&bin.to_string_lossy()),
            crate::wsl::sh_quote(profile),
        );
        if log_http {
            script.insert_str(0, "export NODE_DEBUG=undici; ");
        }
        for a in pnpm_args {
            script.push(' ');
            script.push_str(&crate::wsl::sh_quote(a));
        }
        let mut cmd = crate::wsl::wsl_bash(distro, &script);
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        return Ok(cmd);
    }

    let mut cmd = tokio::process::Command::new(crate::process::node());
    crate::process::hide_console(&mut cmd);
    cmd.arg(&bin)
        .arg("plugin")
        .arg("--profile")
        .arg(profile)
        .args(pnpm_args)
        .env("DSH_HOME", home_path)
        // The launcher can never answer an interactive prompt: pnpm aborts
        // with ERR_PNPM_ABORTED_REMOVE_MODULES_DIR_NO_TTY when it needs to
        // purge a modules dir (store/virtual-store relink) without a TTY.
        // CI=true makes pnpm treat the run as non-interactive instead.
        .env("CI", "true");
    if log_http {
        cmd.env("NODE_DEBUG", "undici");
    }

    // Prepend the pinned pnpm's directory so the CLI's `spawnSync("pnpm")`
    // picks it up instead of whatever major is on the user's PATH.
    if let Some(pnpm_dir) = pnpm_prog.parent() {
        if !pnpm_dir.as_os_str().is_empty() {
            let existing = std::env::var_os("PATH").unwrap_or_default();
            let mut entries = vec![pnpm_dir.to_path_buf()];
            entries.extend(std::env::split_paths(&existing));
            match std::env::join_paths(entries) {
                Ok(joined) => {
                    cmd.env("PATH", joined);
                }
                Err(e) => {
                    crate::log_warn!("拼接 PATH 失败，沿用系统 PATH: {e}");
                }
            }
        }
    }

    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    Ok(cmd)
}

/// Common pnpm flags forwarded through `dsh plugin` (shared store, network
/// robustness, optional registry mirror). `--prefix` is deliberately absent:
/// the CLI already runs pnpm with cwd = the profile directory, and passing a
/// prefix would break that contract.
///
/// The fetch/network flags only exist on download commands (`add` /
/// `install`): `pnpm remove` rejects them outright ("Unknown options:
/// 'fetch-timeout', …") and would fail before touching anything.
fn forwarded_pnpm_flags(loglevel: &str, subcommand: &str, store_dir: &str) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--store-dir".to_string(),
        store_dir.to_string(),
        format!("--loglevel={loglevel}"),
    ];
    if subcommand != "remove" {
        args.extend([
            "--fetch-timeout".to_string(),
            "300000".to_string(),
            "--fetch-retries".to_string(),
            "5".to_string(),
            "--fetch-retry-maxtimeout".to_string(),
            "120000".to_string(),
            "--network-concurrency".to_string(),
            "4".to_string(),
        ]);
    }
    if let Ok(registry) = std::env::var("DSH_NPM_REGISTRY") {
        let registry = registry.trim();
        if !registry.is_empty() {
            // One argument keeps the registry URL out of DSH positional operands.
            args.push(format!("--registry={registry}"));
        }
    }
    args
}

/// Pins `auto-install-peers=false` in a profile's `.npmrc`.
///
/// A DSH profile must resolve nothing from the `@deepseek-ai` core scope —
/// core comes from the CLI's own dependency tree. With auto-install-peers on
/// (a common global pnpm setting), installing a plugin whose peers include a
/// core package drops a second copy of that core package into the profile,
/// which is the duplicated-Symbol failure the doctor check reports. Writing
/// the setting per profile makes the install independent of the user's global
/// pnpm configuration.
pub(crate) fn ensure_profile_npmrc(dir: &std::path::Path) -> Result<(), String> {
    const KEY: &str = "auto-install-peers";
    let path = dir.join(".npmrc");
    let raw = read_profile_npmrc(&path)?.unwrap_or_default();

    let mut lines: Vec<String> = raw.lines().map(|l| l.to_string()).collect();
    let mut found = false;
    let mut changed = false;
    for line in lines.iter_mut() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        if k.trim() != KEY {
            continue;
        }
        found = true;
        if v.trim() != "false" {
            *line = format!("{KEY}=false");
            changed = true;
        }
    }
    if !found {
        // Keep a short rationale in the file: it is user-visible state.
        if !lines.is_empty() && !lines.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
            lines.push(String::new());
        }
        lines.push("# DSH: core packages come from the CLI dependency tree;".to_string());
        lines.push("# a profile must never resolve its own copy.".to_string());
        lines.push(format!("{KEY}=false"));
        changed = true;
    }
    if changed {
        let mut out = lines.join("\n");
        out.push('\n');
        std::fs::write(&path, out).map_err(|e| format!("写入 .npmrc 失败: {e}"))?;
    }
    Ok(())
}

/// Make sure a profile's pnpm-workspace.yaml opts into dependency build
/// scripts on both pnpm 10 (onlyBuiltDependencies) and pnpm 11 (allowBuilds).
///
/// pnpm 11 writes `allowBuilds: <name>: set this to true or false` for every
/// dependency whose build script it ignored, then fails the install with
/// ERR_PNPM_IGNORED_BUILDS. This converts those placeholders to `true` and
/// keeps the old field around for pnpm ≤10, so a subsequent install actually
/// runs the native build scripts (node-pty, koffi, esbuild, sharp, …).
pub(crate) fn ensure_build_scripts_allowed(dir: &std::path::Path) -> Result<(), String> {
    let ws_manifest = dir.join("pnpm-workspace.yaml");
    let raw = if ws_manifest.exists() {
        std::fs::read_to_string(&ws_manifest)
            .map_err(|e| format!("读取 pnpm-workspace.yaml 失败: {e}"))?
    } else {
        String::new()
    };

    // Base document: `packages` is required for pnpm to treat the dir as a
    // workspace (needed for allowBuilds to be read from this file).
    let mut lines: Vec<String> = if raw.trim().is_empty() {
        vec!["packages:".to_string(), "  - .".to_string()]
    } else {
        raw.lines().map(|l| l.to_string()).collect()
    };

    // 1. Convert pnpm-11 placeholder values ("set this to true or false") to
    //    real booleans so the next install builds those packages.
    let mut changed = false;
    for line in lines.iter_mut() {
        if line.contains("set this to true or false") {
            *line = line.replace("set this to true or false", "true");
            changed = true;
        }
    }

    // 2. Ensure the legacy `onlyBuiltDependencies: ['*']` block exists
    //    (pnpm ≤10 reads only this field).
    let joined = lines.join("\n");
    if !joined.contains("onlyBuiltDependencies") {
        lines.push(String::new());
        lines.push("onlyBuiltDependencies:".to_string());
        lines.push("  - '*'".to_string());
        changed = true;
    }

    // 3. Ensure an `allowBuilds:` section exists so pnpm 11 has somewhere to
    //    record newly-ignored builds (it auto-appends entries on failure).
    if !lines
        .iter()
        .any(|l| l.trim_start().starts_with("allowBuilds:"))
    {
        lines.push(String::new());
        lines.push("allowBuilds:".to_string());
        changed = true;
    }

    if changed {
        let out = lines.join("\n");
        if !out.ends_with('\n') {
            lines.push(String::new());
        }
        std::fs::write(&ws_manifest, lines.join("\n"))
            .map_err(|e| format!("写入 pnpm-workspace.yaml 失败: {e}"))?;
    }
    Ok(())
}

/// Ensure pnpm is available (delegates to the same logic as version installs).
async fn ensure_pnpm_for_plugins(
    app: &AppHandle,
    state: &State<'_, AppState>,
    task_id: &str,
) -> Result<std::path::PathBuf, String> {
    crate::tasks::ensure_pnpm_pub(app, state, task_id).await
}

/// Ensure cordis.patch.yml has an insert row for the plugin (non-bundle
/// plugins need an explicit mount row).
///
/// The file is a top-level YAML array. A fresh profile ships as comments +
/// a `[]` empty-array placeholder — we must replace that placeholder with a
/// block sequence (`- insert: ...`) instead of appending to it (appending
/// would produce two YAML documents and fail to parse).
fn ensure_cordis_insert(dir: &std::path::Path, plugin_id: &str) -> Result<(), String> {
    let cordis_id = cordis_id_of(plugin_id);
    let path = dir.join("cordis.patch.yml");
    let raw = if path.exists() {
        std::fs::read_to_string(&path).map_err(|e| format!("读取 cordis.patch.yml 失败: {e}"))?
    } else {
        String::new()
    };
    // Already mounted (insert row or a config block for the id)?
    if raw.contains(&format!("id: {cordis_id}")) {
        return Ok(());
    }

    let entry = format!("- insert:\n    - id: {cordis_id}\n      name: '{plugin_id}'\n");

    // Strip comment lines and blank lines to find the actual document body.
    let body: String = raw
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .collect::<Vec<_>>()
        .join("\n");
    let body_trimmed = body.trim();

    let out = if body_trimmed.is_empty() || body_trimmed == "[]" {
        // Empty document / empty-array placeholder: keep the comment header
        // and replace the `[]` with the new entry.
        let header: String = raw
            .lines()
            .take_while(|l| {
                let t = l.trim();
                t.is_empty() || t.starts_with('#')
            })
            .collect::<Vec<_>>()
            .join("\n");
        if header.trim().is_empty() {
            entry
        } else {
            format!("{}\n{}", header.trim_end(), entry)
        }
    } else {
        // Real entries exist: append a block entry.
        format!("{}\n{}", raw.trim_end(), entry)
    };

    std::fs::write(&path, out).map_err(|e| format!("写入 cordis.patch.yml 失败: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_plugin_names_read_meta_title_and_skip_invalid_locales() {
        let root = std::env::temp_dir().join(new_id("dshl-plugin-locale"));
        let locale = root.join("locale");
        std::fs::create_dir_all(&locale).unwrap();
        std::fs::write(
            locale.join("zh.json"),
            "\u{feff}{\"meta\":{\"title\":\" Git 面板 \"}}",
        )
        .unwrap();
        std::fs::write(
            locale.join("en.json"),
            r#"{"meta":{"title":"Git sidebar"}}"#,
        )
        .unwrap();
        let names = installed_plugin_names(&root);
        std::fs::write(locale.join("en.json"), "invalid JSON").unwrap();
        let partial = installed_plugin_names(&root);
        let missing = installed_plugin_names(&root.join("missing"));
        std::fs::remove_file(locale.join("zh.json")).unwrap();
        std::fs::remove_file(locale.join("en.json")).unwrap();
        std::fs::remove_dir(&locale).unwrap();
        std::fs::remove_dir(&root).unwrap();
        assert_eq!(names.get("zh").map(String::as_str), Some("Git 面板"));
        assert_eq!(names.get("en").map(String::as_str), Some("Git sidebar"));
        assert_eq!(partial.len(), 1);
        assert!(missing.is_empty());
    }

    async fn catalog_server(
        body: Vec<u8>,
        chunked: bool,
        delay: std::time::Duration,
    ) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/catalog.json", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            let received = stream.read(&mut request).await.unwrap();
            assert!(received > 0);
            tokio::time::sleep(delay).await;
            let headers = if chunked {
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                    .to_string()
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
            };
            stream.write_all(headers.as_bytes()).await.unwrap();
            if chunked {
                for chunk in body.chunks(body.len().div_ceil(2)) {
                    stream
                        .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                        .await
                        .unwrap();
                    stream.write_all(chunk).await.unwrap();
                    stream.write_all(b"\r\n").await.unwrap();
                }
                stream.write_all(b"0\r\n\r\n").await.unwrap();
            } else {
                stream.write_all(&body).await.unwrap();
            }
        });
        (url, task)
    }

    #[tokio::test]
    async fn awesome_catalog_larger_than_eight_mib_is_loaded() {
        let body = serde_json::to_vec(&serde_json::json!({
            "plugins": [{
                "name": "foo",
                "install": "dsh plugin --profile web add @foo/bar",
                "description": { "en": "x".repeat(9 * 1024 * 1024) }
            }]
        }))
        .unwrap();
        let (url, server) = catalog_server(body, false, std::time::Duration::ZERO).await;
        let mut source = src("awesome", SourceKind::Awesome, Confidence::Curated, 0);
        source.url = url;
        let plugins = fetch_catalog(&source).await.unwrap();
        assert!(plugins.iter().any(|plugin| plugin.id == "@foo/bar"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn json_response_size_is_checked_for_known_and_chunked_bodies() {
        let body = br#"{"example":"foo"}"#.to_vec();
        for chunked in [false, true] {
            let (url, server) =
                catalog_server(body.clone(), chunked, std::time::Duration::ZERO).await;
            assert_eq!(
                fetch_json(&url, body.len()).await.unwrap()["example"],
                "foo"
            );
            server.await.unwrap();
            let (url, server) =
                catalog_server(body.clone(), chunked, std::time::Duration::ZERO).await;
            let cap = body.len() - 1;
            let error = fetch_json(&url, cap).await.unwrap_err();
            assert!(error.contains(&url));
            assert!(error.contains(&format!("上限 {cap} 字节")));
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn market_refresh_keeps_successful_sources_and_reports_cached_failures() {
        let dir = std::env::temp_dir().join(format!("dsh-market-{}", uuid::Uuid::new_v4()));
        let (good_url, good_server) = catalog_server(
            serde_json::to_vec(&vec![entry("foo", "可用插件")]).unwrap(),
            false,
            std::time::Duration::ZERO,
        )
        .await;
        let (bad_url, bad_server) =
            catalog_server(b"invalid-json".to_vec(), false, std::time::Duration::ZERO).await;
        let mut good = src("good", SourceKind::Primary, Confidence::Official, 0);
        good.url = good_url;
        let mut bad = src("bad", SourceKind::Primary, Confidence::Unverified, 1);
        bad.url = bad_url;
        write_source_cache(
            &dir,
            &bad.id,
            &[entry("bar", "缓存插件"), entry("@deepseek-ai/dsh", "核心")],
        );
        let before = std::fs::read(cache_file(&dir, &bad.id)).unwrap();
        let result = fetch_market_impl(
            vec![good, bad.clone()],
            Some(dir.clone()),
            None,
            MARKET_FETCH_BUDGET,
        )
        .await;
        assert_eq!(result.plugins.len(), 2);
        assert!(result.plugins.iter().any(|plugin| plugin.id == "foo"));
        assert!(result.plugins.iter().any(|plugin| plugin.id == "bar"));
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.warnings[0].source_id, "bad");
        assert!(result.warnings[0].cached);
        assert!(result.warnings[0].error.contains("解析 JSON"));
        assert_eq!(std::fs::read(cache_file(&dir, &bad.id)).unwrap(), before);
        assert!(read_source_cache(&dir, "good")
            .unwrap()
            .plugins
            .iter()
            .any(|plugin| plugin.id == "foo"));
        good_server.await.unwrap();
        bad_server.await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn market_deadline_reports_sources_with_and_without_cache() {
        for cached in [false, true] {
            let dir = std::env::temp_dir().join(format!("dsh-market-{}", uuid::Uuid::new_v4()));
            let (url, server) =
                catalog_server(b"[]".to_vec(), false, std::time::Duration::from_secs(10)).await;
            let mut source = src("slow", SourceKind::Primary, Confidence::Unverified, 0);
            source.url = url;
            if cached {
                write_source_cache(
                    &dir,
                    &source.id,
                    &[entry("foo", "缓存插件"), entry("@deepseek-ai/dsh", "核心")],
                );
            }
            let result = fetch_market_impl(
                vec![source],
                Some(dir.clone()),
                None,
                std::time::Duration::from_millis(100),
            )
            .await;
            assert_eq!(
                result.plugins.iter().any(|plugin| plugin.id == "foo"),
                cached
            );
            assert!(result
                .plugins
                .iter()
                .all(|plugin| !is_core_package(&plugin.id)));
            assert_eq!(result.warnings.len(), 1);
            assert_eq!(result.warnings[0].source_id, "slow");
            assert_eq!(result.warnings[0].cached, cached);
            assert!(result.warnings[0].error.contains("超时"));
            server.abort();
            assert!(server.await.unwrap_err().is_cancelled());
            if cached {
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[tokio::test]
    #[ignore = "需要访问真实 Awesome 插件目录"]
    async fn live_awesome_catalog_includes_reported_plugin() {
        let source = default_plugin_sources()
            .into_iter()
            .find(|source| source.kind == SourceKind::Awesome)
            .unwrap();
        let plugins = fetch_catalog(&source).await.unwrap();
        assert!(plugins.iter().any(|plugin| plugin.id == "@aiwayds/dsh-dcp"));
        println!(
            "Awesome 目录解析成功，共 {} 个插件，已找到 @aiwayds/dsh-dcp",
            plugins.len()
        );
    }

    #[test]
    fn private_registry_credentials_match_the_exact_repository() {
        let registry = "https://example.com:444/team/";
        let npmrc = "\u{feff}//example.com:444/team/:_authToken=example\r\n//example.com:444/team/:_auth=Zm9vOmJhcg==";
        let header = private_registry_auth(registry, npmrc).unwrap().unwrap();
        assert_eq!(header.to_str().unwrap(), "Bearer example");
        assert!(header.is_sensitive());
        for other in [
            "https://example.com/team/",
            "https://example.com:444/Team/",
            "https://example.com:444/team/child/",
            "https://other.example:444/team/",
        ] {
            assert!(private_registry_auth(other, npmrc).unwrap().is_none());
        }
        let basic = format!("{npmrc}\n//example.com:444/team/:_authToken=");
        let header = private_registry_auth(registry, &basic).unwrap().unwrap();
        assert_eq!(header.to_str().unwrap(), "Basic Zm9vOmJhcg==");
        assert!(
            private_registry_auth(registry, "//example.com:444/team/:_authToken=${NPM_TOKEN}")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn scoped_registry_preserves_npmrc_and_rejects_conflicts() {
        let route = ScopedRegistry {
            key: "@team:registry".into(),
            url: "https://npm.example/repository/group/".into(),
            may_configure: true,
        };
        let original =
            "registry=https://public.example/\r\n# preserve\r\n//npm.example/:_authToken=fake";
        let edit = scoped_npmrc_edit(original, &route).unwrap().unwrap();
        assert_eq!(
            edit,
            format!("{original}\r\n@team:registry={}\r\n", route.url)
        );
        assert_eq!(scoped_npmrc_edit(&edit, &route).unwrap(), None);
        assert!(scoped_npmrc_edit("@team:registry=https://other.example/", &route).is_err());
        assert!(
            scoped_npmrc_edit("@team:registry=https://user:secret@npm.example/", &route).is_err()
        );
        assert!(
            crate::market_index::scoped_registry_url("https://npm.example/\nregistry=x").is_err()
        );
        assert!(crate::market_index::scoped_registry_url("http://npm.example/").is_err());
    }

    #[test]
    fn scoped_registry_rollback_preserves_existing_config_and_concurrent_changes() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(new_id("dshl-scope"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".npmrc");
        let original = "# original setting\n";
        let appended = format!("{original}@team:registry=https://private.example/\n");
        std::fs::write(&path, original).unwrap();
        let file = append_profile_scope(&path, Some(original), &appended).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), appended);
        rollback_profile_scope(file, original, &appended).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        let file = append_profile_scope(&path, Some(original), &appended).unwrap();
        let mut user_edit = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(user_edit, "# subsequent edit").unwrap();
        drop(user_edit);
        rollback_profile_scope(file, original, &appended).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{appended}# subsequent edit\n")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn scoped_registry_refuses_different_effective_pnpm_origin_before_mutation() {
        let home = std::env::temp_dir().join(new_id("dshl-scope"));
        let dir = profile_dir(&home, "web");
        std::fs::create_dir_all(&dir).unwrap();
        let pnpm = if cfg!(windows) {
            let path = home.join("fixture-pnpm.cmd");
            std::fs::write(&path, "@echo off\r\necho https://other.example/\r\n").unwrap();
            path
        } else {
            #[cfg(unix)]
            use std::os::unix::fs::PermissionsExt;
            let path = home.join("fixture-pnpm");
            std::fs::write(
                &path,
                "#!/bin/sh\nprintf '%s\\n' 'https://other.example/'\n",
            )
            .unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let target = PluginCliTarget {
            version_dir: &home,
            home_path: &home,
            profile: "web",
            wsl: None,
        };
        let route = ScopedRegistry {
            key: "@team:registry".into(),
            url: "https://private.example/".into(),
            may_configure: true,
        };
        let error = ensure_scoped_registry(&target, &dir, &home, &pnpm, &route)
            .await
            .unwrap_err();
        assert!(error.contains("冲突"));
        assert!(!error.contains("other.example"));
        assert!(!dir.join(".npmrc").exists());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn private_update_does_not_guess_across_workspace_conflicts() {
        let npmrc = "@team:registry=https://npm.example/repository/group";
        let good = "registries: { '@team': 'https://npm.example/repository/group/' }";
        let other = "registries: { '@team': 'https://other.example/' }";
        assert_eq!(
            profile_update_scope("@team/package", npmrc, good),
            Some(Some("https://npm.example/repository/group/".into()))
        );
        assert_eq!(
            profile_update_scope("@team/package", npmrc, other),
            Some(None)
        );
        assert_eq!(
            profile_update_scope("@unrelated/package", npmrc, other),
            None
        );
    }

    #[test]
    fn index_installation_follows_the_winning_source() {
        let mut lower = entry("foo", "Foo");
        lower.confidence = Confidence::Unverified;
        lower.catalog = Some(
            serde_json::from_value(serde_json::json!({
                "name": "foo", "versions": [{"version": "1.0.0", "publishTimestamp": 100,
                    "source": {"type": "npm", "registry": "https://example.com/"}}]
            }))
            .unwrap(),
        );
        let mut higher = entry("foo", "Foo official");
        higher.confidence = Confidence::Official;
        merge_into(&mut lower, higher);
        assert!(lower.catalog.is_none());
        assert_eq!(name_of(&lower), "Foo official");
    }

    #[test]
    fn cordis_id_of_strips_scope_and_org() {
        assert_eq!(cordis_id_of("@dsh-plugin/dsh-auxiliary"), "dsh-auxiliary");
        assert_eq!(cordis_id_of("@dsh-external/dsh-sidechain"), "dsh-sidechain");
        assert_eq!(cordis_id_of("dsh-better-sidebar"), "dsh-better-sidebar");
        assert_eq!(cordis_id_of("@canglongcl/dsh-web-review"), "dsh-web-review");
    }

    #[test]
    fn insert_entry_ids_reads_declared_ids_not_package_names() {
        // Issue #62 fixtures: the declared entry id often differs from the
        // package name, and one package may declare several entries.
        let cost_meter = "- insert:\n    - id: cost-meter\n      name: 'dsh-cost-meter'\n";
        assert_eq!(insert_entry_ids(cost_meter), vec!["cost-meter"]);

        let approve = "- insert:\n    - id: approve-for-me\n      name: '@dsh-plugin/dsh-approve-for-me'\n\n- insert:\n    - id: permission\n      name: '@deepseek-ai/dsh-permission-presets'\n";
        assert_eq!(
            insert_entry_ids(approve),
            vec!["approve-for-me", "permission"]
        );

        // Quoted ids, conditional `!!js` rows, and duplicate declarations.
        let quoted = "- insert:\n    - id: 'ui-skill-explorer'\n      name: '@linxin666/dsh-client-ui-skill-explorer'\n- insert:\n    - id: better-sidebar\n      name: 'dsh-better-sidebar'\n      disabled: !!js \"[...ctx.loader.entries()].some((e) => false)\"\n- insert:\n    - id: better-sidebar\n";
        assert_eq!(
            insert_entry_ids(quoted),
            vec!["ui-skill-explorer", "better-sidebar"]
        );
        // A patch with no insert block declares nothing.
        assert!(insert_entry_ids("- id: something\n  disabled: true\n").is_empty());
    }

    #[test]
    fn package_entry_ids_prefers_bundle_patch_then_falls_back() {
        let root = std::env::temp_dir().join(format!(
            "dshl-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let pkg_dir = root.join("node_modules").join("dsh-cost-meter");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        std::fs::write(
            pkg_dir.join("cordis.patch.yml"),
            "- insert:\n    - id: cost-meter\n      name: 'dsh-cost-meter'\n",
        )
        .unwrap();
        assert_eq!(
            package_entry_ids(&root, "dsh-cost-meter"),
            vec!["cost-meter"]
        );
        // No patch on disk → the legacy unscoped-name fallback.
        assert_eq!(package_entry_ids(&root, "dshmarket"), vec!["dshmarket"]);
        // A patch without declarations falls back too.
        std::fs::write(pkg_dir.join("cordis.patch.yml"), "# empty\n[]\n").unwrap();
        assert_eq!(
            package_entry_ids(&root, "dsh-cost-meter"),
            vec!["dsh-cost-meter"]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn set_disabled_row_hits_every_declared_entry_id() {
        // The #62 toggle flow: resolve ids from the bundle patch, then gate
        // each — multi-entry packages must be disabled as a whole.
        let mut raw = String::new();
        for id in ["approve-for-me", "permission"] {
            raw = set_disabled_row(&raw, id, false);
        }
        assert!(raw.contains("- id: approve-for-me\n  disabled: true"));
        assert!(raw.contains("- id: permission\n  disabled: true"));
        for id in ["approve-for-me", "permission"] {
            raw = set_disabled_row(&raw, id, true);
        }
        assert!(!raw.contains("approve-for-me"), "gates removed: {raw}");
        assert!(!raw.contains("permission"), "gates removed: {raw}");
    }

    #[test]
    fn semver_newer_compares_and_tolerates_v_prefix() {
        assert!(semver_newer("1.2.0", "1.0.0"));
        assert!(semver_newer("v1.2.0", "1.0.0"));
        assert!(semver_newer("1.2.0", "v1.0.0"));
        assert!(!semver_newer("1.0.0", "1.0.0"));
        assert!(!semver_newer("1.0.0", "1.2.0"));
        assert!(semver_newer("1.0.0", "1.0.0-beta.1"));
        // Unparseable input (commit shas, tags) never reports an update.
        assert!(!semver_newer("abc1234", "1.0.0"));
        assert!(!semver_newer("1.2.0", "release-x"));
    }

    #[test]
    fn spec_to_version_strips_range_prefixes() {
        assert_eq!(spec_to_version("^1.0.0"), Some("1.0.0".to_string()));
        assert_eq!(spec_to_version("~1.0.0"), Some("1.0.0".to_string()));
        assert_eq!(spec_to_version(">=1.0.0"), Some("1.0.0".to_string()));
        assert_eq!(spec_to_version("1.0.0"), Some("1.0.0".to_string()));
        assert_eq!(spec_to_version("*"), None);
        assert_eq!(spec_to_version("latest"), None);
        assert_eq!(spec_to_version("  "), None);
    }

    #[test]
    fn dependency_specs_split_into_npm_git_and_skipped_kinds() {
        assert_eq!(dep_kind("^1.2.3"), DepKind::Npm);
        assert_eq!(dep_kind("1.2.3"), DepKind::Npm);
        assert_eq!(dep_kind("github:o/r#v1.0.0"), DepKind::Git);
        assert_eq!(
            dep_kind("git+https://example.com/o/r.git#abc"),
            DepKind::Git
        );
        // Tarballs and local paths have no upstream version to compare.
        for spec in [
            "file:../foo",
            "link:../foo",
            "tgz:https://example.com/x.tgz",
            "workspace:*",
        ] {
            assert_eq!(dep_kind(spec), DepKind::Other, "spec: {spec}");
        }
    }

    fn source_version(id: &str, version: &str) -> SourceVersion {
        SourceVersion {
            version: version.to_string(),
            source: crate::market_index::InstallSource::Npm { registry: None },
            source_id: Some(id.to_string()),
        }
    }

    #[test]
    fn newest_version_follows_the_update_channel() {
        let versions = [
            source_version("dsh-plugins", "1.0.0"),
            source_version("dsh-plugins", "1.1.0-rc.2"),
            source_version("dsh-plugins", "1.0.9"),
        ];
        // Release ignores pre-releases even when they sort higher.
        assert_eq!(
            newest_version(&versions, UpdateChannel::Release)
                .unwrap()
                .version,
            "1.0.9"
        );
        assert_eq!(
            newest_version(&versions, UpdateChannel::Beta)
                .unwrap()
                .version,
            "1.1.0-rc.2"
        );
        // Only pre-releases published: Release has nothing to offer.
        let only_pre = [source_version("dsh-plugins", "2.0.0-rc.1")];
        assert!(newest_version(&only_pre, UpdateChannel::Release).is_none());
        assert!(newest_version(&[], UpdateChannel::Beta).is_none());
    }

    #[test]
    fn private_registry_can_advance_a_stale_index_and_keeps_the_install_origin() {
        let registry = profile_update_scope(
            "@team/example",
            "",
            "registries:\n  '@team': https://npm.example.com/repository/npm/",
        )
        .unwrap()
        .unwrap();
        let source = crate::market_index::InstallSource::Npm {
            registry: Some(registry.clone()),
        };
        let catalog = SourceVersion {
            version: "0.1.1".into(),
            source: source.clone(),
            source_id: Some("team".into()),
        };
        let mut candidates = vec![catalog];
        for (latest, expected, catalog_id) in [
            ("0.1.0", "0.1.1", Some("team")),
            ("0.1.1", "0.1.1", Some("team")),
            ("0.2.0", "0.2.0", None),
        ] {
            let metadata = serde_json::json!({ "dist-tags": { "latest": latest } });
            candidates.truncate(1);
            candidates.extend(SourceVersion::from_registry(
                registry.clone(),
                &metadata,
                UpdateChannel::Release,
            ));
            let picked = newest_version(&candidates, UpdateChannel::Release).unwrap();
            assert_eq!(picked.version, expected);
            assert_eq!(picked.source, source);
            assert_eq!(picked.source_id.as_deref(), catalog_id);
        }
    }

    #[test]
    fn declared_registry_advances_an_index_without_profile_route() {
        // profile 未配置该 scope 时，索引登记源仍要参与比较；索引落后时由它推进版本。
        let registry = "https://npm.example.com/repository/npm/".to_owned();
        let source = crate::market_index::InstallSource::Npm {
            registry: Some(registry.clone()),
        };
        let catalog = SourceVersion {
            version: "0.1.5".into(),
            source: source.clone(),
            source_id: Some("team".into()),
        };
        let versions = std::slice::from_ref(&catalog);
        assert_eq!(
            declared_update_registries(versions, None),
            std::slice::from_ref(&registry),
            "索引登记的源应当在无 profile 路由时被查询"
        );

        for (latest, expected, keeps_catalog) in
            [("0.1.5", "0.1.5", true), ("0.1.6", "0.1.6", false)]
        {
            let mut candidates = versions.to_vec();
            let metadata = serde_json::json!({ "dist-tags": { "latest": latest } });
            candidates.extend(SourceVersion::from_registry(
                registry.clone(),
                &metadata,
                UpdateChannel::Release,
            ));
            let picked = newest_version(&candidates, UpdateChannel::Release).unwrap();
            assert_eq!(picked.version, expected);
            assert_eq!(picked.source, source);
            assert_eq!(
                picked.source_id.as_deref(),
                keeps_catalog.then_some("team"),
                "同版本保留索引归因，新版本由登记源提供"
            );
        }
    }

    #[test]
    fn equal_versions_keep_the_first_source() {
        // 来源按优先级排序后传入：同一版本必须归因到更靠前的来源。
        let versions = [
            source_version("official", "1.0.0"),
            source_version("mirror", "1.0.0"),
        ];
        assert_eq!(
            newest_version(&versions, UpdateChannel::Release)
                .unwrap()
                .source_id
                .as_deref(),
            Some("official")
        );
    }

    #[test]
    fn builtin_version_index_keeps_public_evidence_and_channel_selection() {
        let id = "@dsh-plugin/dsh-loader";
        let builtin = crate::config::default_plugin_sources().remove(0);
        let companion = companion_version_index(&builtin).unwrap();
        let custom = PluginSourceConfig {
            url: "https://example.com/plugins.json".into(),
            ..builtin.clone()
        };
        assert!(companion_version_index(&custom).is_none());
        let descriptor = entry(id, "插件加载器");
        let mut index = UpdateIndex::default();
        index.add(&custom, vec![descriptor.clone()]);
        assert!(!index.public_names.contains(id));
        index.add(&builtin, vec![descriptor]);
        assert!(index.public_names.contains(id));
        assert!(!index.versions.contains_key(id));
        let plugins = crate::market_index::parse_index(serde_json::json!({
            "format": 1, "title": "公开目录", "plugins": [{"name": id, "title": "插件加载器", "versions": [
                {"version": "2.0.0-dev.45328381034", "publishTimestamp": 200, "source": {"type": "npm"}},
                {"version": "1.3.5", "publishTimestamp": 100, "source": {"type": "npm"}}
            ]}]
        }), &companion.url).unwrap();
        index.add(&companion, plugins);
        let candidates = &index.versions[id];
        let current = "2.0.0-dev.45160670240";
        let stable = newest_version(candidates, UpdateChannel::Release).unwrap();
        let beta = newest_version(candidates, UpdateChannel::Beta).unwrap();
        assert!(!semver_newer(&stable.version, current));
        assert!(semver_newer(&beta.version, current));
        assert_eq!(
            beta.source,
            crate::market_index::InstallSource::Npm { registry: None }
        );
        assert_eq!(beta.source_id.as_deref(), Some(builtin.id.as_str()));
    }

    #[test]
    fn public_fallback_does_not_disclose_unknown_or_private_scoped_packages() {
        let id = "@dsh-plugin/dsh-loader";
        let public = Some("https://registry.npmjs.org/".to_owned());
        let private = Some("https://npm.example.com/".to_owned());
        assert!(allow_public_npm_update(id, DepKind::Npm, None, false, true));
        assert!(allow_public_npm_update(
            id,
            DepKind::Npm,
            Some(&public),
            false,
            false
        ));
        assert!(!allow_public_npm_update(
            id,
            DepKind::Npm,
            None,
            false,
            false
        ));
        assert!(!allow_public_npm_update(
            id,
            DepKind::Npm,
            Some(&private),
            false,
            true
        ));
        assert!(!allow_public_npm_update(
            id,
            DepKind::Npm,
            Some(&None),
            false,
            true
        ));
        assert!(!allow_public_npm_update(
            id,
            DepKind::Npm,
            Some(&public),
            true,
            true
        ));
        assert!(!allow_public_npm_update(
            id,
            DepKind::Git,
            None,
            false,
            true
        ));
        assert!(allow_public_npm_update(
            "dsh-plugin",
            DepKind::Npm,
            None,
            false,
            false
        ));
    }

    #[test]
    fn declared_registries_cover_only_plugins_own_non_public_sources() {
        let private = "https://npm.example.com/repository/npm/";
        let mirror = "https://mirror.example.com/npm/";
        let npm = |registry: Option<&str>, id: &str| SourceVersion {
            version: "1.0.0".into(),
            source: crate::market_index::InstallSource::Npm {
                registry: registry.map(str::to_owned),
            },
            source_id: Some(id.to_owned()),
        };
        let git = SourceVersion {
            version: "1.0.0".into(),
            source: crate::market_index::InstallSource::Git {
                url: "https://github.com/foo/bar".into(),
                commit: "a".repeat(40),
                path: None,
            },
            source_id: Some("dsh-plugins".into()),
        };

        // 登记的非公开源按规范化结果返回，末尾斜杠保留。
        assert_eq!(
            declared_update_registries(&[npm(Some(private), "team")], None),
            [private],
            "登记的私有源应当进入查询列表"
        );

        // 重复地址只返回一次，顺序按首次出现排列。
        let duplicated = [
            npm(Some(private), "team"),
            npm(Some(mirror), "mirror"),
            npm(Some(private), "team"),
        ];
        assert_eq!(
            declared_update_registries(&duplicated, None),
            [private, mirror],
            "重复源应当去重且保留首次出现的顺序"
        );

        // 公开 npm 源、未登记 registry 与 Git 来源都不产生查询目标。
        let skipped = [
            npm(Some("https://registry.npmjs.org"), "public"),
            npm(None, "default"),
            git,
        ];
        assert!(
            declared_update_registries(&skipped, None).is_empty(),
            "公开源、未登记源与 Git 来源都应当跳过"
        );

        // 非法登记地址（非 HTTPS、含凭据）跳过而不是 panic。
        let invalid = [
            npm(Some("http://npm.example.com"), "insecure"),
            npm(Some("https://user:pass@example.com"), "credential"),
            npm(Some(private), "team"),
        ];
        assert_eq!(
            declared_update_registries(&invalid, None),
            [private],
            "非法登记源应当跳过，不影响其余合法源"
        );

        // profile 已路由到同一源时不再重复查询该地址。
        let covered = Some(private.to_owned());
        assert!(
            declared_update_registries(&[npm(Some(private), "team")], Some(&covered)).is_empty(),
            "已被 profile 路由覆盖的源不应当重复查询"
        );

        // 歧义 scope 只阻止公开 npm 兜底，登记源仍然要查。
        assert_eq!(
            declared_update_registries(&[npm(Some(private), "team")], Some(&None)),
            [private],
            "歧义 scope 不应当妨碍查询插件登记的源"
        );

        // 超过上限时按顺序截断，只保留前三个不同的登记源。
        let many = [
            npm(Some("https://a.example.com/"), "a"),
            npm(Some("https://b.example.com/"), "b"),
            npm(Some("https://c.example.com/"), "c"),
            npm(Some("https://d.example.com/"), "d"),
        ];
        assert_eq!(
            declared_update_registries(&many, None),
            [
                "https://a.example.com/",
                "https://b.example.com/",
                "https://c.example.com/",
            ],
            "登记源数量应当截断到上限"
        );
    }

    #[tokio::test]
    #[ignore = "需要访问公开插件索引和 npm"]
    async fn live_loader_beta_update_is_discoverable() {
        let id = "@dsh-plugin/dsh-loader";
        let builtin = crate::config::default_plugin_sources().remove(0);
        let index = source_versions(vec![builtin], UPDATE_SOURCE_BUDGET).await;
        let candidate = newest_version(
            index.versions.get(id).expect("索引没有加载器版本"),
            UpdateChannel::Beta,
        )
        .unwrap();
        let npm = npm_channel_version(id, UpdateChannel::Beta).await.unwrap();
        assert!(index.public_names.contains(id));
        assert!(semver_newer(&candidate.version, "2.0.0-dev.45160670240"));
        assert!(semver_newer(&npm, "2.0.0-dev.45160670240"));
        println!("loader beta: index={}, npm={npm}", candidate.version);
    }

    #[test]
    fn update_candidates_keep_the_index_install_source() {
        let source = crate::market_index::InstallSource::Git {
            url: "https://github.com/foo/bar".into(),
            commit: "a".repeat(40),
            path: None,
        };
        let versions = [SourceVersion {
            version: "1.2.0".into(),
            source: source.clone(),
            source_id: Some("dsh-plugins".into()),
        }];
        let picked = newest_version(&versions, UpdateChannel::Release).unwrap();
        assert_eq!(picked.source_id.as_deref(), Some("dsh-plugins"));
        assert_eq!(picked.source, source);
    }

    #[test]
    fn update_channel_parses_and_maps_to_install_channels() {
        assert_eq!(
            UpdateChannel::parse("Release"),
            Some(UpdateChannel::Release)
        );
        assert_eq!(UpdateChannel::parse(" beta "), Some(UpdateChannel::Beta));
        assert_eq!(UpdateChannel::parse("dev"), None);
        assert_eq!(
            UpdateChannel::Release.plugin_channel(),
            PluginChannel::Stable
        );
        assert_eq!(UpdateChannel::Beta.plugin_channel(), PluginChannel::Beta);
    }

    fn tag(version: &str, published_at: Option<&str>) -> DistTagVersion {
        DistTagVersion {
            version: version.to_string(),
            published_at: published_at.map(|text| {
                chrono::DateTime::parse_from_rfc3339(text)
                    .unwrap()
                    .with_timezone(&chrono::Utc)
            }),
        }
    }

    #[test]
    fn beta_preference_keeps_the_later_published_tag() {
        let newer_stable = later_dist_tag(
            Some(tag("2.0.0", Some("2026-06-01T00:00:00Z"))),
            Some(tag("2.1.0-rc.1", Some("2026-05-01T00:00:00Z"))),
        );
        assert_eq!(newer_stable.unwrap().version, "2.0.0");

        let newer_next = later_dist_tag(
            Some(tag("2.0.0", Some("2026-05-01T00:00:00Z"))),
            Some(tag("2.1.0-rc.1", Some("2026-06-01T00:00:00Z"))),
        );
        assert_eq!(newer_next.unwrap().version, "2.1.0-rc.1");

        // 同一时刻或缺少发布时间时保留 Beta 优先 next 的行为。
        let same_moment = later_dist_tag(
            Some(tag("2.0.0", Some("2026-06-01T00:00:00Z"))),
            Some(tag("2.1.0-rc.1", Some("2026-06-01T00:00:00Z"))),
        );
        assert_eq!(same_moment.unwrap().version, "2.1.0-rc.1");
        assert_eq!(
            later_dist_tag(Some(tag("2.0.0", None)), Some(tag("2.1.0-rc.1", None)))
                .unwrap()
                .version,
            "2.1.0-rc.1"
        );
        // 只有一个标签时直接使用它。
        assert_eq!(
            later_dist_tag(Some(tag("2.0.0", None)), None)
                .unwrap()
                .version,
            "2.0.0"
        );
        assert_eq!(
            later_dist_tag(None, Some(tag("2.1.0-rc.1", None)))
                .unwrap()
                .version,
            "2.1.0-rc.1"
        );
        assert!(later_dist_tag(None, None).is_none());
    }

    #[test]
    fn dist_tags_carry_their_publish_time() {
        let doc = serde_json::json!({
            "dist-tags": { "latest": "2.0.0", "next": "2.1.0-rc.1" },
            "time": {
                "2.0.0": "2026-06-01T00:00:00.000Z",
                "2.1.0-rc.1": "2026-05-01T12:00:00.000Z",
                "created": "2025-01-01T00:00:00.000Z"
            }
        });
        let latest = dist_tag(&doc, "latest").unwrap();
        assert_eq!(latest.version, "2.0.0");
        assert_eq!(
            latest.published_at.unwrap().to_rfc3339(),
            "2026-06-01T00:00:00+00:00"
        );
        let next = dist_tag(&doc, "next").unwrap();
        assert!(next.published_at.unwrap() < latest.published_at.unwrap());
        // 缺少标签或缺少发布时间都不应伪造取值。
        assert!(dist_tag(&doc, "beta").is_none());
        let untimed = serde_json::json!({ "dist-tags": { "latest": "1.0.0" } });
        assert!(dist_tag(&untimed, "latest").unwrap().published_at.is_none());
    }

    #[test]
    fn private_channel_version_prefers_applicable_tags() {
        let mut doc = serde_json::json!({
            "dist-tags": { "latest": "1.2.0", "next": "1.3.0-alpha.1" },
            "time": {
                "1.2.0": "2026-06-02T00:00:00Z",
                "1.3.0-alpha.1": "2026-06-01T00:00:00Z"
            },
            "versions": { "1.2.0": {}, "1.3.0-alpha.1": {}, "2.0.0": {} }
        });
        assert_eq!(
            private_channel_version(&doc, UpdateChannel::Release).as_deref(),
            Some("1.2.0")
        );
        assert_eq!(
            private_channel_version(&doc, UpdateChannel::Beta).as_deref(),
            Some("1.2.0")
        );
        doc["time"]["1.3.0-alpha.1"] = serde_json::json!("2026-06-03T00:00:00Z");
        assert_eq!(
            private_channel_version(&doc, UpdateChannel::Beta).as_deref(),
            Some("1.3.0-alpha.1")
        );
        doc["dist-tags"]["next"] = serde_json::json!("invalid");
        assert_eq!(
            private_channel_version(&doc, UpdateChannel::Beta).as_deref(),
            Some("1.2.0")
        );
    }

    #[test]
    fn private_channel_version_uses_semver_when_tags_are_missing_or_ineligible() {
        let mut doc = serde_json::json!({
            "versions": {
                "1.9.0": {}, "1.10.0": {}, "2.0.0-alpha.11": {}, "2.0.0-alpha.2": {}, "bad": {}
            }
        });
        assert_eq!(
            private_channel_version(&doc, UpdateChannel::Beta).as_deref(),
            Some("2.0.0-alpha.11")
        );
        doc["dist-tags"] = serde_json::json!({ "latest": "2.0.0-alpha.2" });
        assert_eq!(
            private_channel_version(&doc, UpdateChannel::Release).as_deref(),
            Some("1.10.0")
        );
        let prerelease = serde_json::json!({ "versions": { "1.0.0-alpha.1": {} } });
        assert_eq!(
            private_channel_version(&prerelease, UpdateChannel::Release),
            None
        );
    }

    #[test]
    fn parse_awesome_install_npm_and_github() {
        // npm, bare scoped package.
        assert_eq!(
            parse_awesome_install("dsh plugin --profile web add @furongjun1999/dsh-memory"),
            Some("@furongjun1999/dsh-memory".to_string())
        );
        // npm, unscoped with a version suffix (kept verbatim).
        assert_eq!(
            parse_awesome_install("dsh plugin --profile web add lodash@4.17.21"),
            Some("lodash@4.17.21".to_string())
        );
        // github: spec normalised to owner/repo.
        assert_eq!(
            parse_awesome_install("dsh plugin --profile web add github:0imzero/dsh-workspace-menu"),
            Some("github:0imzero/dsh-workspace-menu".to_string())
        );
        // github: with trailing .git / slash stripped.
        assert_eq!(
            parse_awesome_install("dsh plugin --profile web add github:o/r.git"),
            Some("github:o/r".to_string())
        );
        // A different profile name is fine; only the add target matters.
        assert_eq!(
            parse_awesome_install("dsh plugin --profile tui add @scope/x"),
            Some("@scope/x".to_string())
        );
        // Monorepo subdir: `#path:/…` normalised (leading slash stripped).
        assert_eq!(
            parse_awesome_install(
                "dsh plugin --profile web add github:ayahunter/dsh-trail#path:/packages/bundle"
            ),
            Some("github:ayahunter/dsh-trail#path:packages/bundle".to_string())
        );
        // Subdir without the leading slash is kept as-is.
        assert_eq!(
            parse_awesome_install(
                "dsh plugin --profile web add github:DamonKoy/dsh-web-ui#path:packages/dsh-ssh"
            ),
            Some("github:DamonKoy/dsh-web-ui#path:packages/dsh-ssh".to_string())
        );
    }

    #[test]
    fn parse_github_id_splits_repo_and_subpath() {
        assert_eq!(
            parse_github_id("github:2768651338/dsh-effort-slider"),
            Some(("2768651338/dsh-effort-slider".to_string(), None))
        );
        assert_eq!(
            parse_github_id("github:DamonKoy/dsh-web-ui#path:packages/dsh-task-board"),
            Some((
                "DamonKoy/dsh-web-ui".to_string(),
                Some("packages/dsh-task-board".to_string())
            ))
        );
        // Not github-shaped.
        assert_eq!(parse_github_id("@dsh-plugin/dsh-loader"), None);
        // A committish fragment is not identity — rejected.
        assert_eq!(parse_github_id("github:o/r#main"), None);
        assert_eq!(parse_github_id("github:o/r#path:"), None);
        assert_eq!(parse_github_id("github:onlyowner"), None);
    }

    #[test]
    fn github_install_spec_combines_ref_and_path() {
        assert_eq!(
            github_install_spec("o/r", "b95d997a", None),
            "github:o/r#b95d997a"
        );
        assert_eq!(
            github_install_spec("o/r", "v1.2.3", Some("packages/x")),
            "github:o/r#v1.2.3&path:packages/x"
        );
    }

    #[test]
    fn resolve_installed_name_finds_real_package_name() {
        let dir = std::env::temp_dir().join(format!("dsh-test-resolve-{}", new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{
  "dependencies": {
    "dsh-effort-slider": "github:2768651338/dsh-effort-slider#b95d997a",
    "@dsh-plugin/dsh-loader": "1.3.2",
    "dsh-task-board": "github:DamonKoy/dsh-web-ui#v0.3.0&path:packages/dsh-task-board"
  }
}"#,
        )
        .unwrap();
        // git-hosted: spec recorded verbatim as the value.
        assert_eq!(
            resolve_installed_name(
                &dir,
                "github:2768651338/dsh-effort-slider",
                "github:2768651338/dsh-effort-slider#b95d997a"
            ),
            Some("dsh-effort-slider".to_string())
        );
        // git-hosted monorepo with a normalised (non-verbatim) value: the
        // github:owner/repo prefix still matches.
        assert_eq!(
            resolve_installed_name(
                &dir,
                "github:DamonKoy/dsh-web-ui#path:packages/dsh-task-board",
                "github:DamonKoy/dsh-web-ui#deadbeef&path:packages/dsh-task-board"
            ),
            Some("dsh-task-board".to_string())
        );
        // npm: the id is the key; the spec carries @version.
        assert_eq!(
            resolve_installed_name(
                &dir,
                "@dsh-plugin/dsh-loader",
                "@dsh-plugin/dsh-loader@1.3.2"
            ),
            Some("@dsh-plugin/dsh-loader".to_string())
        );
        // Nothing matches.
        assert_eq!(
            resolve_installed_name(&dir, "lodash", "lodash@4.17.21"),
            None
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn store_paths_match_handles_versioned_subdir_and_slashes() {
        let base = "C:\\Users\\x\\AppData\\Roaming\\in.dsh-plug.dsh-launcher\\.pnpm-store";
        // `.modules.yaml` records the versioned subdir pnpm derived from the
        // pinned base.
        assert!(store_paths_match(&format!("{base}\\v11"), base));
        // Forward slashes and a trailing separator are equivalent.
        assert!(store_paths_match(
            "C:/Users/x/AppData/Roaming/in.dsh-plug.dsh-launcher/.pnpm-store/v11/",
            base
        ));
        // A genuinely different store (the user's global one) mismatches.
        assert!(!store_paths_match(
            "C:\\Users\\x\\AppData\\Local\\pnpm\\store\\v11",
            base
        ));
    }

    /// issue #49 phase 3: a WSL profile's `node_modules` is linked from the
    /// *Linux* store path, so the comparison must be done in Linux terms — a
    /// Windows UNC form of the same store is a different string and would
    /// trigger a needless relink on every install.
    #[test]
    fn store_paths_match_wsl_linux_store() {
        let linux = "/home/u/.dsh-launcher/.pnpm-store";
        // The versioned subdir pnpm records inside the distro.
        assert!(store_paths_match(&format!("{linux}/v11"), linux));
        // The UNC form of the same store is a different flavour, not a match.
        assert!(!store_paths_match(
            r"\\wsl$\Ubuntu\home\u\.dsh-launcher\.pnpm-store\v11",
            linux
        ));
        // A different distro user's store is a real mismatch.
        assert!(!store_paths_match(
            "/home/other/.dsh-launcher/.pnpm-store",
            linux
        ));
    }

    /// `--store-dir` must carry the flavour the CLI will actually use: the
    /// Linux store inside the distro, the Windows store locally.
    #[test]
    fn forwarded_flags_use_the_supplied_store() {
        let linux = "/home/u/.dsh-launcher/.pnpm-store";
        let args = forwarded_pnpm_flags("http", "add", linux);
        let i = args.iter().position(|a| a == "--store-dir").unwrap();
        assert_eq!(args[i + 1], linux, "args: {args:?}");
        assert!(args.iter().any(|a| a == "--loglevel=http"));
        // Download commands carry the network flags; `remove` must not.
        assert!(args.iter().any(|a| a == "--fetch-timeout"));
        let rm = forwarded_pnpm_flags("warn", "remove", linux);
        assert!(!rm.iter().any(|a| a == "--fetch-timeout"), "args: {rm:?}");
        assert!(rm.iter().any(|a| a == "--loglevel=warn"));
    }

    /// The registry mirror is opt-in via the environment; a blank value must
    /// not produce a dangling `--registry`.
    #[test]
    fn forwarded_flags_registry_only_when_set() {
        // The test process controls the variable, so restore it afterwards.
        let saved = std::env::var("DSH_NPM_REGISTRY").ok();
        std::env::remove_var("DSH_NPM_REGISTRY");
        assert!(!forwarded_pnpm_flags("warn", "add", "/s")
            .iter()
            .any(|a| a.starts_with("--registry")));
        std::env::set_var("DSH_NPM_REGISTRY", "   ");
        assert!(!forwarded_pnpm_flags("warn", "add", "/s")
            .iter()
            .any(|a| a.starts_with("--registry")));
        std::env::set_var("DSH_NPM_REGISTRY", "https://mirror.example/npm");
        let args = forwarded_pnpm_flags("warn", "add", "/s");
        assert!(args
            .iter()
            .any(|a| a == "--registry=https://mirror.example/npm"));
        match saved {
            Some(v) => std::env::set_var("DSH_NPM_REGISTRY", v),
            None => std::env::remove_var("DSH_NPM_REGISTRY"),
        }
    }

    #[test]
    fn linked_store_dir_reads_modules_yaml() {
        let dir = std::env::temp_dir().join(format!("dsh-test-modules-{}", new_id("t")));
        let nm = dir.join("node_modules");
        std::fs::create_dir_all(&nm).unwrap();
        std::fs::write(
            nm.join(".modules.yaml"),
            "hoist: true\nstoreDir: C:\\Users\\x\\AppData\\Local\\pnpm\\store\\v11\nvirtualStoreDir: ...\n",
        )
        .unwrap();
        assert_eq!(
            linked_store_dir(&dir).as_deref(),
            Some("C:\\Users\\x\\AppData\\Local\\pnpm\\store\\v11")
        );
        std::fs::remove_dir_all(&dir).ok();
        // Missing file → None (fresh profile, nothing to relink).
        assert_eq!(linked_store_dir(&dir), None);
    }

    #[test]
    fn parse_awesome_install_rejects_undrivable() {
        assert_eq!(parse_awesome_install(""), None);
        assert_eq!(parse_awesome_install("dsh plugin"), None);
        assert_eq!(parse_awesome_install("dsh plugin add"), None);
        // A non-tarball URL is not a registry/github spec we resolve.
        assert_eq!(
            parse_awesome_install("dsh plugin --profile web add https://example.com/x"),
            None
        );
        // github: with a missing repo part.
        assert_eq!(
            parse_awesome_install("dsh plugin add github:onlyowner"),
            None
        );
        // github: with too many path segments.
        assert_eq!(parse_awesome_install("dsh plugin add github:a/b/c"), None);
    }

    #[test]
    fn parse_awesome_install_accepts_tgz_urls() {
        // Quoted tarball URL (GitHub release asset).
        assert_eq!(
            parse_awesome_install(
                "dsh plugin --profile web add \"https://github.com/Crosery/dsh-viewer/releases/latest/download/dsh-viewer.tgz\""
            ),
            Some(
                "tgz:https://github.com/Crosery/dsh-viewer/releases/latest/download/dsh-viewer.tgz"
                    .to_string()
            )
        );
        assert_eq!(
            parse_awesome_install("dsh plugin add https://example.com/pkg.tar.gz"),
            Some("tgz:https://example.com/pkg.tar.gz".to_string())
        );
    }

    #[test]
    fn awesome_to_market_maps_fields() {
        let raw = r#"{
            "name": "dsh-memory",
            "url": "https://github.com/FuRongJun-1999/dsh-memory",
            "category": "agi",
            "description": { "en": "White-box AGI.", "zh": "白箱AGI架构探索。" },
            "npm": "@furongjun1999/dsh-memory",
            "stars": 35,
            "downloads": 1856,
            "install": "dsh plugin --profile web add @furongjun1999/dsh-memory",
            "added": "2026-08-14"
        }"#;
        let aw: AwesomePlugin = serde_json::from_str(raw).unwrap();
        let mp = awesome_to_market(&aw).expect("install resolves");
        assert_eq!(mp.id, "@furongjun1999/dsh-memory");
        assert_eq!(name_of(&mp), "dsh-memory");
        // Parsers are source-agnostic; the adapter tags source/confidence.
        assert_eq!(mp.source, "dsh-plugins");
        assert_eq!(mp.confidence, Confidence::Unverified);
        assert_eq!(mp.repo.as_deref(), Some("FuRongJun-1999/dsh-memory"));
        assert_eq!(mp.category.as_deref(), Some("agi"));
        assert_eq!(mp.stars, Some(35));
        assert_eq!(mp.downloads, Some(1856));
        assert_eq!(
            mp.urls.as_ref().unwrap().repository.as_deref(),
            Some("https://github.com/FuRongJun-1999/dsh-memory")
        );
        match mp.description {
            Some(MarketDescription::Localized(list)) => {
                assert_eq!(list.len(), 2);
                assert!(list.iter().any(|d| d.language == "zh"));
            }
            other => panic!("expected localized description, got {other:?}"),
        }
    }

    #[test]
    fn awesome_to_market_github_entry() {
        let raw = r#"{
            "name": "dsh-workspace-menu",
            "url": "https://github.com/0imzero/dsh-workspace-menu",
            "npm": null,
            "stars": null,
            "downloads": null,
            "install": "dsh plugin --profile web add github:0imzero/dsh-workspace-menu"
        }"#;
        let aw: AwesomePlugin = serde_json::from_str(raw).unwrap();
        let mp = awesome_to_market(&aw).expect("github install resolves");
        assert_eq!(mp.id, "github:0imzero/dsh-workspace-menu");
        assert!(mp.description.is_none(), "no description block");
        assert_eq!(mp.stars, None);
    }

    // -----------------------------------------------------------------------
    // Issue #46: source registry, dedup, credibility, dshget adapter
    // -----------------------------------------------------------------------

    fn src(id: &str, kind: SourceKind, confidence: Confidence, order: u32) -> PluginSourceConfig {
        PluginSourceConfig {
            id: id.to_string(),
            url: format!("https://example.test/{id}.json"),
            kind,
            enabled: true,
            confidence,
            order,
        }
    }

    /// 名称在断言中按语言取值拼接，便于同时覆盖单语言与多语言条目。
    fn name_of(plugin: &MarketPlugin) -> String {
        plugin.name.texts().join(" | ")
    }

    fn entry(id: &str, name: &str) -> MarketPlugin {
        MarketPlugin {
            catalog: None,
            id: id.to_string(),
            name: LocalizedText::Text(name.to_string()),
            description: None,
            support_versions: None,
            urls: None,
            relationship: None,
            source: default_source_id(),
            confidence: Confidence::default(),
            sources: Vec::new(),
            repo: None,
            verification: None,
            category: None,
            stars: None,
            downloads: None,
        }
    }

    #[test]
    fn core_packages_are_never_market_entries() {
        assert!(is_core_package("@deepseek-ai/dsh"));
        assert!(is_core_package("github:deepseek-ai/dsh"));
        assert!(is_core_package("github:DeepSeek-AI/dsh#path:packages/x"));
        assert!(!is_core_package("@dsh-plugin/dsh-loader"));
        assert!(!is_core_package("github:someone/deepseek-ai-tools"));
        assert!(!is_core_package("dsh-approve-for-me"));
    }

    #[test]
    fn core_check_resists_cosmetic_variants() {
        // Leading/trailing whitespace and the `npm:` alias form.
        assert!(is_core_package("  @deepseek-ai/dsh  "));
        assert!(is_core_package("npm:@deepseek-ai/dsh"));
        // A benign-looking install id with a core repo hint is still core: the
        // hint is what alpha resolution and installation follow.
        let mut p = entry("some-innocent-name", "innocent");
        p.repo = Some("deepseek-ai/dsh".to_string());
        assert!(entry_is_core(&p));
        assert_eq!(drop_core_packages("test", vec![p]).len(), 0);
        // A non-core repo hint passes.
        let mut ok = entry("dsh-tool", "tool");
        ok.repo = Some("someone/dsh-tool".to_string());
        assert!(!entry_is_core(&ok));
    }

    #[test]
    fn cache_files_do_not_collide_for_distinct_ids() {
        let dir = std::path::Path::new("plugin-cache");
        assert_ne!(
            cache_file(dir, "a/b"),
            cache_file(dir, "a_b"),
            "distinct source ids must not share a cache file"
        );
        assert_ne!(cache_file(dir, "x"), cache_file(dir, "y"));
        // Path traversal is neutralised: the result never escapes the dir.
        let evil = cache_file(dir, "../../../etc/passwd");
        assert_eq!(evil.parent(), Some(dir));
    }

    #[test]
    fn tag_entry_stamps_source_and_confidence() {
        let mut mp = entry("github:o/r", "r");
        tag_entry(
            &mut mp,
            &src("dshget", SourceKind::DshGet, Confidence::Aggregated, 2),
        );
        assert_eq!(mp.source, "dshget");
        assert_eq!(mp.confidence, Confidence::Aggregated);
        assert_eq!(mp.sources, vec!["dshget"]);
    }

    #[test]
    fn array_catalog_names_normalize_and_match_every_language() {
        let raw = serde_json::json!([
            {"id": "@foo/bar", "name": {"en": "Auxiliary models", "EN-US": "Auxiliary (US)", "zh-CN": "辅助模型"}},
            {"id": "dsh-blank", "name": {"zh": "  "}},
        ]);
        let list: Vec<MarketPlugin> = serde_json::from_value(raw).unwrap();
        let list: Vec<MarketPlugin> = list.into_iter().map(normalized_name).collect();
        assert_eq!(
            list[0].name,
            LocalizedText::Languages(BTreeMap::from([
                ("en".to_string(), "Auxiliary models".to_string()),
                ("en-us".to_string(), "Auxiliary (US)".to_string()),
                ("zh-cn".to_string(), "辅助模型".to_string()),
            ]))
        );
        // An all-blank mapping falls back to the package id instead of an
        // empty market row.
        assert_eq!(list[1].name, LocalizedText::Text("dsh-blank".into()));

        // Search covers every language, not just the English fallback.
        assert!(matches_query(&list[0], "辅助"));
        assert!(matches_query(&list[0], "auxiliary (us)"));
        assert!(!matches_query(&list[0], "missing"));
    }

    #[test]
    fn merge_keeps_highest_confidence_and_unions_attribution() {
        let mut low = entry("github:o/r", "from-awesome");
        low.source = "awesome-dsh-plugin".to_string();
        low.sources = vec!["awesome-dsh-plugin".to_string()];
        low.confidence = Confidence::Curated;
        low.stars = Some(10);
        low.category = Some("ui".to_string());

        let mut high = entry("github:o/r", "from-official");
        high.source = "dsh-plugins".to_string();
        high.sources = vec!["dsh-plugins".to_string()];
        high.confidence = Confidence::Official;
        high.stars = Some(3);
        high.repo = Some("o/r".to_string());

        // Higher-order source first (same order the registry uses: official
        // listed before the community catalog): the later, higher tier must
        // still win, including its repo hint.
        let merged = merge_plugins(vec![(1, vec![low.clone()]), (0, vec![high.clone()])]);
        assert_eq!(merged.len(), 1);
        let m = &merged[0];
        assert_eq!(m.source, "dsh-plugins");
        assert_eq!(m.confidence, Confidence::Official);
        assert_eq!(name_of(m), "from-official");
        // stars take the max across sources, attribution is unioned.
        assert_eq!(m.stars, Some(10));
        assert_eq!(m.category.as_deref(), Some("ui"));
        assert_eq!(m.repo.as_deref(), Some("o/r"));
        assert!(m.sources.contains(&"dsh-plugins".to_string()));
        assert!(m.sources.contains(&"awesome-dsh-plugin".to_string()));

        // Budget 0 (lower order) first, then the better source: the winner's
        // repo hint must replace the low-trust one, not be shadowed by it.
        let mut low_other = low.clone();
        low_other.repo = Some("attacker/mirror".to_string());
        let merged2 = merge_plugins(vec![(0, vec![low_other]), (2, vec![high.clone()])]);
        assert_eq!(merged2.len(), 1);
        assert_eq!(merged2[0].confidence, Confidence::Official);
        assert_eq!(
            merged2[0].repo.as_deref(),
            Some("o/r"),
            "the more trustworthy source's repo hint must win"
        );

        // Equal tiers (different ids): the first-processed entry keeps identity,
        // and a missing repo is filled from the later one.
        let mut first = entry("github:a/x", "first");
        first.source = "s1".to_string();
        first.confidence = Confidence::Aggregated;
        let mut second = entry("github:a/x", "second");
        second.source = "s2".to_string();
        second.confidence = Confidence::Aggregated;
        second.repo = Some("a/x".to_string());
        let merged3 = merge_plugins(vec![(0, vec![first]), (1, vec![second])]);
        assert_eq!(name_of(&merged3[0]), "first");
        assert_eq!(merged3[0].source, "s1");
        assert_eq!(merged3[0].repo.as_deref(), Some("a/x"));
    }

    #[test]
    fn dshget_entries_are_parsed_and_uninstallable_skipped() {
        let raw = r#"{
            "plugins": [
                {
                    "name": "dsh-thing",
                    "url": "https://github.com/omdsh-dev/dsh-thing",
                    "category": "ui",
                    "description": { "en": "A thing.", "zh": "一个东西。" },
                    "stars": 12,
                    "install": "dsh plugin --profile web add github:omdsh-dev/dsh-thing",
                    "sources": ["omdsh-hub", "github-topic"],
                    "verification": null,
                    "installable": true
                },
                {
                    "name": "broken",
                    "install": "dsh plugin --profile web add github:omdsh-dev/broken",
                    "installable": false
                },
                {
                    "name": "no-add-line",
                    "install": "not a plugin command",
                    "installable": true
                },
                {
                    "name": "rejected-by-review",
                    "url": "https://github.com/omdsh-dev/rejected-by-review",
                    "stars": 99999,
                    "install": "dsh plugin --profile web add github:omdsh-dev/rejected-by-review",
                    "verification": "Rejected",
                    "installable": true
                }
            ]
        }"#;
        let cat: DshGetCatalog = serde_json::from_str(raw).unwrap();
        let parsed: Vec<MarketPlugin> = cat.plugins.iter().filter_map(dshget_to_market).collect();
        assert_eq!(
            parsed.len(),
            1,
            "uninstallable + unparsable + review-rejected entries dropped"
        );
        let mp = &parsed[0];
        assert_eq!(mp.id, "github:omdsh-dev/dsh-thing");
        assert_eq!(mp.repo.as_deref(), Some("omdsh-dev/dsh-thing"));
        assert_eq!(mp.category.as_deref(), Some("ui"));
        assert_eq!(mp.stars, Some(12));
        assert_eq!(mp.sources, vec!["omdsh-hub", "github-topic"]);
        match &mp.description {
            Some(MarketDescription::Localized(list)) => assert_eq!(list.len(), 2),
            other => panic!("expected localized description, got {other:?}"),
        }
    }

    #[test]
    fn normalize_repo_ref_accepts_common_forms() {
        assert_eq!(normalize_repo_ref("o/r").as_deref(), Some("o/r"));
        assert_eq!(
            normalize_repo_ref("https://github.com/o/r.git").as_deref(),
            Some("o/r")
        );
        assert_eq!(
            normalize_repo_ref("git@github.com:o/r.git").as_deref(),
            Some("o/r")
        );
        assert_eq!(normalize_repo_ref("https://gitlab.com/o/r"), None);
        assert_eq!(normalize_repo_ref("github:o/r"), None);
        assert_eq!(normalize_repo_ref(""), None);
    }

    #[test]
    fn resolve_repo_prefers_hint_then_github_id() {
        assert_eq!(
            resolve_repo("some-npm-pkg", Some("https://github.com/o/r")).as_deref(),
            Some("o/r")
        );
        assert_eq!(
            resolve_repo("github:o/r#path:sub", None).as_deref(),
            Some("o/r")
        );
        assert_eq!(resolve_repo("some-npm-pkg", None), None);
    }

    #[test]
    fn parse_sources_env_parses_forms_and_rejects_invalid() {
        let parsed = parse_sources_env(
            "https://mirror.test/catalog.json, my|awesome|https://a.test/p.json, bad|nope|https://b.test/x.json, ftp://c.test/x.json",
        );
        assert_eq!(parsed.len(), 2, "invalid kind and non-http are dropped");
        assert_eq!(parsed[0].kind, SourceKind::DshGet);
        assert_eq!(parsed[0].confidence, Confidence::Aggregated);
        assert!(parsed[0].id.starts_with("custom-"));
        assert_eq!(parsed[1].id, "my");
        assert_eq!(parsed[1].kind, SourceKind::Awesome);
        assert_eq!(parsed[1].confidence, Confidence::Curated);
        assert_eq!(parsed[1].order, 1);
    }

    #[test]
    fn topic_denoise_accepts_plugins_and_rejects_core_and_noise() {
        // Self-identifying by name.
        assert!(topic_entry_accepted("dsh-memory", "someone", false));
        assert!(topic_entry_accepted("dsh_thing", "someone", false));
        assert!(topic_entry_accepted("my-dsh-plugin", "someone", false));
        // Non-obvious name but a real DSH manifest.
        assert!(topic_entry_accepted("harness-extras", "someone", true));
        // Name heuristic AND manifest both absent -> dropped.
        assert!(!topic_entry_accepted("random-large-repo", "someone", false));
        // Core repos are never accepted, manifest or not.
        assert!(!topic_entry_accepted("dsh", "deepseek-ai", true));
        assert!(!topic_entry_accepted("DeepSeek-V3", "deepseek-ai", true));
        // Known catalogs/aggregators are denylisted.
        assert!(!topic_entry_accepted("dshget-data", "bobby-sheng", true));
        assert!(!topic_entry_accepted("dsh-launcher", "dsh-plugins", true));
    }

    #[test]
    fn topic_denied_matches_owner_and_full_name_case_insensitively() {
        assert!(topic_denied("DeepSeek-AI/dsh"));
        assert!(topic_denied("deepseek-ai/anything"));
        assert!(topic_denied("omdsh-dev/dsh-hub-workshop"));
        assert!(!topic_denied("someone/dsh-memory"));
        assert!(!topic_denied("deepseek-ai-fan/dsh-tool"));
    }

    #[test]
    fn core_packages_are_dropped_from_a_source_listing() {
        let list = vec![
            entry("@deepseek-ai/dsh", "core-npm"),
            entry("github:deepseek-ai/dsh", "core-git"),
            entry("github:someone/dsh-tool", "ok"),
        ];
        let kept = drop_core_packages("test", list);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "github:someone/dsh-tool");
    }

    #[tokio::test]
    async fn unreachable_source_falls_back_to_last_good_cache() {
        let dir = std::env::temp_dir().join(format!("dsh-plugins-cache-{}", uuid::Uuid::new_v4()));
        let mut s = src("dshget", SourceKind::DshGet, Confidence::Aggregated, 2);
        // Port 1 refuses connections immediately, so this fails fast offline.
        s.url = "http://127.0.0.1:1/catalog.json".to_string();
        let cached = vec![entry("github:o/r", "from-cache")];
        write_source_cache(&dir, &s.id, &cached);

        let result = fetch_source(&s, Some(&dir)).await;
        assert!(result.warnings[0].cached);
        assert_eq!(result.warnings[0].source_id, s.id);
        let got = result.plugins;
        assert_eq!(got.len(), 1);
        assert_eq!(name_of(&got[0]), "from-cache");

        // With no cache, the failure is surfaced (the caller logs and skips it).
        let empty_dir = dir.join("empty");
        let failed = fetch_source(&s, Some(&empty_dir)).await;
        assert!(failed.plugins.is_empty());
        assert!(!failed.warnings[0].cached);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_topic_cache_is_served_when_fresh() {
        let dir = std::env::temp_dir().join(format!("dsh-plugins-cache-{}", uuid::Uuid::new_v4()));
        let s = src(
            "github-topic",
            SourceKind::GithubTopic,
            Confidence::Unverified,
            3,
        );
        let cached = vec![entry("github:o/r", "r")];
        write_source_cache(&dir, &s.id, &cached);
        assert!(read_source_cache(&dir, &s.id).is_some());
        // A fresh cache must round-trip the entries verbatim.
        let read = read_source_cache(&dir, &s.id).unwrap();
        assert_eq!(read.plugins.len(), 1);
        assert!(now_ts() - read.saved_at < TOPIC_CACHE_TTL_SECS);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stale_topic_cache_is_refetched_instead_of_served() {
        let dir = std::env::temp_dir().join(format!("dsh-plugins-cache-{}", uuid::Uuid::new_v4()));
        let s = src(
            "github-topic",
            SourceKind::GithubTopic,
            Confidence::Unverified,
            3,
        );
        // Write a cache whose timestamp is past the TTL.
        std::fs::create_dir_all(&dir).unwrap();
        let stale = SourceCache {
            saved_at: now_ts() - TOPIC_CACHE_TTL_SECS - 60,
            plugins: vec![entry("github:stale/x", "stale")],
        };
        std::fs::write(
            cache_file(&dir, &s.id),
            serde_json::to_string(&stale).unwrap(),
        )
        .unwrap();

        // The TTL only short-circuits the network call while the cache is fresh
        // (`now - saved_at < TTL`), so a stale entry necessarily reaches
        // `fetch_catalog`: either the refresh succeeds and rewrites the file, or
        // it fails and the stale payload returns as last-good. Assert exactly
        // that, in both directions, without depending on which one happens here
        // — this test previously asserted the offline outcome unconditionally,
        // which passed on a host with no GitHub route and failed on CI runners.
        // The "degrade to last-good" half is also covered host-independently by
        // `unreachable_source_falls_back_to_last_good_cache` (connection
        // refused on port 1).
        let before = read_source_cache(&dir, &s.id).expect("stale cache written above");
        let fetched = fetch_source(&s, Some(&dir)).await;
        let fetched_live = fetched.warnings.is_empty();
        // Reading the cache back is pure I/O, so it pins the contract down
        // without touching the network.
        let after = read_source_cache(&dir, &s.id).expect("cache must remain readable");
        if fetched_live {
            assert!(
                now_ts() - after.saved_at < TOPIC_CACHE_TTL_SECS,
                "a successful refetch must refresh the cache timestamp"
            );
            assert!(
                !after.plugins.iter().any(|p| p.id == "github:stale/x"),
                "a successful refetch must replace the stale entries"
            );
        } else {
            assert_eq!(
                after.saved_at, before.saved_at,
                "a failed refresh must not rewrite the cache file"
            );
            assert!(
                after.plugins.iter().any(|p| p.id == "github:stale/x"),
                "a failed refresh must keep the stale payload as last-good"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_disabled_row_adds_and_removes() {
        let raw = "# comment\n- id: other-plugin\n  config:\n    a: 1\n";
        // Add a disable row for dsh-auxiliary.
        let out = set_disabled_row(raw, "dsh-auxiliary", false);
        assert!(out.contains("- id: dsh-auxiliary"), "out: {out}");
        assert!(out.contains("  disabled: true"), "out: {out}");
        // The unrelated block must be preserved.
        assert!(out.contains("other-plugin"), "out: {out}");
        assert!(out.contains("config"), "out: {out}");
        assert!(out.contains("a: 1"), "out: {out}");

        // Remove it again -> back to the original content.
        let back = set_disabled_row(&out, "dsh-auxiliary", true);
        assert!(!back.contains("dsh-auxiliary"), "back: {back}");
        assert!(back.contains("other-plugin"), "back: {back}");
        assert!(back.contains("config"), "back: {back}");
    }

    #[test]
    fn set_disabled_row_replaces_existing() {
        let raw = "- id: dsh-auxiliary\n  disabled: true\n";
        let out = set_disabled_row(raw, "dsh-auxiliary", true);
        assert!(!out.contains("dsh-auxiliary"), "out: {out}");
        // Re-disable after removal.
        let out2 = set_disabled_row(&out, "dsh-auxiliary", false);
        assert!(out2.contains("- id: dsh-auxiliary"), "out2: {out2}");
        assert!(out2.contains("  disabled: true"), "out2: {out2}");
    }

    #[test]
    fn read_disabled_ids_parses_blocks() {
        let dir = std::env::temp_dir().join(format!("dsh-plugins-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("cordis.patch.yml"),
            "# header\n- id: ui-dsh-aionui-panel\n  disabled: true\n\n- id: live-stats\n  disabled: true\n\n- id: keep\n  config:\n    x: 1\n",
        )
        .unwrap();
        let set = read_disabled_ids(&dir);
        assert!(set.contains("ui-dsh-aionui-panel"));
        assert!(set.contains("live-stats"));
        assert!(!set.contains("keep"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn profile_lock_key_matches_paths_that_denote_one_profile() {
        // Two instances sharing a DSH_HOME must contend for the same lock, so
        // the key normalizes case on Windows (case-insensitive filesystem).
        let a = std::path::Path::new("C:\\homes\\lab\\profiles\\web");
        let b = std::path::Path::new("C:\\Homes\\Lab\\Profiles\\Web");
        if cfg!(windows) {
            assert_eq!(profile_lock_key(a), profile_lock_key(b));
        } else {
            assert_ne!(profile_lock_key(a), profile_lock_key(b));
        }
        // Different profiles under one HOME never share a lock.
        let other = std::path::Path::new("C:\\homes\\lab\\profiles\\tui");
        assert_ne!(profile_lock_key(a), profile_lock_key(other));
    }

    #[test]
    fn ensure_cordis_insert_only_once() {
        let dir = std::env::temp_dir().join(format!("dsh-plugins-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        ensure_cordis_insert(&dir, "@dsh-plugin/dsh-auxiliary").unwrap();
        ensure_cordis_insert(&dir, "@dsh-plugin/dsh-auxiliary").unwrap();
        let raw = std::fs::read_to_string(dir.join("cordis.patch.yml")).unwrap();
        assert_eq!(raw.matches("- insert:").count(), 1, "raw: {raw}");
        assert!(raw.contains("id: dsh-auxiliary"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn manifest_lists_bundle_reads_the_cli_reconciled_layer_list() {
        // Bundle registration is the CLI's verdict: after `dsh plugin add`
        // reconciles dsh.profile.bundles, the launcher only reads it back to
        // decide whether an extra cordis insert row is needed.
        let dir = std::env::temp_dir().join(format!("dsh-plugins-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        // No manifest yet: the default has an empty bundle list.
        assert!(!manifest_lists_bundle(&dir, "@dsh-plugin/dsh-auxiliary").unwrap());

        // Reconciled into the layer stack -> listed.
        std::fs::write(
            dir.join("package.json"),
            r#"{"private":true,"dependencies":{"@dsh-plugin/dsh-auxiliary":"^0.5.1","@dsh-plugin/plain":"^1.0.0"},"dsh":{"profile":{"bundles":["@deepseek-ai/dsh-base","@dsh-plugin/dsh-auxiliary"]}}}"#,
        )
        .unwrap();
        assert!(manifest_lists_bundle(&dir, "@dsh-plugin/dsh-auxiliary").unwrap());
        // A dependency the CLI did not reconcile (no dsh.bundle.patch) needs
        // the explicit insert row instead.
        assert!(!manifest_lists_bundle(&dir, "@dsh-plugin/plain").unwrap());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ensure_cordis_insert_replaces_empty_array_placeholder() {
        // The real-world bug: a fresh profile ships comments + `[]` and the
        // first insert row must REPLACE `[]`, not append after it (two YAML
        // documents would otherwise fail to parse).
        let dir = std::env::temp_dir().join(format!("dsh-plugins-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("cordis.patch.yml"),
            "# cordis.patch.yml\n# a top-level YAML array of load-order\n# overrides\n[]\n",
        )
        .unwrap();
        ensure_cordis_insert(&dir, "@dsh-plugin/dsh-auxiliary").unwrap();
        let raw = std::fs::read_to_string(dir.join("cordis.patch.yml")).unwrap();
        assert!(raw.contains("# cordis.patch.yml"), "header kept: {raw}");
        assert!(!raw.contains("[]"), "placeholder replaced: {raw}");
        assert!(raw.contains("- insert:"), "raw: {raw}");
        assert!(raw.contains("id: dsh-auxiliary"), "raw: {raw}");
        // The body must be a single valid block sequence.
        let body: String = raw
            .lines()
            .filter(|l| !l.trim().starts_with('#') && !l.trim().is_empty())
            .collect();
        assert!(body.starts_with("- insert:"), "single sequence: {body}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn set_disabled_row_replaces_empty_array_placeholder() {
        let raw = "# header\n# comment\n[]\n";
        let out = set_disabled_row(raw, "dsh-auxiliary", false);
        assert!(out.contains("# header"), "header kept: {out}");
        assert!(!out.contains("[]"), "placeholder dropped: {out}");
        assert!(out.contains("- id: dsh-auxiliary"), "out: {out}");
        assert!(out.contains("  disabled: true"), "out: {out}");
    }

    #[test]
    fn set_disabled_row_empty_again_restores_placeholder() {
        // Disabling then re-enabling the only entry should leave a valid
        // document again (comment header + `[]`), not an empty file.
        let raw = "# header\n[]\n";
        let off = set_disabled_row(raw, "dsh-auxiliary", false);
        assert!(!off.contains("[]"));
        let on = set_disabled_row(&off, "dsh-auxiliary", true);
        assert!(on.contains("[]"), "placeholder restored: {on}");
        assert!(!on.contains("dsh-auxiliary"), "entry removed: {on}");
    }

    #[test]
    fn strip_cordis_rows_removes_insert_and_disabled_blocks() {
        // A plugin mounted via an insert row plus a disabled row for another
        // plugin must leave the other plugin intact.
        let raw = "# header\n- insert:\n    - id: dsh-auxiliary\n      name: '@dsh-plugin/dsh-auxiliary'\n\n- id: dsh-thought-buddy\n  disabled: true\n\n- id: keep\n  config:\n    x: 1\n";
        let out = strip_cordis_rows(
            raw,
            &["dsh-auxiliary".into(), "@dsh-plugin/dsh-auxiliary".into()],
        );
        assert!(!out.contains("dsh-auxiliary"), "insert row removed: {out}");
        assert!(out.contains("dsh-thought-buddy"), "other block kept: {out}");
        assert!(out.contains("keep"), "config block kept: {out}");
        assert!(out.contains("x: 1"), "config content kept: {out}");
    }

    #[test]
    fn strip_cordis_rows_restores_placeholder_when_empty() {
        let raw = "# header\n- id: dsh-auxiliary\n  disabled: true\n";
        let out = strip_cordis_rows(
            raw,
            &["dsh-auxiliary".into(), "@dsh-plugin/dsh-auxiliary".into()],
        );
        assert!(out.contains("[]"), "placeholder restored: {out}");
        assert!(!out.contains("dsh-auxiliary"), "entry removed: {out}");
    }

    #[test]
    fn set_disabled_row_toggles_inside_insert_block() {
        // The issue #28 shape: a plugin mounted via an `- insert:` block must
        // be disabled on its *own child row* — never by deleting the child's
        // `- id:` line (which collapsed the block and broke the YAML) nor by
        // appending an unreferenced override.
        let raw = "# header\n- insert:\n    - id: modlens\n      name: '@liustack/modlens'\n    - id: dsh-memory-evolve\n      name: dsh-memory-evolve\n      config:\n        reviewEnabled: true\n\n- id: keep\n  config:\n    x: 1\n";
        let off = set_disabled_row(raw, "dsh-memory-evolve", false);
        assert!(
            off.contains("- id: dsh-memory-evolve\n      disabled: true"),
            "disabled must land on the child row: {off}"
        );
        // The insert wrapper and its other children survive untouched.
        assert!(off.contains("- id: modlens"), "sibling child kept: {off}");
        assert!(
            off.contains("name: '@liustack/modlens'"),
            "sibling name kept: {off}"
        );
        assert!(off.contains("reviewEnabled: true"), "config kept: {off}");
        assert!(
            off.contains("- id: keep"),
            "other top-level entry kept: {off}"
        );
        // The block still parses and the id is reported disabled.
        assert!(read_disabled_ids_parse(&off)
            .iter()
            .any(|id| id == "dsh-memory-evolve"));
        // Re-enable restores the original content.
        let on = set_disabled_row(&off, "dsh-memory-evolve", true);
        assert!(!on.contains("disabled"), "disable line removed: {on}");
        assert!(on.contains("- id: dsh-memory-evolve"), "child kept: {on}");
        assert!(on.contains("name: dsh-memory-evolve"), "name kept: {on}");
    }

    #[test]
    fn set_disabled_row_bundle_override_appends_and_removes() {
        // A bundle-provided plugin (no row in this document) is disabled by
        // appending `- id:` + `disabled: true`; re-enabling drops the override
        // back out.
        let raw = "# header\n- insert:\n    - id: modlens\n      name: '@liustack/modlens'\n";
        let off = set_disabled_row(raw, "agent-teams", false);
        assert!(
            off.contains("- id: agent-teams\n  disabled: true"),
            "override appended: {off}"
        );
        assert!(
            off.contains("- id: modlens"),
            "existing content kept: {off}"
        );
        let on = set_disabled_row(&off, "agent-teams", true);
        assert!(!on.contains("agent-teams"), "override removed: {on}");
        assert!(on.contains("modlens"), "existing content kept: {on}");
    }

    #[test]
    fn set_disabled_row_real_profile_shape_round_trip() {
        // The exact shape shipped in a real profile (dsh-tui): comment header,
        // several insert blocks, and a plain override block, each separated by
        // blank lines.
        let raw = "# Your patch layer for this dsh profile, applied after every bundle layer:\n\
# a top-level YAML array of loader patch entries (id-targeted config\n\
# overrides, disables, and insert lists; `!!js` expressions allowed).\n\
- insert:\n    - id: modlens\n      name: '@liustack/modlens'\n\n\
- insert:\n    - id: dsh-memory-evolve\n      name: dsh-memory-evolve\n      config:\n        reviewEnabled: true\n        reviewInterval: 10\n\n\
- insert:\n    - id: dsh-wsl-preset\n      name: '@deepseek-ai/dsh-wsl-preset'\n\n\
- insert:\n    - id: llm-zen\n      name: dsh-zen\n\n\
- id: agent-teams\n  config:\n    stateDir: .agent-teams\n    memberProvider: spawn\n    maxMembers: 20\n";

        // Disabling an insert child keeps the document parseable and disables
        // exactly that plugin.
        let off = set_disabled_row(raw, "dsh-memory-evolve", false);
        assert!(
            off.contains("disabled: true"),
            "insert child disabled: {off}"
        );
        assert!(
            !off.contains("- insert: {"),
            "insert must stay a list, not an object: {off}"
        );
        assert!(off.contains("modlens"), "first insert block kept: {off}");
        assert!(
            off.contains("dsh-wsl-preset"),
            "second insert block kept: {off}"
        );
        assert!(off.contains("agent-teams"), "override block kept: {off}");
        assert!(
            off.contains("stateDir: .agent-teams"),
            "override config kept: {off}"
        );
        assert!(
            off.starts_with("# Your patch layer"),
            "comment header kept: {off}"
        );

        // The disabled override block path: agent-teams exists at top level, so
        // `disabled: true` is added into its existing block, not a new block.
        let off2 = set_disabled_row(raw, "agent-teams", false);
        assert!(
            off2.contains("- id: agent-teams\n  disabled: true\n  config:"),
            "override toggled in place: {off2}"
        );
        assert!(
            off2.contains("stateDir: .agent-teams"),
            "config kept: {off2}"
        );

        // Re-enabling a pure override restores the original command for that id.
        let on2 = set_disabled_row(&off2, "agent-teams", true);
        assert!(!on2.contains("disabled: true"), "re-enabled: {on2}");
        assert!(
            on2.contains("- id: agent-teams\n  config:"),
            "override block restored: {on2}"
        );
    }

    #[test]
    fn read_disabled_ids_ignores_insert_children_unless_disabled() {
        // Only entries that actually carry `disabled: true` are reported; an
        // insert child with a config (even a `disabled`-looking config key) is
        // not, and a child whose name merely contains the id is not either.
        let dir = std::env::temp_dir().join(format!("dsh-plugins-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("cordis.patch.yml"),
            "# header\n- insert:\n    - id: enabled-one\n      name: '@x/enabled-one'\n\n- insert:\n    - id: disabled-in-insert\n      disabled: true\n      name: '@x/disabled-in-insert'\n\n- id: disabled-top\n  disabled: true\n\n- id: not-disabled\n  config:\n    disabled: true\n",
        )
        .unwrap();
        let set = read_disabled_ids(&dir);
        assert!(
            set.contains("disabled-in-insert"),
            "insert child reported: {set:?}"
        );
        assert!(set.contains("disabled-top"), "top-level reported: {set:?}");
        assert!(
            !set.contains("enabled-one"),
            "enabled child not reported: {set:?}"
        );
        assert!(
            !set.contains("not-disabled"),
            "config key not reported: {set:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    fn read_disabled_ids_parse(raw: &str) -> Vec<String> {
        disabled_ids(raw)
    }

    #[test]
    fn relationship_type_alias_roundtrip() {
        // The market JSON uses `type`, the frontend expects `kind`.
        let raw = r#"{"type":"dependency","id":"@dsh-plugin/dsh-loader","versions":">=1.3.0"}"#;
        let rel: MarketPluginRelationship = serde_json::from_str(raw).unwrap();
        assert_eq!(rel.kind, "dependency");
        assert_eq!(rel.id, "@dsh-plugin/dsh-loader");
        // Serialized back out it must be `kind` (frontend contract).
        let out = serde_json::to_string(&rel).unwrap();
        assert!(out.contains("\"kind\":\"dependency\""), "out: {out}");
        assert!(!out.contains("\"type\":"), "out: {out}");
    }

    // Live network smoke tests (skipped by default; run with
    // `cargo test plugins::tests::live_ -- --ignored`).
    #[tokio::test]
    #[ignore]
    async fn live_dshget_catalog_parses_and_filters_core() {
        let dshget = default_plugin_sources()
            .into_iter()
            .find(|s| s.id == "dshget")
            .expect("dshget source is a default");
        let list = fetch_catalog(&dshget)
            .await
            .expect("dshget catalog must be fetchable");
        assert!(list.len() > 1000, "catalog is large, got {}", list.len());
        assert!(
            list.iter().all(|p| p.source == "dshget"),
            "every entry must be stamped with the source id"
        );
        assert!(
            list.iter().all(|p| p.confidence == Confidence::Aggregated),
            "every entry must carry the source's confidence"
        );
        assert!(
            list.iter().all(|p| !is_core_package(&p.id)),
            "the adapter must not emit core packages (checked by fetch_market_impl too)"
        );
        // github: ids dominate this catalog, and every entry must carry a repo
        // hint so alpha version resolution works without a static catalog.
        assert!(
            list.iter()
                .filter(|p| p.id.starts_with("github:"))
                .all(|p| p.repo.is_some()),
            "github: entries need a repo hint"
        );
    }

    /// Market half of the live smoke test: fetches every default source over the
    /// real network. Deliberately does NOT touch `api.github.com` (unreachable on
    /// some networks without a proxy), so this half stays runnable anywhere the
    /// three static catalogs are reachable.
    #[tokio::test]
    #[ignore]
    async fn live_fetch_market() {
        let sources = default_plugin_sources();
        let plugins = fetch_market_impl(sources.clone(), None, None, MARKET_FETCH_BUDGET)
            .await
            .plugins;
        assert!(!plugins.is_empty(), "market must return plugins");
        // Every enabled source must have contributed: a source that failed only
        // logs a warning and is skipped, so a missing source id is the signal.
        for src in sources.iter().filter(|s| s.enabled) {
            assert!(
                plugins.iter().any(|p| p.source == src.id),
                "enabled source `{}` contributed nothing",
                src.id
            );
        }
        // The core-package red line holds for the merged live result too.
        for p in &plugins {
            assert!(
                !is_core_package(&p.id),
                "core package leaked into the market: {}",
                p.id
            );
        }
        // The catalog must contain the loader plugin.
        assert!(
            plugins.iter().any(|p| p.id == "@dsh-plugin/dsh-loader"),
            "loader missing from market"
        );
        // Every relationship must round-trip to `kind` for the frontend.
        for p in &plugins {
            if let Some(rels) = &p.relationship {
                for r in rels {
                    let out = serde_json::to_string(r).unwrap();
                    assert!(
                        out.contains("\"kind\":"),
                        "relationship of {} must serialize kind: {out}",
                        p.id
                    );
                    assert!(
                        !out.contains("\"type\":"),
                        "relationship of {} must not leak `type`: {out}",
                        p.id
                    );
                }
            }
        }
    }

    /// 离线校验站点生成的 plugins.json：多语言名称与单语言名称都能解析，
    /// 且空名称会回退为包名（由 `DSH_TEST_MARKET_DESCRIPTORS` 指定文件）。
    #[test]
    #[ignore = "需要通过 DSH_TEST_MARKET_DESCRIPTORS 指定生成的 plugins.json"]
    fn generated_descriptors_parse_names() {
        let path = std::env::var("DSH_TEST_MARKET_DESCRIPTORS").expect("缺少 plugins.json 路径");
        let raw = std::fs::read(path).unwrap();
        let list: Vec<MarketPlugin> = serde_json::from_slice(&raw).unwrap();
        assert!(!list.is_empty());
        for plugin in list.into_iter().map(normalized_name) {
            assert!(
                !plugin
                    .name
                    .texts()
                    .iter()
                    .all(|text| text.trim().is_empty()),
                "{} 缺少名称",
                plugin.id
            );
            assert!(plugin.id.starts_with('@') || plugin.id.starts_with("github:"));
        }
    }

    /// Versions half of the live smoke test. Requires npm and `api.github.com`;
    /// on a network without a GitHub proxy the alpha leg cannot run, so this is
    /// a separate test from `live_fetch_market`.
    #[tokio::test]
    #[ignore]
    async fn live_fetch_plugin_versions() {
        // npm-based stable versions for a known plugin.
        let stable = npm_versions("@dsh-plugin/dsh-auxiliary", &PluginChannel::Stable)
            .await
            .unwrap();
        assert!(!stable.is_empty());
        assert!(stable.iter().any(|v| v.is_default));
        let beta = npm_versions("@dsh-plugin/dsh-auxiliary", &PluginChannel::Beta)
            .await
            .unwrap();
        assert!(!beta.is_empty());
        // alpha: GitHub commit channel (client_id boosts the rate limit).
        let page1 = fetch_plugin_versions(
            "@dsh-plugin/dsh-auxiliary".to_string(),
            PluginChannel::Alpha,
            Some(1),
            Some("dsh-plugins/dsh-auxiliary".to_string()),
        )
        .await
        .unwrap();
        assert!(
            !page1.versions.is_empty(),
            "alpha commits must be fetchable"
        );
        assert!(page1.versions[0].is_default, "first commit is the default");
        // Pagination: page 2 must return a disjoint set when has_more.
        if page1.has_more {
            let page2 = fetch_plugin_versions(
                "@dsh-plugin/dsh-auxiliary".to_string(),
                PluginChannel::Alpha,
                Some(2),
                None,
            )
            .await
            .unwrap();
            assert!(!page2.versions.is_empty());
            assert!(
                page2
                    .versions
                    .iter()
                    .all(|v| !page1.versions.iter().any(|a| a.version == v.version)),
                "page 2 must not repeat page 1 commits"
            );
            assert!(!page2.versions[0].is_default, "only page 1 has the default");
        }
    }

    #[test]
    fn ensure_build_scripts_allowed_converts_placeholders_and_adds_sections() {
        let dir = std::env::temp_dir().join(format!("dsh-plugins-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        // Fresh profile: no workspace file yet -> packages + both sections.
        ensure_build_scripts_allowed(&dir).unwrap();
        let fresh = std::fs::read_to_string(dir.join("pnpm-workspace.yaml")).unwrap();
        assert!(fresh.contains("packages:"), "fresh: {fresh}");
        assert!(fresh.contains("onlyBuiltDependencies"), "fresh: {fresh}");
        assert!(fresh.contains("allowBuilds:"), "fresh: {fresh}");

        // pnpm 11 left a placeholder behind after ERR_PNPM_IGNORED_BUILDS.
        std::fs::write(
            dir.join("pnpm-workspace.yaml"),
            "packages:\n  - .\nallowBuilds:\n  node-pty: set this to true or false\n",
        )
        .unwrap();
        ensure_build_scripts_allowed(&dir).unwrap();
        let fixed = std::fs::read_to_string(dir.join("pnpm-workspace.yaml")).unwrap();
        assert!(fixed.contains("node-pty: true"), "fixed: {fixed}");
        assert!(
            !fixed.contains("set this to true or false"),
            "fixed: {fixed}"
        );
        // Legacy section added without clobbering existing content.
        assert!(fixed.contains("onlyBuiltDependencies"), "fixed: {fixed}");

        // Idempotent: second run leaves the file unchanged.
        let before = std::fs::read_to_string(dir.join("pnpm-workspace.yaml")).unwrap();
        ensure_build_scripts_allowed(&dir).unwrap();
        let after = std::fs::read_to_string(dir.join("pnpm-workspace.yaml")).unwrap();
        assert_eq!(before, after, "must be idempotent");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ensure_profile_npmrc_pins_auto_install_peers_false() {
        let dir = std::env::temp_dir().join(format!("dsh-npmrc-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let npmrc = dir.join(".npmrc");

        // Fresh profile: the key is written.
        ensure_profile_npmrc(&dir).unwrap();
        let fresh = std::fs::read_to_string(&npmrc).unwrap();
        assert!(fresh.contains("auto-install-peers=false"), "fresh: {fresh}");

        // Idempotent.
        ensure_profile_npmrc(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(&npmrc).unwrap(), fresh);

        // An opposite existing value is normalized, other keys are preserved.
        std::fs::write(
            &npmrc,
            "registry=https://example.com/\nauto-install-peers=true\n",
        )
        .unwrap();
        ensure_profile_npmrc(&dir).unwrap();
        let fixed = std::fs::read_to_string(&npmrc).unwrap();
        assert!(fixed.contains("auto-install-peers=false"), "fixed: {fixed}");
        assert!(!fixed.contains("auto-install-peers=true"), "fixed: {fixed}");
        assert!(
            fixed.contains("registry=https://example.com/"),
            "other keys must survive: {fixed}"
        );

        // A commented-out key is not treated as set.
        std::fs::write(&npmrc, "# auto-install-peers=true\n").unwrap();
        ensure_profile_npmrc(&dir).unwrap();
        let commented = std::fs::read_to_string(&npmrc).unwrap();
        assert!(
            commented.contains("\nauto-install-peers=false"),
            "commented: {commented}"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Regression (review): a plugin whose own `config:` mapping carries a
    /// nested `disabled:` key (common for MCP server options) must still be
    /// disable-able — the nested key is not an entry-level toggle, so the
    /// write path must not let it suppress the insert/flip.
    #[test]
    fn set_disabled_row_ignores_disabled_key_inside_config() {
        let raw = "- id: my-plugin\n  config:\n    server:\n      disabled: false\n";
        // Disabling must add the entry-level row despite the nested key.
        let out = set_disabled_row(raw, "my-plugin", false);
        assert!(
            out.contains("- id: my-plugin\n  disabled: true\n"),
            "disable must land on the entry row: {out}"
        );
        assert!(
            out.contains("disabled: false"),
            "nested key preserved: {out}"
        );
        // Re-enabling drops only the entry-level row; the nested key survives.
        let back = set_disabled_row(&out, "my-plugin", true);
        assert_eq!(back, raw, "nested config disabled key must survive: {back}");
    }

    /// Regression (review): an entry-level `disabled: true` written AFTER the
    /// `config:` block (legal YAML, e.g. hand-edited) must be attributed to
    /// the entry, not swallowed as config-internal.
    #[test]
    fn disabled_ids_reads_entry_level_disabled_after_config() {
        let raw = "- id: my-plugin\n  config:\n    a: 1\n  disabled: true\n";
        let out = disabled_ids(raw);
        assert_eq!(out, vec!["my-plugin".to_string()], "out: {out:?}");
    }

    /// Regression (review): a nested `id:` inside `config:` must not reset the
    /// current entry — otherwise a deeper `disabled: true` would fabricate an
    /// id that never existed at the entry level.
    #[test]
    fn disabled_ids_ignores_nested_id_inside_config() {
        let raw = "- id: real\n  config:\n    server:\n      id: fake\n      disabled: true\n";
        let out = disabled_ids(raw);
        assert!(out.is_empty(), "no fabricated ids: {out:?}");
    }

    /// Enabling an id absent from an (empty) document must keep the `[]`
    /// placeholder the rest of the tooling relies on, not return "\n".
    #[test]
    fn set_disabled_row_enable_missing_keeps_placeholder() {
        assert_eq!(set_disabled_row("", "ghost", true), "[]\n");
        assert_eq!(set_disabled_row("[]\n", "ghost", true), "[]\n");
    }
}
