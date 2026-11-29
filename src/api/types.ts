// Shared types mirrored from the Rust backend (src-tauri/src/config.rs).

export interface DshHome {
  id: string
  name: string
  path: string
  /** WSL distro name when this HOME lives inside WSL (issue #19); `path` is then a Linux path. */
  wsl?: string | null
  /** Storage redirections (issue #51): entry name → absolute target path. */
  links?: Record<string, string>
}

/** One redirectable HOME entry's redirection state (issue #51). */
export interface HomeLinkInfo {
  entry: string
  is_dir: boolean
  /** Configured target (empty = not redirected). */
  target: string
  /** The entry currently IS a link resolving to `target`. */
  active: boolean
}

/** One candidate root directory offered as a preset target (issue #65).
 * Mirrors `HomeLinkSuggestion` in src-tauri/src/links.rs. */
export interface HomeLinkSuggestion {
  /** Stable id: 'launcher-data' | 'same-drive' | 'last-used'. */
  id: string
  /** i18n key for the label; the backend never emits prose. */
  label_key: string
  /** Candidate root directory, absolute. The entry name is joined onto it. */
  path: string
  /** Whether the root exists right now (read-only probe, nothing is created). */
  exists: boolean
}

export interface DshVersion {
  id: string
  version: string
  dir: string
  /** WSL distro this version is installed into (issue #19); `dir` is then a Linux path. */
  wsl?: string | null
}

/** Web Profile 对外提供服务的方式。 */
export type WebMode = 'local' | 'lan' | 'direct' | 'proxy'

/** 端口与本配置一起保存，运行状态另行记录本次启动使用的模式。 */
export interface WebAccess {
  mode: WebMode
  address: string | null
  networks: string[]
  public_url: string | null
  trusted_hosts: string[]
  tls: { cert: string; key: string } | null
}

export interface WebInterface {
  name: string
  address: string
  subnet: string
}

/** 侧边栏网页使用的存储范围。 */
export type BrowserStorage = 'isolated' | 'session' | 'shared'
export type BrowserProxyMode = 'direct' | 'launcher' | 'custom'
export type ProxyPasswordScope = 'launcher' | 'browser' | 'instance'

/** 代理密码由系统凭据服务保存，不随设置读取。 */
export interface ProxyEndpoint {
  url: string
  port: number
  no_proxy: string
  username: string
}

export interface BrowserProxy extends ProxyEndpoint {
  mode: BrowserProxyMode
}

export interface BrowserSettings {
  storage: BrowserStorage
  user_agent: string
  proxy: BrowserProxy
}

/** 实例未覆盖的字段使用全局设置；空 UA 表示使用平台默认值。 */
export type BrowserOverrides = { [K in keyof BrowserSettings]?: BrowserSettings[K] | null }

export function defaultBrowserSettings(): BrowserSettings {
  return {
    storage: 'isolated',
    user_agent: '',
    proxy: { mode: 'launcher', url: 'http://127.0.0.1', port: 7890, no_proxy: '127.0.0.1,localhost,::1', username: '' },
  }
}

export interface DshInstance {
  id: string
  name: string
  version_id: string
  home_id: string
  env_overrides: Record<string, string>
  default_profile: string | null
  last_profile: string | null
  /** http(s) URL, "local" (cropped PNG in the HOME), or null/undefined = launcher default. */
  icon?: string | null
  web_access?: WebAccess
  browser?: BrowserOverrides
  /** 指定监听端口，留空时由系统分配。 */
  port?: number | null
  /** TUI instance working directory; null/undefined = DSH_HOME (default behavior). */
  tui_cwd?: string | null
}

/** 当前主机的 Computer Use 助手目录与自动补全设置。 */
export interface CuaSettings {
  auto_complete: boolean
  root: string
  default_root: string
  target: string | null
}

/** 已发布当前平台安装包和校验清单的 DSH 版本。 */
export interface CuaRelease {
  version: string
  prerelease: boolean
  installed: boolean
}

export interface LauncherSettings {
  locale: string
  minimize_to_tray: boolean
  autostart: boolean
  last_instance_id: string | null
  news_enabled: boolean
  news_source: string
  theme: ThemeMode
  log_level: LogLevel
  /** SKILL source repos: https://[user:password@]github.com/user/repo[.git][#/path/to/skill], ssh://[user@]host[:port]/owner/repo[.git][#/sub] or scp shorthand git@host:owner/repo[.git][#/sub] */
  skill_repos: string[]
  /** Plugin marketplace catalog sources. */
  plugin_sources: PluginSourceConfig[]
  /** Version preference of the plugin update check (release = stable only). */
  plugin_update_channel: 'release' | 'beta'
  /** Route the launcher's own HTTP requests through a proxy. */
  proxy_enabled: boolean
  /** Proxy URL without port (PROXY_URL), e.g. http://127.0.0.1 */
  proxy_url: string
  proxy_username: string
  browser: BrowserSettings
  /** PROXY_PORT */
  proxy_port: number
  /** Comma-separated bypass list (NO_PROXY). */
  no_proxy: string
  /** Inject the proxy into launched dsh instances (overrides instance env; applies on next start). */
  proxy_apply_dsh: boolean
  /** Open the instance window automatically after launching from the Home page. */
  auto_open_on_launch: boolean
  /** Hide the launcher main window whenever an instance window opens. */
  hide_launcher_on_window_open: boolean
  /** Give every running instance its own tray icon (issue #72): the instance
   * icon, a tooltip with name / profile / active conversations, a left click
   * that opens or focuses its window, and a right-click menu. */
  per_instance_tray: boolean
  notification_system: boolean
  notification_sound: boolean
  notification_tray: boolean
  /** Root directory of the most recent storage redirection (issue #65),
   * offered as the "last used" preset. Advisory UI memory only. */
  last_link_root?: string | null
  /** Launcher self-update channel, remembered across restarts. */
  update_channel: 'dev' | 'release'
  /** Versions the user chose "never remind" for on the update notice window. */
  update_suppressed: string[]
  /** Start hidden in the tray when the OS autostart entry launched the
   * launcher (issue #100). Manual launches always show the window. */
  silent_autostart: boolean
  /** Instances started in the background after an autostart launch (issue #100). */
  autostart_instances: AutostartInstance[]
  /** Open each auto-started instance's window, or leave it headless (#100). */
  autostart_open_windows: boolean
}

/** One instance started automatically after an OS autostart launch (#100). */
export interface AutostartInstance {
  instance_id: string
  /** Profile to launch; omitted = the instance's default profile. */
  profile?: string | null
}

/** UI theme: explicit light/dark, or follow the OS color scheme. */
export type ThemeMode = 'light' | 'dark' | 'system'

/** Runtime log level written to <data_dir>/logs/latest.log. */
export type LogLevel = 'debug' | 'info' | 'warn' | 'error'

/** Severity of a dependency-tree preflight finding. */
export type FindingLevel = 'warn' | 'error'

export interface DoctorFinding {
  level: FindingLevel
  /** core-version-mismatch | core-missing | profile-core-copy | profile-core-mixed | profile-core-orphan */
  code: string
  message: string
}

/** Dependency-tree preflight result for an instance + profile (advisory). */
export interface DoctorReport {
  instance_id: string
  profile: string
  findings: DoctorFinding[]
}

export interface CompatibilityFinding {
  code: string
  category: string
  severity: 'confirmed' | 'warning' | 'unknown'
  packages: string[]
  entries: string[]
  evidence: string
  action: string
  disable_entry: string | null
}

export interface CompatibilityAction {
  package: string
  entry: string
  reason: string
  status: 'proposed' | 'applied' | 'uncertain'
}

export interface CompatibilityReport {
  instance_id: string
  profile: string
  version: string
  runtime: string
  status: 'complete' | 'partial' | 'failed'
  checked_at: string
  findings: CompatibilityFinding[]
  initial_findings: CompatibilityFinding[]
  actions: CompatibilityAction[]
  unresolved: CompatibilityFinding[]
  started: boolean
  handoff_pending: boolean
}

/** Result of checking GitHub for a newer launcher release. */
export interface LauncherUpdateInfo {
  current: string
  /** "dev" for -dev.N builds, otherwise "stable". */
  channel: 'dev' | 'stable'
  up_to_date: boolean
  latest: string | null
  url: string | null
  published_at: string | null
}

export type InstanceState = 'stopped' | 'starting' | 'running' | 'exited'

/** Launch stages shown by the early-loading window, plus terminal states. */
export type LaunchStage =
  | 'preflight'
  | 'spawning'
  | 'waiting-ready'
  | 'opening-window'
  | 'done'
  | 'cancelled'
  | 'failed'

/** Progress payload forwarded to the early-loading window. */
export interface EarlyLoadingProgress {
  instance_id: string
  stage: LaunchStage
  percent: number | null
  detail: string | null
}

/** Title/profile context rendered by the early-loading window. */
export interface EarlyLoadingContext {
  instance_id: string
  name: string
  profile: string | null
}

export interface InstanceStatus {
  id: string
  state: InstanceState
  web_mode?: WebMode | null
  allowed_networks?: string[]
  url: string | null
  profile: string | null
  exit_code: number | null
}

export interface ToolStatus {
  installed: boolean
  version: string | null
  path: string | null
}

export interface RuntimeStatus {
  node: ToolStatus
  pnpm: ToolStatus
  /**
   * The managed runtime exists but is incomplete (pre-0.2.7 extraction dropped
   * exec bits and npm symlinks, issue #101): offer a repair reinstall.
   */
  managed_node_broken: boolean
}

/** `queued`: waiting for another operation on the same profile to finish. */
export type TaskState = 'queued' | 'running' | 'done' | 'error' | 'cancelled'

export interface TaskInfo {
  id: string
  kind: string
  label: string
  version: string
  state: TaskState
  percent: number
  created_at: number
  message: string | null
  instance_id: string | null
  instance_name: string | null
  version_id?: string
  logs: string[]
}

export interface TaskProgress {
  id: string
  state: TaskState
  percent: number
  message: string | null
  instance_id: string | null
}

export interface TaskLog {
  id: string
  line: string
}

export interface RemoteVersion {
  version: string
  released_at: string | null
  /** 'github' = GitHub-only tag, installed by building from source. */
  source?: 'npm' | 'github' | null
}

export interface VersionIcons {
  chat: string | null
  platform: string | null
}

/** Exportable content flags for modpack export (default: all but extra_files on). */
export interface ExportContents {
  /** cordis.patch.yml patch layer, carried via overrides/. */
  patch?: boolean
  /** pnpm-lock.yaml (frozen install on import). */
  lockfile?: boolean
  /** pnpm-workspace.yaml. */
  workspace?: boolean
  /** Instance icon bundled as icon.png. */
  icon?: boolean
  /** Other user files in the profile, safety-filtered into overrides/. */
  extra_files?: boolean
  /** HOME-level AGENTS.md, shipped under home/ (issue #58). */
  agents_md?: boolean
  /** Selected on-disk skill entries under <home>/skills, shipped under home/skills/ (issue #58). */
  skills?: string[]
  presets?: boolean
  home_extra_files?: boolean
}

/** Modpack export overrides; unset fields fall back to profile-derived defaults. */
export interface ExportModpackInput {
  home_id: string
  profile: string
  instance_id?: string
  /** Full output file path chosen via a save dialog; `.dspack` is appended when missing. */
  out_file: string
  name?: string
  version?: string
  displayName?: string
  description?: string
  author?: string
  /** Content selection; unset exports the default set. */
  contents?: ExportContents
  dshVersion?: string
  dshVersions?: string[]
  selection?: PackforgeSelection
  plugins?: Record<string, PackforgePluginOverride>
}

/** A manifest-v4 files[] entry: heavy content downloaded on demand. */
export interface ModpackFileEntry {
  /** Destination path relative to the profile root. */
  path: string
  /** Lowercase hex sha256 of the file content. */
  sha256: string
  /** Exact byte size. */
  size: number
  /** Download mirrors, tried in order. */
  urls: string[]
}

/** Modpack manifest (v2/v3 legacy tgz, v4 inside .dspack); displayName/description may be a string or a locale map. */
export type PackforgeText = string | Record<string, string>

export interface PackforgePluginInfo {
  name?: PackforgeText
  desc?: PackforgeText
  icon?: string
  source?: { type: 'npm'; registry: string }
}

export type PackforgePluginOverride = Omit<PackforgePluginInfo, 'source'> & {
  version?: string
  source?: { type: 'npm'; registry: string } | null
}

export interface PackforgeProfileUnit {
  bundles: string[]
  dependencies: Record<string, string>
  patch?: string | null
  plugins?: Record<string, PackforgePluginInfo>
}

export type PackforgeResourceKind = 'path' | 'provider' | 'mcp' | 'skill'
export type PackforgeResourceGroup = 'paths' | 'providers' | 'mcp' | 'skills'
export type PackforgeSkillMode = 'embedded' | 'fixed' | 'track'

export interface PackforgeResourceSummary {
  id: string
  scope?: string
  name?: PackforgeText
  desc?: PackforgeText
  ref?: string
  commit?: string
  plugin?: string
}

export interface PackforgeResourceSelection {
  key: string
  id?: string
  scope?: string
  mode?: PackforgeSkillMode
  repository?: string
  subdir?: string
  ref?: string
  name?: PackforgeText
  desc?: PackforgeText
}

export type PackforgeSelection = Record<PackforgeResourceGroup, Array<string | PackforgeResourceSelection>>

export interface InspectPackforgeExportInput {
  home_id: string
  instance_id?: string
  profiles: string[]
  whole: boolean
  contents?: ExportContents
  profile_contents?: Record<string, ExportContents>
}

export interface PackforgeExportCandidate extends PackforgeResourceSummary {
  key: string
  notice?: string
  unsupported?: boolean
  source?: {
    repository?: string
    repo?: string
    subdir?: string
    ref?: string
    commit?: string
  }
}

export interface PackforgeExportChoices {
  candidates: Partial<Record<PackforgeResourceGroup, PackforgeExportCandidate[]>>
  units: Record<string, PackforgeProfileUnit>
  dsh_version?: string
  dsh_versions?: string[]
}

export interface ModpackManifest {
  manifestVersion: number
  /** v4: "profile"; v5 adds "dshhome" ("collection" reserved). */
  type?: string
  name: string
  displayName?: string | Record<string, string> | null
  version: string
  description?: string | Record<string, string> | null
  author?: string | null
  icon?: string | null
  dshVersion?: string | null
  dshVersions?: string[]
  profileName?: string | null
  bundles: string[]
  dependencies: Record<string, string>
  patch?: string | null
  /** v4: heavy content download manifest. */
  files?: ModpackFileEntry[]
  /** v5 dshhome form: default launch profile key. */
  defaultProfile?: string | null
  /** v5 dshhome form: profile name → unit (v4 contract minus profileName). */
  profiles?: Record<string, PackforgeProfileUnit> | null
  plugins?: Record<string, PackforgePluginInfo>
  resources?: Partial<Record<'path.json' | 'provider.json' | 'mcp.json' | 'skill.json', PackforgeResourceSummary[]>>
  /** v5 dshhome form: preset index entries (content ships under overrides/). */
  presets?: Record<string, { path?: string | null; description?: string | null }> | null
  /** v5 dshhome form: skill index entries. */
  skills?: { path: string; sha256?: string | null; size?: number | null; urls?: string[] }[] | null
  /** v5 dshhome form: global instructions file (default AGENTS.md). */
  instructions?: string | null
}

/** One entry of the PackForge modpack market index (issue #17). Lean entries
 * may omit every optional field; displayName/description are a string or a
 * `{locale: text}` map. */
export interface MarketModpack {
  id: string
  name: string
  version: string
  displayName?: string | Record<string, string> | null
  description?: string | Record<string, string> | null
  author?: string | null
  category?: string | null
  dshVersion?: string | null
  dshVersions?: string[]
  profileName?: string | null
  downloadUrl: string
  sha256?: string | null
  /** Byte size of the .dspack. */
  size?: number | null
  updatedAt?: string | null
  /** "profile" (single profile) or "dshhome" (whole-DSH_HOME snapshot). */
  type?: string | null
  profileCount?: number | null
  bundleCount?: number | null
  depCount?: number | null
  owner?: string | null
  repo?: string | null
}

/** One profile selected for a multi-profile (dshhome) export. */
export interface ExportProfileSpec {
  profile: string
  contents?: ExportContents
}

/** Multi-profile (manifest v5 dshhome) export input. */
export interface ExportDshhomeInput {
  home_id: string
  profiles: ExportProfileSpec[]
  /** Instance id, for dshVersion pinning and the icon. */
  instance_id?: string
  out_file: string
  name?: string
  version?: string
  displayName?: string
  description?: string
  author?: string
  /** Default launch profile; must be one of the selected profiles. */
  defaultProfile?: string
  /** Bundle the instance icon (default true). */
  icon?: boolean
  dshVersion?: string
  dshVersions?: string[]
  selection?: PackforgeSelection
  profilePlugins?: Record<string, Record<string, PackforgePluginOverride>>
  home_contents?: { agents_md: boolean; presets: boolean; extra_files: boolean }
}

export interface ImportModpackInput {
  source: string
  archive_id?: string
  force?: boolean
  instance_name?: string
  profile_name?: string
  /** Import into this existing instance instead of creating a new one. */
  existing_instance_id?: string
  /** Import a dshhome snapshot into this WSL distro (issue #49 G5); the pack
   * profile is materialized inside the distro and its dependencies are
   * installed there. Omit for a local Windows HOME. */
  wsl_distro?: string
}

export interface InspectPackforgeArchiveInput {
  source: string
  market_id?: string
  sha256?: string
  size?: number
}

export interface PackforgeArchive {
  archive_id: string
  manifest: ModpackManifest
  sha256: string
  size: number
  warnings: string[]
  icons?: Record<string, string>
}

export interface PackforgeInstallTarget {
  instance_id?: string
  instance_name?: string
  profile_name?: string
  wsl_distro?: string
  update?: boolean
  switch_version?: boolean
  previous_source?: string
  previous_sha256?: string
}

export interface PackforgeInstallTargetInput {
  archive_id: string
  target: PackforgeInstallTarget
}

export interface PackforgeInstallResource extends PackforgeResourceSummary {
  key: string
  kind: PackforgeResourceKind
  providerType?: string
  destination?: string
  endpoint?: string
  conflict?: boolean
  canReplace?: boolean
  notice?: string
  credentialRefs?: string[]
  missingCredentials?: string[]
  availableCredentials?: string[]
}

export interface PackforgeResourceList {
  items: PackforgeInstallResource[]
  version: string
  current_version?: string | null
  switch_required: boolean
  shared_home: boolean
  warnings: string[]
}

export type PackforgeInstallDecision = 'keep' | 'replace' | 'skip'

export interface PreviewPackforgeInstallInput extends PackforgeInstallTargetInput {
  decisions?: Record<string, PackforgeInstallDecision>
  credentials?: Record<string, Record<string, string>>
  confirmed_credentials?: Record<string, boolean>
}

export interface PackforgeInstallPlan {
  plan_id: string
  changes: { path: string; action: string; conflict?: boolean }[]
  conflicts: { path: string; shared?: boolean; fields?: { key: string; label: string }[] }[]
  unknown_base: boolean
}

export interface PackforgeInstallation {
  name: string
  version: string
  pack_type: 'profile' | 'dshhome'
  profile_name?: string | null
  market_id?: string | null
  sha256: string
}

/** Repo origin recorded for an installed skill. */
export interface SkillOrigin {
  repo: string
  commit: string
  tag?: string | null
}

export interface SkillInfo {
  name: string
  description: string
  /** "dir" bundle or flat "file". */
  kind: string
  /** On-disk entry name in the skills directory (may differ from the frontmatter name). */
  entry: string
  origin?: SkillOrigin | null
}

/** A skill discovered in a source repository (install picker). */
export interface RepoSkillInfo {
  name: string
  description: string
  /** Top-level path inside the repo; null when the repo root is the skill. */
  subpath?: string | null
}

/** A repo-sourced skill whose remote HEAD moved past the recorded commit. */
export interface SkillUpdateInfo {
  name: string
  current: string
  latest: string
}

// ---------------------------------------------------------------------------
// MCP servers (`@deepseek-ai/dsh-mcp-client` rows in cordis.patch.yml)
// ---------------------------------------------------------------------------

/** Transport selector, serialised exactly as dsh-mcp-client's `transport`. */
export type McpTransport = 'stdio' | 'streamable-http'

/** One ordered key/value row (request headers / env), like the env editor. */
export interface McpKv {
  key: string
  value: string
}

/** One editable MCP server: the loader row id plus its mcp-client config. */
export interface McpServer {
  /** Loader entry id (`mcp-<serverName>`), assigned by the backend; '' = new. */
  id: string
  /** Tool namespace `mcp__<serverName>__<rawName>`; [A-Za-z0-9_-]{1,32}. */
  serverName: string
  transport: McpTransport
  /** Streamable HTTP endpoint. */
  url: string
  /** Streamable HTTP request headers. */
  headers: McpKv[]
  /** stdio executable. */
  command: string
  /** stdio arguments, passed without shell interpolation. */
  args: string[]
  /** stdio extra environment variables. */
  env: McpKv[]
  /** stdio working directory ('' = inherit). */
  cwd: string
  /** false writes `disabled: true` on the loader row. */
  enabled: boolean
  /** Config keys the form does not surface (timeouts, reconnect), preserved. */
  extra: Record<string, unknown>
}

// ---------------------------------------------------------------------------
// Model providers (issue #89) — mirrors src-tauri/src/providers.rs
// ---------------------------------------------------------------------------

/** One model entry as the models form shows it. */
export interface ProviderModel {
  id: string
  name: string
  contextWindow: number | null
  maxTokens: number | null
}

/** One configured route: a `providers` key plus what the form edits. */
export interface ProviderRoute {
  /** The `providers` dictionary key — permanent, never renamed. */
  id: string
  displayName: string
  /** Credential reference; derived from the id when left empty. */
  apiKeyEnv: string
  api: string
  baseUrl: string
  /** True when the installed catalogue ships this provider. */
  catalog: boolean
  /** True for the synthetic DeepSeek card, which is credential-only. */
  official: boolean
  models: ProviderModel[]
  /** Route keys the form does not surface; they are kept as-is on save. */
  extraKeys: string[]
  /** Filled by list; ignored by save. */
  credential: CredentialInfo | null
}

/** A provider the installed catalogue can supply. */
export interface CatalogProvider {
  id: string
  name: string
  api: string
  baseUrl: string
  modelCount: number
  /** False for OAuth-only providers, which DSH does not list either. */
  apiKey: boolean
}

/** A model as the catalogue or a discovery response describes it. */
export interface CatalogModel {
  id: string
  name: string
  contextWindow: number | null
  maxTokens: number | null
  input: string[]
}

export interface ProviderCatalog {
  providers: CatalogProvider[]
  /** Set when part of the catalogue could not be read. */
  notice: string | null
}

/** Descriptor for one credential reference; never carries the secret. */
export interface CredentialInfo {
  configured: boolean
  /** "env" | "file" | "project-env" | "user-env"; null when unset. */
  source: string | null
  /** Only the "file" layer is writable through the launcher. */
  writable: boolean
  /** The instance's env overrides supply it, outranking the store. */
  overriddenByInstance: boolean
}

/** Input for model discovery; mirrors what the form currently holds. */
export interface DiscoverModelsInput {
  instanceId: string
  homeId: string
  profile: string | null
  /** Catalogue provider id when adding a built-in provider. */
  provider: string | null
  baseUrl: string
  api: string
  apiKey: string
  /** Route being edited, so a stored key can be reused. */
  routeId: string | null
}

export interface NewInstanceInput {
  name: string
  version_id: string
  home_id: string
  env_overrides: Record<string, string>
  default_profile: string | null
}

/** Input for duplicating an instance (new name + reuse/new DSH_HOME choice). */
export interface CopyInstanceInput {
  source_id: string
  name: string
  new_home: boolean
  /** Custom name for the newly created DSH_HOME (defaults to the instance name). */
  home_name?: string | null
}

// ---------------------------------------------------------------------------
// Plugin marketplace
// ---------------------------------------------------------------------------

export interface MarketPluginDescription {
  language: string
  content: string
}

export interface MarketPluginUrls {
  homepage?: string
  repository?: string
  issues?: string
}

export interface MarketPluginRelationship {
  kind: string // "dependency" | "incompatibility"
  id: string
  versions: string | string[]
}

/** Which catalog a market entry came from (serialised kebab-case). */
export type PluginSource = string

/** How a marketplace source is maintained. */
export type SourceKind = 'primary' | 'awesome' | 'dsh-get' | 'github-topic'

/** Trust tier of a marketplace entry: official > curated > aggregated > unverified. */
export type Confidence = 'official' | 'curated' | 'aggregated' | 'unverified'

/** One configurable plugin catalog source (issue #plugin-sources). */
export interface PluginSourceConfig {
  id: string
  url: string
  kind: SourceKind
  enabled: boolean
  confidence: Confidence
  order: number
}

/** 安装来源绑定精确版本，避免从展示地址重新推断包来源。 */
export type InstallSource =
  | { type: 'npm'; registry?: string | null }
  | { type: 'git'; url: string; commit: string; path?: string | null }

/** 官方索引保留每个版本的精确安装来源。 */
export interface IndexPlugin {
  title?: string | Record<string, string>
  icon?: string | null
  index_url: string
  versions: { version: string; publishTimestamp: number; source: InstallSource; engines?: { dsh?: string } }[]
}


/** 来源失败时显示原因，并说明是否仍在使用最近成功的数据。 */
export interface MarketSourceWarning {
  source_id: string
  error: string
  cached: boolean
}

/** 一次目录刷新的插件与来源警告，警告不受搜索条件影响。 */
export interface MarketResult {
  plugins: MarketPlugin[]
  warnings: MarketSourceWarning[]
}

export interface MarketPlugin {
  catalog?: IndexPlugin | null
  id: string
  /** 单语言名称，或按语言键给出的多语言名称。 */
  name: string | Record<string, string>
  description?: string | MarketPluginDescription[]
  support_versions?: unknown
  urls?: MarketPluginUrls
  relationship?: MarketPluginRelationship[]
  /** Absent on old payloads: treated as the primary dsh-plugins catalog. */
  source?: PluginSource
  /** Credibility tier of this entry; absent = unknown. */
  confidence?: Confidence
  /** Source ids this entry was found in. */
  sources?: string[]
  /** GitHub "owner/repo" hint used by the alpha channel. */
  repo?: string | null
  /** Free-form verification note (e.g. reviewer / date). */
  verification?: string | null
  /** Community-catalog extras. */
  category?: string
  stars?: number
  downloads?: number
}

export type PluginChannel = 'stable' | 'beta' | 'alpha'

export interface PluginVersionInfo {
  install_source?: InstallSource
  support_versions?: string
  version: string
  channel: PluginChannel
  label?: string
  /** ISO publish/commit time; absent when the source has no timestamp. */
  published_at?: string
  is_default: boolean
}

/** A page of versions; `has_more` enables infinite scrolling (alpha channel). */
export interface PluginVersionPage {
  versions: PluginVersionInfo[]
  has_more: boolean
}

export interface InstalledPlugin {
  id: string
  name?: Record<string, string>
  version?: string
  enabled: boolean
  cordis_id?: string
}

/** Update availability for one installed plugin (issue #27). */
export interface PluginUpdateInfo {
  id: string
  /** Resolved installed version (node_modules), or the cleaned npm spec. */
  current?: string
  /** Newest version matching the update channel; absent when unknown. */
  latest?: string
  has_update: boolean
  /** Plugin source that supplied the version; absent for the npm fallback. */
  source?: string | null
  /** Exact index install source, so Git updates pin the listed commit. */
  install_source?: InstallSource | null
  /** Channel the update task installs with, following the update preference. */
  channel: PluginChannel
}

export interface InstallPluginInput {
  installSource?: InstallSource
  scopedRegistryCatalog?: string
  pluginId: string
  version: string
  channel: PluginChannel
  instanceId: string
  profile: string
  /** GitHub repo hint for sources not in the static catalog (live/unverified). */
  repo?: string | null
}

export interface SetPluginsEnabledInput {
  instanceId: string
  profile: string
  pluginIds: string[]
  enabled: boolean
}

export interface UninstallPluginInput {
  instanceId: string
  profile: string
  pluginId: string
}

// ---------------------------------------------------------------------------
// Embedded terminal
// ---------------------------------------------------------------------------

/** Input for starting / restarting an instance's embedded terminal session. */
export interface StartTerminalInput {
  instanceId: string
  cols: number
  rows: number
}

/** Input for writing / resizing / closing a session. */
export interface TerminalIpcInput {
  instanceId: string
  /** For write: base64 of raw bytes to feed the PTY. */
  data?: string
  cols?: number
  rows?: number
}

/** Session state pushed to the frontend. */
export interface TerminalStatus {
  instanceId: string
  running: boolean
  exitCode: number | null
}

/** Raw PTY output pushed as `terminal://data`. */
export interface TerminalData {
  instanceId: string
  data: string
}

// ---------------------------------------------------------------------------
// TUI instance sessions (issue #31)
// ---------------------------------------------------------------------------

/** A profile plus its detected kind from `list_profile_infos`. */
export interface ProfileInfo {
  name: string
  /** "web" | "tui" | "other" */
  kind: 'web' | 'tui' | 'other'
}

/** Input for starting / resizing a TUI session. */
export interface TuiSessionInput {
  instanceId: string
  cols?: number
  rows?: number
}

/** Input for writing to a live TUI session. */
export interface TuiWriteInput {
  instanceId: string
  /** base64 of raw bytes to feed the PTY. */
  data: string
}

/** Raw PTY output pushed as `tui://data`. */
export interface TuiData {
  instanceId: string
  data: string
}

// ---------------------------------------------------------------------------
// Local environment scan / import (issue #31)
// ---------------------------------------------------------------------------

/** A profile found inside a scanned home. */
export interface ScannedProfile {
  name: string
  kind: 'web' | 'tui' | 'other'
}

/** A DSH_HOME discovered on the machine. */
export interface ScannedHome {
  path: string
  wsl?: string
  profiles: ScannedProfile[]
  already_known: boolean
}

/** Full scan report for the import wizard. */
export interface ScanReport {
  homes: ScannedHome[]
  env_dsh_home?: string
}

/** A user-picked local version directory, validated. */
export interface ScannedVersion {
  dir: string
  version: string
  /** "checkout" | "npm" */
  layout: 'checkout' | 'npm'
  /** The CLI entry exists (unbuilt checkouts are importable but not launchable). */
  ready: boolean
  already_known: boolean
}

export interface ImportHomeInput {
  path: string
  wsl?: string
  profiles: string[]
}

export interface ImportScannedInput {
  homes: ImportHomeInput[]
  versions: { dir: string }[]
  /** Version directory picked as the default for newly created instances (issue #39). */
  preferredVersionDir?: string | null
}

/** One import item's outcome; the wizard renders these line by line. */
export interface ImportItem {
  kind: 'home' | 'version' | 'instance'
  name: string
  status: 'added' | 'skipped' | 'failed'
  /** Reason for skipped/failed items. */
  reason?: string | null
}

export interface ImportReport {
  homes_added: number
  versions_added: number
  instances_added: number
  skipped_known: number
  /** Per-item breakdown of the import. */
  items: ImportItem[]
}

/** An instance running outside the launcher (pinned port answers, not tracked). */
export interface ExternalStatus {
  id: string
  name: string
  port: number
  profile: string | null
}

/** Data-directory resolution info (issue #43). */
export interface DataDirInfo {
  path: string
  /** "env" | "pointer" | "default" */
  source: string
  /** Non-empty when the launcher fell back to the default directory. */
  notice: string | null
}
