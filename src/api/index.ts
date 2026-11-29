// API layer: talks to the Tauri backend via invoke when running inside the
// desktop shell, and falls back to a localStorage-backed mock in a plain
// browser so the UI can be previewed without the Rust side.

import semver from 'semver'
import { validNetworkRanges } from '@/utils/network-ranges'
import newsPreview from '@/assets/news-preview.md?raw'
import launcherIcon from '@/assets/launcher-orca.svg'
import { defaultBrowserSettings } from './types'
import type {
  BrowserOverrides,
  BrowserSettings,
  ProxyPasswordScope,
  CopyInstanceInput,
  CuaRelease,
  CuaSettings,
  WebAccess,
  WebInterface,
  DoctorReport,
  CompatibilityReport,
  DshHome,
  DshInstance,
  DshVersion,
  ExportModpackInput,
  ExportDshhomeInput,
  HomeLinkInfo,
  HomeLinkSuggestion,
  ImportModpackInput,
  InspectPackforgeArchiveInput,
  InspectPackforgeExportInput,
  InstallPluginInput,
  InstalledPlugin,
  InstanceStatus,
  LauncherSettings,
  LauncherUpdateInfo,
  MarketPlugin,
  MarketResult,
  MarketModpack,
  McpServer,
  ModpackManifest,
  PackforgeArchive,
  PackforgeExportChoices,
  PackforgeInstallation,
  PackforgeInstallPlan,
  PackforgeInstallTargetInput,
  PackforgeResourceList,
  PreviewPackforgeInstallInput,
  NewInstanceInput,
  RepoSkillInfo,
  SkillInfo,
  SkillUpdateInfo,
  PluginChannel,
  PluginSourceConfig,
  PluginUpdateInfo,
  PluginVersionPage,
  ProfileInfo,
  RemoteVersion,
  VersionIcons,
  RuntimeStatus,
  ScanReport,
  ScannedVersion,
  SetPluginsEnabledInput,
  StartTerminalInput,
  TaskInfo,
  TaskLog,
  TaskProgress,
  TerminalData,
  TerminalIpcInput,
  TerminalStatus,
  TuiData,
  TuiSessionInput,
  TuiWriteInput,
  UninstallPluginInput,
  ImportScannedInput,
  ImportReport,
  ExternalStatus,
  DataDirInfo,
  EarlyLoadingContext,
  EarlyLoadingProgress,
  LaunchStage,
  CatalogModel,
  CatalogProvider,
  DiscoverModelsInput,
  ProviderCatalog,
  ProviderRoute,
} from './types'

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

// ---------------------------------------------------------------------------
// Mock backend (browser preview)
// ---------------------------------------------------------------------------

const MOCK_KEY = 'dsh-launcher.mock.v1'
const MOCK_CUA_ROOT = 'C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher\\cua'
const MOCK_CUA_VERSIONS = ['0.2.4-beta.1', '0.2.3', '0.2.3-alpha.2']

/** Issue #51 whitelist (mirrors src-tauri/src/links.rs REDIRECTABLE). */
const MOCK_LINK_KINDS: Record<string, boolean> = {
  sessions: true,
  skills: true,
  attachments: true,
  storages: true,
  'AGENTS.md': false,
  'settings.yaml': false,
  '.credentials.yaml': false,
  'cordis.patch.yml': false,
}

interface MockDb {
  cua: { settings: CuaSettings; installed: string[] }
  homes: DshHome[]
  versions: DshVersion[]
  instances: DshInstance[]
  settings: LauncherSettings
  running: Record<string, InstanceStatus>
  /** MCP servers per scope key `<homeId>::<profile|__global__>`. */
  mcp: Record<string, McpServer[]>
  /** Model provider routes per scope key (issue #89). */
  providers: Record<string, ProviderRoute[]>
  /** Mock credential store: reference name -> "configured" marker only. */
  credentials: Record<string, boolean>
}

function seedDb(): MockDb {
  return {
    cua: {
      settings: { auto_complete: true, root: MOCK_CUA_ROOT, default_root: MOCK_CUA_ROOT, target: 'win-x64' },
      installed: [],
    },
    homes: [
      { id: 'h-default', name: '默认 DSH_HOME', path: 'C:\\Users\\Administrator\\.dsh' },
      { id: 'h-lab', name: '实验室环境', path: 'D:\\dsh-homes\\lab' },
    ],
    versions: [
      { id: 'v-rc6', version: '0.1.0-rc.6', dir: 'C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher\\versions\\0.1.0-rc.6' },
      { id: 'v-rc5', version: '0.1.0-rc.5', dir: 'C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher\\versions\\0.1.0-rc.5' },
    ],
    instances: [
      {
        id: 'i-main',
        name: '主实例',
        version_id: 'v-rc6',
        home_id: 'h-default',
        env_overrides: { DSH_TELEMETRY_DISABLED: '1' },
        default_profile: 'web',
        last_profile: 'web',
      },
      {
        id: 'i-exp',
        name: '实验实例',
        version_id: 'v-rc5',
        home_id: 'h-lab',
        env_overrides: {},
        default_profile: null,
        last_profile: null,
      },
    ],
    settings: {
      locale: 'zh-CN',
      minimize_to_tray: true,
      autostart: false,
      last_instance_id: 'i-main',
      news_enabled: true,
      news_source: 'https://dsh-plug.in/api/news.md',
      theme: 'system',
      log_level: 'info',
      skill_repos: ['https://github.com/Gu-ZT/skills'],
      plugin_sources: [
        { id: 'dsh-plugins', url: 'https://github.com/dsh-plugins/registry', kind: 'primary', enabled: true, confidence: 'official', order: 0 },
        { id: 'awesome-dsh-plugin', url: 'https://github.com/awesome-dsh-plugin/awesome-dsh-plugin', kind: 'awesome', enabled: true, confidence: 'curated', order: 1 },
        { id: 'dshget', url: 'https://github.com/dshget/plugins', kind: 'dsh-get', enabled: true, confidence: 'aggregated', order: 2 },
        { id: 'github-topic', url: '', kind: 'github-topic', enabled: false, confidence: 'unverified', order: 3 },
      ],
      plugin_update_channel: 'release',
      proxy_enabled: false,
      proxy_username: '',
      browser: defaultBrowserSettings(),
      proxy_url: 'http://127.0.0.1',
      proxy_port: 7890,
      no_proxy: '127.0.0.1,localhost,::1',
      proxy_apply_dsh: false,
      auto_open_on_launch: true,
      hide_launcher_on_window_open: false,
      per_instance_tray: true,
      notification_system: true,
      notification_sound: true,
      notification_tray: true,
      last_link_root: null,
      update_channel: 'dev',
      update_suppressed: [],
      silent_autostart: false,
      autostart_instances: [],
      autostart_open_windows: true,
    },
    running: {},
    mcp: {},
    providers: {},
    credentials: {},
  }
}

function loadDb(): MockDb {
  try {
    const raw = localStorage.getItem(MOCK_KEY)
    if (raw) {
      const db = JSON.parse(raw) as MockDb
      db.cua ??= seedDb().cua
      // Backfill fields added after the mock db was persisted.
      db.settings.news_enabled ??= true
      db.settings.log_level = db.settings.log_level ?? 'info'
      db.settings.proxy_enabled = db.settings.proxy_enabled ?? false
      db.settings.proxy_username ??= ''
      db.settings.browser ??= defaultBrowserSettings()
      db.settings.proxy_url = db.settings.proxy_url ?? 'http://127.0.0.1'
      db.settings.proxy_port = db.settings.proxy_port ?? 7890
      db.settings.no_proxy = db.settings.no_proxy ?? '127.0.0.1,localhost,::1'
      db.settings.proxy_apply_dsh = db.settings.proxy_apply_dsh ?? false
      db.settings.auto_open_on_launch = db.settings.auto_open_on_launch ?? true
      db.settings.hide_launcher_on_window_open = db.settings.hide_launcher_on_window_open ?? false
      db.settings.last_link_root = db.settings.last_link_root ?? null
      db.settings.plugin_sources = db.settings.plugin_sources ?? seedDb().settings.plugin_sources
      db.settings.plugin_update_channel = db.settings.plugin_update_channel ?? 'release'
      db.settings.update_channel = db.settings.update_channel ?? 'dev'
      db.settings.update_suppressed = db.settings.update_suppressed ?? []
      db.settings.silent_autostart = db.settings.silent_autostart ?? false
      db.settings.autostart_instances = db.settings.autostart_instances ?? []
      db.settings.autostart_open_windows = db.settings.autostart_open_windows ?? true
      db.mcp = db.mcp ?? {}
      db.providers = db.providers ?? {}
      db.credentials = db.credentials ?? {}
      db.homes.forEach((h) => {
        h.links = h.links ?? {}
      })
      return db
    }
  } catch {
    // fall through to seed
  }
  const db = seedDb()
  localStorage.setItem(MOCK_KEY, JSON.stringify(db))
  return db
}

function saveDb(db: MockDb) {
  localStorage.setItem(MOCK_KEY, JSON.stringify(db))
}

function mockCompleteCua(db: MockDb, task: TaskInfo) {
  if (!db.cua.settings.auto_complete || !db.cua.settings.target || !semver.valid(task.version)
    || semver.lt(task.version, '0.2.3-alpha.2') || db.cua.installed.includes(task.version)) {
    return
  }
  if (MOCK_CUA_VERSIONS.includes(task.version)) {
    db.cua.installed.push(task.version)
  } else {
    task.message = `DSH ${task.version} 的 CUA 助手未补全：没有匹配的发布包`
    const line = `警告：${task.message}`
    task.logs.push(line)
    emitTaskLog({ id: task.id, line })
  }
}

function uuid(): string {
  return 'xxxxxxxx-xxxx-4xxx'.replace(/x/g, () => ((Math.random() * 16) | 0).toString(16))
}

/** Mock scope key for MCP servers: the HOME plus the profile (or global). */
function mcpScopeKey(args?: Record<string, unknown>): string {
  const profile = (args?.profile as string | null | undefined) ?? '__global__'
  return `${String(args?.homeId ?? '')}::${profile}`
}

/** Same shape as `mcpScopeKey`, for model provider routes (issue #89). */
function providerScopeKey(args?: Record<string, unknown>): string {
  return mcpScopeKey(args)
}

/** Catalogue shown by the browser preview; mirrors pi-ai's built-in list. */
const MOCK_CATALOG: CatalogProvider[] = [
  { id: 'anthropic', name: 'Anthropic', api: 'anthropic-messages', baseUrl: 'https://api.anthropic.com', modelCount: 9, apiKey: true },
  { id: 'deepseek', name: 'DeepSeek', api: 'openai-completions', baseUrl: 'https://api.deepseek.com', modelCount: 4, apiKey: true },
  { id: 'moonshotai', name: 'Moonshot AI', api: 'openai-completions', baseUrl: 'https://api.moonshot.ai/v1', modelCount: 6, apiKey: true },
  { id: 'openai', name: 'OpenAI', api: 'openai-responses', baseUrl: 'https://api.openai.com/v1', modelCount: 25, apiKey: true },
  { id: 'openrouter', name: 'OpenRouter', api: 'openai-completions', baseUrl: 'https://openrouter.ai/api/v1', modelCount: 320, apiKey: true },
  { id: 'zai', name: 'Z.AI', api: 'openai-completions', baseUrl: 'https://api.z.ai/api/coding/paas/v4', modelCount: 5, apiKey: true },
  // OAuth-only, so DSH does not list it and neither does the launcher.
  { id: 'openai-codex', name: 'OpenAI Codex', api: 'openai-codex-responses', baseUrl: 'https://chatgpt.com/backend-api', modelCount: 3, apiKey: false },
]

// Simple event emitter used by the mock to mimic Tauri events.
type Listener<T> = (payload: T) => void
const mockLaunches = new Map<string, string>()
const statusListeners = new Set<Listener<InstanceStatus>>()
const taskProgressListeners = new Set<Listener<TaskProgress>>()
const taskLogListeners = new Set<Listener<TaskLog>>()
const terminalDataListeners = new Set<Listener<TerminalData>>()
const terminalStatusListeners = new Set<Listener<TerminalStatus>>()

function emitStatus(s: InstanceStatus) {
  statusListeners.forEach((fn) => fn(s))
}
function emitTaskProgress(p: TaskProgress) {
  taskProgressListeners.forEach((fn) => fn(p))
}
function emitTaskLog(l: TaskLog) {
  taskLogListeners.forEach((fn) => fn(l))
}

// Mock task storage (runtime only, like the real backend).
const mockTasks = new Map<string, TaskInfo>()
// Mock profiles created at runtime per home id.
const mockProfiles: Record<string, string[]> = {}

function mockNewId(prefix: string): string {
  return `${prefix}-${uuid()}`
}

// ---------------------------------------------------------------------------
// Tauri invoke wrapper
// ---------------------------------------------------------------------------

async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (isTauri) {
    const { invoke } = await import('@tauri-apps/api/core')
    return invoke<T>(cmd, args)
  }
  return mockCall<T>(cmd, args)
}

async function mockCall<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const db = loadDb()
  function fail(msg: string): never {
    throw new Error(msg)
  }

  /** The DeepSeek synthetic card, exactly what the real backend prepends. */
  const mockDeepseekCard: ProviderRoute = {
    id: 'deepseek-official',
    displayName: 'DeepSeek',
    apiKeyEnv: 'DEEPSEEK_API_KEY',
    api: '',
    baseUrl: 'https://api.deepseek.com/anthropic',
    catalog: false,
    official: true,
    models: [],
    extraKeys: [],
    credential: null,
  }
  /** Attaches credential descriptors and prepends the DeepSeek card, so every
   * provider command resolves to the same shape the real backend re-reads. */
  function mockProviderRoutes(list: ProviderRoute[]): ProviderRoute[] {
    const withCredential = (r: ProviderRoute): ProviderRoute => {
      const ref = r.apiKeyEnv || `${r.id.toUpperCase().replace(/[^A-Z0-9]+/g, '_')}_API_KEY`
      const key = r.official ? 'DEEPSEEK_API_KEY' : ref
      return {
        ...r,
        credential: {
          configured: !!db.credentials[key],
          source: db.credentials[key] ? 'file' : null,
          writable: true,
          overriddenByInstance: false,
        },
      }
    }
    return [withCredential(mockDeepseekCard), ...list.map(withCredential)]
  }

  switch (cmd) {
    case 'list_wsl_distros':
      return ['Ubuntu'] as T
    case 'start_create_wsl_instance_task': {
      const input = (args?.input ?? {}) as { name?: string; version?: string; distro?: string }
      const name = String(input.name ?? '').trim()
      const version = String(input.version ?? '').trim()
      const distro = String(input.distro ?? '').trim()
      if (!name) fail('实例名称不能为空')
      if (!version || !distro) fail('版本与 WSL 发行版不能为空')
      if (db.instances.some((i) => i.name === name)) fail('同名实例已存在')

      const task: TaskInfo = {
        id: mockNewId('t'),
        kind: 'create-instance',
        label: `在 WSL（${distro}）中创建实例「${name}」（DSH ${version}）`,
        version,
        state: 'running',
        percent: 0,
        created_at: Date.now(),
        message: null,
        instance_id: null,
        instance_name: name,
        logs: [],
      }
      mockTasks.set(task.id, task)
      emitTaskProgress({ id: task.id, state: 'running', percent: 0, message: null, instance_id: null })

      // Simulate WSL provisioning: node → pnpm → version install → template.
      const fakeLogs = [
        '正在查询 Node.js 最新 LTS 版本…',
        `正在为 WSL（${distro}）安装 Node.js v22.14.0…`,
        'WSL Node.js v22.14.0 安装完成',
        `pnpm install（WSL） added 213 packages in 2s`,
        'WSL web profile 模板 __temp__ 已创建',
      ]
      let step = 0
      const timer = setInterval(() => {
        const t = mockTasks.get(task.id)
        if (!t || t.state !== 'running') {
          clearInterval(timer)
          return
        }
        if (step < fakeLogs.length) {
          const line = fakeLogs[step]
          t.logs.push(line)
          t.percent = Math.min(95, t.percent + 18)
          emitTaskLog({ id: task.id, line })
          emitTaskProgress({ id: task.id, state: 'running', percent: t.percent, message: null, instance_id: null })
          step += 1
          return
        }
        clearInterval(timer)
        const cur = loadDb()
        const safe = name.replace(/[^\w一-龥.-]+/g, '_')
        const homePath = `/home/user/.dsh-launcher/homes/${safe}`
        let home = cur.homes.find((h) => h.path === homePath && h.wsl === distro)
        if (!home) {
          home = { id: mockNewId('h'), name, path: homePath, wsl: distro }
          cur.homes.push(home)
        }
        let ver = cur.versions.find((v) => v.version === version && v.wsl === distro)
        if (!ver) {
          ver = {
            id: mockNewId('v'),
            version,
            dir: `/home/user/.dsh-launcher/versions/${version}`,
            wsl: distro,
          }
          cur.versions.push(ver)
        }
        const inst: DshInstance = {
          id: mockNewId('i'),
          name,
          version_id: ver.id,
          home_id: home.id,
          env_overrides: {},
          default_profile: 'web',
          last_profile: null,
          icon: null,
          port: null,
        }
        cur.instances.push(inst)
        saveDb(cur)
        t.state = 'done'
        t.percent = 100
        t.instance_id = inst.id
        emitTaskProgress({ id: t.id, state: 'done', percent: 100, message: null, instance_id: inst.id })
      }, 700)
      return task.id as T
    }
    case 'list_homes':
      return db.homes as T
    // Issue #51 (mock): storage redirection backed by home.links.
    case 'list_home_links': {
      const home = db.homes.find((h) => h.id === String(args?.homeId))
      if (!home) fail('DSH_HOME 不存在')
      const links = home.links ?? {}
      return Object.entries(MOCK_LINK_KINDS).map(([entry, is_dir]) => ({
        entry,
        is_dir,
        target: links[entry] ?? '',
        active: !!links[entry],
      })) as T
    }
    case 'set_home_link': {
      const home = db.homes.find((h) => h.id === String(args?.homeId))
      if (!home) fail('DSH_HOME 不存在')
      const entry = String(args?.entry ?? '')
      if (!(entry in MOCK_LINK_KINDS)) fail(`不支持重定向的条目: ${entry}`)
      const target = String(args?.target ?? '')
      home.links = { ...(home.links ?? {}), [entry]: target }
      // Mirror links.rs::record_link: remember the parent directory so the
      // "last used" preset appears on the next dialog (issue #65 D2).
      const idx = Math.max(target.lastIndexOf('\\'), target.lastIndexOf('/'))
      if (idx > 0) db.settings.last_link_root = target.slice(0, idx)
      saveDb(db)
      return undefined as T
    }
    case 'clear_home_link': {
      const home = db.homes.find((h) => h.id === String(args?.homeId))
      if (!home) fail('DSH_HOME 不存在')
      if (home.links) delete home.links[String(args?.entry ?? '')]
      saveDb(db)
      return undefined as T
    }
    // Issue #65 (mock): mirrors links.rs::suggest_home_link_targets — a
    // read-only candidate list, fixed so the browser preview stays clickable.
    case 'suggest_home_link_targets': {
      const home = db.homes.find((h) => h.id === String(args?.homeId))
      if (!home) fail('DSH_HOME 不存在')
      const entry = String(args?.entry ?? '')
      if (!(entry in MOCK_LINK_KINDS)) fail(`不支持重定向的条目: ${entry}`)
      const appData = 'C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher'
      const drive = /^([A-Za-z]):/.exec(home.path)?.[1] ?? 'C'
      const candidates = [
        { id: 'launcher-data', label_key: 'storagePresetLauncherData', path: `${appData}\\dsh-data` },
        { id: 'same-drive', label_key: 'storagePresetSameDrive', path: `${drive}:\\dsh-data` },
        {
          id: 'last-used',
          label_key: 'storagePresetLastUsed',
          path: (db.settings.last_link_root ?? '').trim(),
        },
      ]
      const seen = new Set<string>()
      // The mock has no filesystem, so `exists` is a fixed preview value per
      // candidate rather than a real probe. The values mirror the usual real
      // state: `<data>/dsh-data` and `<drive>:\dsh-data` are not created yet on
      // a first run (the backend's `create_dir_all` makes them on submit), while
      // `last-used` was redirected into before, so it does exist. Every
      // candidate is still rendered, so both UI branches stay reachable.
      const mockExists: Record<string, boolean> = {
        'launcher-data': false,
        'same-drive': false,
        'last-used': true,
      }
      const out = candidates
        .filter((c) => c.path)
        .filter((c) => {
          const key = c.path.toLowerCase()
          if (seen.has(key)) return false
          seen.add(key)
          return true
        })
        .map((c) => ({
          ...c,
          exists: mockExists[c.id] ?? false,
        }))
      return out as T
    }
    case 'default_dedicated_home_path': {
      const name = String(args?.name ?? 'instance')
      const safe = name.replace(/[^\w一-龥.-]+/g, '_')
      return `C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher\\homes\\${safe}` as T
    }
    case 'create_home': {
      const name = String(args?.name ?? '').trim()
      const path = String(args?.path ?? '').trim()
      if (!name || !path) fail('名称与路径不能为空')
      const home: DshHome = { id: `h-${uuid()}`, name, path }
      db.homes.push(home)
      saveDb(db)
      return home as T
    }
    case 'remove_home': {
      const id = String(args?.id)
      if (db.instances.some((i) => i.home_id === id)) fail('该 DSH_HOME 仍被实例引用，无法删除')
      db.homes = db.homes.filter((h) => h.id !== id)
      saveDb(db)
      return undefined as T
    }
    case 'list_versions':
      return db.versions as T
    case 'load_version_icons':
      return {
        chat: 'https://fe-static.deepseek.com/chat/favicon.svg',
        platform: 'https://fe-static.deepseek.com/platform/favicon.svg',
      } as T
    case 'fetch_available_versions':
      return [
        { version: '0.2.3', released_at: '2026-11-24T00:00:00Z' },
        { version: '0.1.2-alpha.1', released_at: '2026-10-01T08:00:00Z', source: 'github' },
        { version: '0.1.0-rc.6', released_at: '2026-08-01T12:00:00Z' },
        { version: '0.1.0-rc.5', released_at: '2026-07-15T09:30:00Z' },
        { version: '0.1.0-rc.4', released_at: '2026-07-01T10:00:00Z' },
        { version: '0.1.0-rc.3', released_at: '2026-06-15T08:00:00Z' },
      ] as T
    case 'start_download_version_task': {
      const version = String(args?.version ?? '').trim()
      if (!semver.valid(version) || version.startsWith('v')) {
        fail('版本号无效')
      }
      if (db.versions.some((v) => v.version === version && !v.wsl)) {
        fail(`本地已安装 DSH ${version}`)
      }
      if ([...mockTasks.values()].some((task) =>
        task.kind === 'download-version' && task.version === version &&
        (task.state === 'running' || task.state === 'queued'),
      )) {
        fail(`DSH ${version} 的下载任务已在进行中`)
      }

      const task: TaskInfo = {
        id: mockNewId('t'),
        kind: 'download-version',
        label: `下载 DSH ${version}`,
        version,
        state: 'running',
        percent: 0,
        created_at: Date.now(),
        message: null,
        instance_id: null,
        instance_name: null,
        logs: [],
      }
      mockTasks.set(task.id, task)
      emitTaskProgress({ id: task.id, state: 'running', percent: 0, message: null, instance_id: null })

      const timer = setInterval(() => {
        if (task.state !== 'running') {
          clearInterval(timer)
          return
        }
        if (task.percent === 0) {
          const line = `正在下载安装 DSH ${version}…`
          task.logs.push(line)
          task.percent = 50
          emitTaskLog({ id: task.id, line })
          emitTaskProgress({ id: task.id, state: 'running', percent: task.percent, message: null, instance_id: null })
          return
        }
        clearInterval(timer)
        const current = loadDb()
        if (!current.versions.some((v) => v.version === version && !v.wsl)) {
          current.versions.push({
            id: mockNewId('v'),
            version,
            dir: `C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher\\versions\\${version}`,
            wsl: null,
          })
          mockCompleteCua(current, task)
          saveDb(current)
        }
        task.state = 'done'
        task.percent = 100
        emitTaskProgress({ id: task.id, state: 'done', percent: 100, message: task.message, instance_id: null })
      }, 600)
      return task.id as T
    }
    case 'start_repair_version_task': {
      const versionId = String(args?.version_id ?? '')
      const version = db.versions.find((v) => v.id === versionId) ?? fail('版本不存在')
      if ([...mockTasks.values()].some((task) => task.kind === 'repair-version' &&
        task.version_id === versionId && (task.state === 'running' || task.state === 'queued'))) {
        fail(`DSH ${version.version} 的补全任务已在进行中`)
      }
      const task: TaskInfo = {
        id: mockNewId('t'), kind: 'repair-version', label: `补全 DSH ${version.version} 文件`,
        version: version.version, version_id: versionId, state: 'running', percent: 0,
        created_at: Date.now(), message: null, instance_id: null, instance_name: null, logs: [],
      }
      mockTasks.set(task.id, task)
      emitTaskProgress({ id: task.id, state: 'running', percent: 0, message: null, instance_id: null })
      setTimeout(() => {
        if (task.state !== 'running') return
        const line = 'pnpm install: done'
        task.logs.push(line)
        emitTaskLog({ id: task.id, line })
        if (!version.wsl) {
          const current = loadDb()
          mockCompleteCua(current, task)
          saveDb(current)
        }
        task.state = 'done'
        task.percent = 100
        emitTaskProgress({ id: task.id, state: 'done', percent: 100, message: task.message, instance_id: null })
      }, 1400)
      return task.id as T
    }
    case 'start_create_instance_task': {
      const name = String(args?.name ?? '').trim()
      const version = String(args?.version ?? '').trim()
      const dedicated = Boolean(args?.dedicated)
      const homeIdArg = args?.home_id as string | null
      const dedicatedHomeName = (args?.dedicated_home_name as string | null)?.trim() || name
      if (!name) fail('实例名称不能为空')
      if (!version) fail('版本号不能为空')
      if (db.instances.some((i) => i.name === name)) fail('同名实例已存在')
      if ([...mockTasks.values()].some((t) => t.state === 'running' && t.instance_name === name)) {
        fail('同名实例的下载任务已在进行中')
      }

      // Dedicated HOME is only materialized when the task finishes, mirroring
      // the real backend's placeholder semantics.
      let dedicatedPath: string | null = null
      if (dedicated) {
        const safe = dedicatedHomeName.replace(/[^\w一-龥.-]+/g, '_')
        dedicatedPath = `C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher\\homes\\${safe}`
      }
      if (!dedicated && (!homeIdArg || !db.homes.some((h) => h.id === homeIdArg))) {
        fail('请选择 DSH_HOME')
      }

      const task: TaskInfo = {
        id: mockNewId('t'),
        kind: 'create-instance',
        label: `下载 DSH ${version} 并创建实例「${name}」`,
        version,
        state: 'running',
        percent: 0,
        created_at: Date.now(),
        message: null,
        instance_id: null,
        instance_name: name,
        logs: [],
      }
      mockTasks.set(task.id, task)
      emitTaskProgress({ id: task.id, state: 'running', percent: 0, message: null, instance_id: null })

      // Simulate npm --loglevel=http download + install + instance creation.
      const fakeLogs = [
        `npm http fetch GET 200 https://registry.npmjs.org/@deepseek-ai%2fdsh 120ms`,
        `npm http fetch GET 200 https://registry.npmjs.org/@deepseek-ai/dsh/-/dsh-${version}.tgz 480ms`,
        `npm info ok`,
        `added 213 packages in 2s`,
      ]
      let step = 0
      const timer = setInterval(() => {
        const t = mockTasks.get(task.id)
        if (!t || t.state !== 'running') {
          clearInterval(timer)
          return
        }
        if (step < fakeLogs.length) {
          const line = fakeLogs[step]
          t.logs.push(line)
          t.percent = Math.min(95, t.percent + 20)
          emitTaskLog({ id: task.id, line })
          emitTaskProgress({ id: task.id, state: 'running', percent: t.percent, message: null, instance_id: null })
          step += 1
          return
        }
        clearInterval(timer)
        const cur = loadDb()
        // Resolve the HOME now (dedicated HOME is created at completion time).
        let resolvedHomeId = homeIdArg
        if (dedicated && dedicatedPath) {
          const existing = cur.homes.find(
            (h) => h.path.replace(/\\/g, '/').toLowerCase() === dedicatedPath!.replace(/\\/g, '/').toLowerCase(),
          )
          if (existing) {
            resolvedHomeId = existing.id
          } else {
            const home: DshHome = { id: mockNewId('h'), name: dedicatedHomeName, path: dedicatedPath! }
            cur.homes.push(home)
            resolvedHomeId = home.id
          }
        }
        // Install version record if missing.
        let ver = cur.versions.find((v) => v.version === version)
        if (!ver) {
          ver = {
            id: mockNewId('v'),
            version,
            dir: `C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher\\versions\\${version}`,
          }
          cur.versions.push(ver)
          mockCompleteCua(cur, task)
        }
        const inst: DshInstance = {
          id: mockNewId('i'),
          name,
          version_id: ver.id,
          home_id: resolvedHomeId!,
          env_overrides: {},
          default_profile: null,
          last_profile: null,
        }
        cur.instances.push(inst)
        saveDb(cur)
        const doneTask = mockTasks.get(task.id)
        if (doneTask) {
          doneTask.state = 'done'
          doneTask.percent = 100
          doneTask.instance_id = inst.id
        }
        emitTaskProgress({ id: task.id, state: 'done', percent: 100, message: null, instance_id: inst.id })
      }, 600)

      return task.id as T
    }
    case 'get_runtime_status': {
      // Browser preview: assume Node + pnpm are available so the UI is usable.
      const mockRuntime: RuntimeStatus = {
        node: { installed: true, version: 'v22.14.0', path: null },
        pnpm: { installed: true, version: '9.15.4', path: null },
        managed_node_broken: false,
      }
      return mockRuntime as T
    }
    case 'start_install_node_task':
      return 'task-mock-node' as T
    case 'list_tasks':
      return [...mockTasks.values()]
        .sort((a, b) => b.created_at - a.created_at)
        .map((task) => ({ ...task, logs: [...task.logs] })) as T
    case 'remove_task': {
      const id = String(args?.id)
      const t = mockTasks.get(id)
      if (!t) fail('任务不存在')
      if (t.state === 'running' || t.state === 'queued') fail('任务仍在运行或排队中，请先取消')
      mockTasks.delete(id)
      return undefined as T
    }
    case 'cancel_task': {
      const id = String(args?.id)
      const t = mockTasks.get(id)
      if (!t) fail('任务不存在')
      t.state = 'cancelled'
      t.message = '已取消'
      emitTaskProgress({ id, state: 'cancelled', percent: t.percent, message: '已取消', instance_id: null })
      return undefined as T
    }
    case 'remove_version': {
      const id = String(args?.id)
      if (db.instances.some((i) => i.version_id === id)) fail('该版本仍被实例引用，无法删除')
      db.versions = db.versions.filter((v) => v.id !== id)
      saveDb(db)
      return undefined as T
    }
    case 'list_instances':
      return db.instances as T
    case 'create_instance': {
      const input = args?.input as NewInstanceInput
      if (db.instances.some((i) => i.name === input.name)) fail('同名实例已存在')
      const inst: DshInstance = {
        id: `i-${uuid()}`,
        name: input.name,
        version_id: input.version_id,
        home_id: input.home_id,
        env_overrides: input.env_overrides ?? {},
        default_profile: input.default_profile ?? null,
        last_profile: null,
      }
      db.instances.push(inst)
      saveDb(db)
      return inst as T
    }
    case 'update_instance': {
      const input = args?.input as DshInstance
      if (db.instances.some((i) => i.name === input.name && i.id !== input.id)) fail('同名实例已存在')
      const current = db.instances.find((i) => i.id === input.id)
      if (!current) fail('实例不存在')
      input.web_access = current.web_access
      input.port = current.port
      db.instances = db.instances.map((i) => (i.id === input.id ? input : i))
      saveDb(db)
      return input as T
    }
    case 'list_web_interfaces':
      return [{ name: 'Ethernet', address: '192.168.1.10', subnet: '192.168.1.0/24' },
        { name: 'Ethernet', address: 'fd00::10', subnet: 'fd00::/64' }] as T
    case 'set_instance_web_access': {
      const inst = db.instances.find((i) => i.id === args?.instance_id)
      if (!inst) fail('实例不存在')
      const access = args?.access as WebAccess
      const port = args?.port as number | null
      if (port !== null && (!Number.isInteger(port) || port < 1 || port > 65535)) { fail('固定端口无效') }
      if (access.mode === 'proxy' && !port) { fail('反向代理需要固定端口') }
      if (access.tls && [access.tls.cert, access.tls.key].some((p) => !/^(?:\/|[a-z]:[\\/]|\\\\)/i.test(p) || /-----BEGIN|[\u0000-\u001f\u007f]/.test(p))) {
        fail('证书和私钥需要填写绝对路径')
      }
      if (access.mode === 'lan' && !validNetworkRanges(access.networks)) {
        fail('局域网白名单必须包含有效网段，不能覆盖整个地址族')
      }
      if (access.mode === 'proxy') {
        const raw = access.public_url ?? ''
        if (!/^https?:\/\/[^/]+/i.test(raw) || /[?#@\\\s]/.test(raw)) {
          fail('请输入不含凭据、查询参数和片段的 HTTP(S) 根地址')
        }
        const url = new URL(raw)
        if (access.tls && url.protocol !== 'https:') fail('启用 TLS 时公开入口需要 HTTPS')
        if (!url.pathname.endsWith('/')) url.pathname += '/'
        access.public_url = url.href
      }
      inst.web_access = access
      inst.port = port
      saveDb(db)
      return inst as T
    }
    case 'set_instance_port': {
      const id = String(args?.instance_id)
      const raw = args?.port
      const n = typeof raw === 'number' ? raw : NaN
      const port = Number.isInteger(n) && n >= 1 && n <= 65535 ? n : null
      const inst = db.instances.find((i) => i.id === id)
      if (!inst) fail('实例不存在')
      inst.port = port
      saveDb(db)
      return inst as T
    }
    case 'set_instance_tui_cwd': {
      // Issue #97 review: the browser-preview mock must know every command the
      // UI can send, otherwise the settings page fails with "unknown command".
      const id = String(args?.instance_id)
      const inst = db.instances.find((i) => i.id === id)
      if (!inst) fail('实例不存在')
      const raw = typeof args?.path === 'string' ? args.path.trim() : ''
      inst.tui_cwd = raw ? raw : null
      saveDb(db)
      return inst as T
    }
    case 'delete_instance': {
      const id = String(args?.id)
      delete db.running[id]
      delete db.credentials['proxy:instance:' + id]
      mockLaunches.delete(id)
      db.instances = db.instances.filter((i) => i.id !== id)
      if (db.settings.last_instance_id === id) db.settings.last_instance_id = null
      saveDb(db)
      return undefined as T
    }
    case 'copy_instance': {
      const input = args?.input as CopyInstanceInput
      const source = db.instances.find((i) => i.id === input.source_id)
      if (!source) fail('源实例不存在')
      if (db.instances.some((i) => i.name === input.name)) fail('同名实例已存在')
      let homeId = source.home_id
      if (input.new_home) {
        const path = `C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher\\homes\\${input.name.replace(/[^\w一-龥.-]+/g, '_')}`
        const existing = db.homes.find(
          (h) => h.path.replace(/\\/g, '/').toLowerCase() === path.replace(/\\/g, '/').toLowerCase(),
        )
        if (existing) {
          homeId = existing.id
        } else {
          const home: DshHome = { id: `h-${uuid()}`, name: input.home_name?.trim() || input.name, path }
          db.homes.push(home)
          homeId = home.id
        }
      }
      const inst: DshInstance = {
        id: `i-${uuid()}`,
        name: input.name,
        version_id: source.version_id,
        home_id: homeId,
        env_overrides: { ...source.env_overrides },
        default_profile: source.default_profile,
        last_profile: null,
        port: source.port ?? null,
      }
      db.instances.push(inst)
      saveDb(db)
      return inst as T
    }
    case 'start_copy_instance_task': {
      const input = (args?.input ?? {}) as { source_id?: string; name?: string; home_name?: string | null }
      const name = String(input.name ?? '').trim()
      const source = db.instances.find((i) => i.id === input.source_id)
      if (!name) fail('实例名称不能为空')
      if (!source) fail('源实例不存在')
      if (db.instances.some((i) => i.name === name)) fail('同名实例已存在')

      const task: TaskInfo = {
        id: mockNewId('t'),
        kind: 'copy-instance',
        label: `复制实例「${source.name}」→「${name}」（含全部内容）`,
        version: '',
        state: 'running',
        percent: 0,
        created_at: Date.now(),
        message: null,
        instance_id: null,
        instance_name: name,
        logs: [],
      }
      mockTasks.set(task.id, task)
      emitTaskProgress({ id: task.id, state: 'running', percent: 0, message: null, instance_id: null })

      const fakeLogs = ['正在统计源 DSH_HOME 文件…', '共 1280 个文件，开始复制（链接目标将解引用复制）…', '已复制 1000/1280 个文件']
      let step = 0
      const timer = setInterval(() => {
        const t = mockTasks.get(task.id)
        if (!t || t.state !== 'running') {
          clearInterval(timer)
          return
        }
        if (step < fakeLogs.length) {
          const line = fakeLogs[step]
          t.logs.push(line)
          t.percent = Math.min(95, t.percent + 30)
          emitTaskLog({ id: task.id, line })
          emitTaskProgress({ id: task.id, state: 'running', percent: t.percent, message: null, instance_id: null })
          step += 1
          return
        }
        clearInterval(timer)
        const cur = loadDb()
        const safe = name.replace(/[^\w一-龥.-]+/g, '_')
        const home: DshHome = {
          id: mockNewId('h'),
          name: input.home_name?.trim() || name,
          path: `C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher\\homes\\${safe}`,
        }
        cur.homes.push(home)
        const inst: DshInstance = {
          id: mockNewId('i'),
          name,
          version_id: source.version_id,
          home_id: home.id,
          env_overrides: { ...source.env_overrides },
          default_profile: source.default_profile,
          last_profile: null,
          icon: source.icon ?? null,
          port: source.port ?? null,
        }
        cur.instances.push(inst)
        saveDb(cur)
        t.state = 'done'
        t.percent = 100
        t.instance_id = inst.id
        emitTaskProgress({ id: t.id, state: 'done', percent: 100, message: null, instance_id: inst.id })
      }, 600)
      return task.id as T
    }
    case 'list_profiles': {
      const homeId = String(args?.home_id)
      const home = db.homes.find((h) => h.id === homeId)
      if (!home) fail('DSH_HOME 不存在')
      // Mock: combine the default set with previously created profiles.
      const base: string[] = home.path.endsWith('.dsh') ? ['web', 'demo', 'pack'] : ['web']
      const extras = mockProfiles[homeId] ?? []
      return [...base, ...extras] as T
    }
    case 'create_profile': {
      const homeId = String(args?.home_id)
      const name = String(args?.name ?? '').trim()
      if (!name) fail('Profile 名称不能为空')
      if (name === '__temp__' || name === 'node_modules') fail(`「${name}」为保留名称，不能使用`)
      if (!/^[A-Za-z0-9._-]+$/.test(name)) fail('Profile 名称只能包含字母、数字、-、_、.')
      const base: string[] = []
      const home = db.homes.find((h) => h.id === homeId)
      if (home && home.path.endsWith('.dsh')) base.push(...['web', 'demo', 'pack'])
      mockProfiles[homeId] = mockProfiles[homeId] ?? []
      if (base.includes(name) || mockProfiles[homeId].includes(name)) fail(`Profile「${name}」已存在`)
      mockProfiles[homeId].push(name)
      return name as T
    }
    case 'copy_profile': {
      const homeId = String(args?.home_id)
      const source = String(args?.source ?? '')
      const name = String(args?.name ?? '').trim()
      if (!name) fail('Profile 名称不能为空')
      if (name === '__temp__' || name === 'node_modules') fail(`「${name}」为保留名称，不能使用`)
      if (!/^[A-Za-z0-9._-]+$/.test(name)) fail('Profile 名称只能包含字母、数字、-、_、.')
      const home = db.homes.find((h) => h.id === homeId)
      const base: string[] = []
      if (home && home.path.endsWith('.dsh')) base.push(...['web', 'demo', 'pack'])
      mockProfiles[homeId] = mockProfiles[homeId] ?? []
      const exists = (n: string) => base.includes(n) || mockProfiles[homeId].includes(n)
      if (!exists(source)) fail(`Profile「${source}」不存在`)
      if (exists(name)) fail(`Profile「${name}」已存在`)
      mockProfiles[homeId].push(name)
      return name as T
    }
    case 'rename_profile': {
      const homeId = String(args?.home_id)
      const oldName = String(args?.old_name ?? '')
      const newName = String(args?.new_name ?? '').trim()
      if (!newName) fail('Profile 名称不能为空')
      if (newName === '__temp__' || newName === 'node_modules') fail(`「${newName}」为保留名称，不能使用`)
      if (!/^[A-Za-z0-9._-]+$/.test(newName)) fail('Profile 名称只能包含字母、数字、-、_、.')
      const home = db.homes.find((h) => h.id === homeId)
      const base: string[] = []
      if (home && home.path.endsWith('.dsh')) base.push(...['web', 'demo', 'pack'])
      mockProfiles[homeId] = mockProfiles[homeId] ?? []
      const exists = (n: string) => base.includes(n) || mockProfiles[homeId].includes(n)
      if (!exists(oldName)) fail(`Profile「${oldName}」不存在`)
      if (exists(newName)) fail(`Profile「${newName}」已存在`)
      const idx = mockProfiles[homeId].indexOf(oldName)
      if (idx >= 0) mockProfiles[homeId][idx] = newName
      // Keep instance references in sync.
      for (const inst of db.instances) {
        if (inst.home_id === homeId) {
          if (inst.default_profile === oldName) inst.default_profile = newName
          if (inst.last_profile === oldName) inst.last_profile = newName
        }
      }
      saveDb(db)
      return newName as T
    }
    case 'delete_profile': {
      const homeId = String(args?.home_id)
      const name = String(args?.name ?? '')
      if (name === '__temp__' || name === 'node_modules') fail(`「${name}」为保留名称，不能删除`)
      const home = db.homes.find((h) => h.id === homeId)
      const base: string[] = []
      if (home && home.path.endsWith('.dsh')) base.push(...['web', 'demo', 'pack'])
      mockProfiles[homeId] = mockProfiles[homeId] ?? []
      const exists = (n: string) => base.includes(n) || mockProfiles[homeId].includes(n)
      if (!exists(name)) fail(`Profile「${name}」不存在`)
      mockProfiles[homeId] = mockProfiles[homeId].filter((n) => n !== name)
      for (const inst of db.instances) {
        if (inst.home_id === homeId) {
          if (inst.default_profile === name) inst.default_profile = null
          if (inst.last_profile === name) inst.last_profile = null
        }
      }
      saveDb(db)
      return undefined as T
    }
    case 'start_compatible_instance':
    case 'start_instance': {
      const id = String(args?.id)
      const profile = String(args?.profile)
      if (db.running[id]?.state === 'running' || db.running[id]?.state === 'starting') fail('实例已在运行')
      const inst = db.instances.find((i) => i.id === id)
      if (!inst) fail('实例不存在')
      inst.last_profile = profile
      const run = uuid()
      mockLaunches.set(id, run)
      const isWeb = !profile.includes('tui')
      const access = inst.web_access
      const mode = isWeb ? access?.mode ?? 'local' : null
      const port = inst.port ?? (30000 + Math.floor(Math.random() * 20000))
      const host = access?.address?.includes(':') ? '[' + access.address + ']' : access?.address
      const root = mode === 'proxy' ? access?.public_url : (access?.tls ? 'https://' : 'http://') + (host ?? '127.0.0.1') + ':' + port + '/'
      const starting: InstanceStatus = { id, state: 'starting', url: null, web_mode: mode, profile, exit_code: null }
      db.running[id] = starting
      saveDb(db)
      emitStatus(starting)
      setTimeout(() => {
        const cur = loadDb()
        if (cur.running[id]?.state !== 'starting' || mockLaunches.get(id) !== run) return
        const running: InstanceStatus = {
          id,
          state: 'running',
          url: isWeb ? root ?? null : null,
          web_mode: mode,
          allowed_networks: mode === 'lan' ? access?.networks : [],
          profile,
          exit_code: null,
        }
        cur.running[id] = running
        saveDb(cur)
        emitStatus(running)
      }, 1500)
      if (cmd === 'start_compatible_instance') {
        return { instance_id: id, profile, version: db.versions.find((v) => v.id === inst.version_id)?.version ?? '',
          runtime: 'windows', status: 'complete', checked_at: new Date().toISOString(),
          findings: [], initial_findings: [], actions: [], unresolved: [], started: true, handoff_pending: false } as T
      }
      return undefined as T
    }
    case 'stop_instance': {
      const id = String(args?.id)
      mockLaunches.delete(id)
      const stopped: InstanceStatus = { id, state: 'stopped', url: null, profile: null, exit_code: 0 }
      delete db.running[id]
      saveDb(db)
      emitStatus(stopped)
      return undefined as T
    }
    case 'get_instance_share_url': {
      const running = db.running[String(args?.id)]
      if (!running?.url || running.state !== 'running') fail('实例未运行或尚未就绪')
      const link = new URL(running.url)
      const id = String(args?.id)
      const generation = mockLaunches.get(id) ?? uuid()
      mockLaunches.set(id, generation)
      link.searchParams.set('token', 'preview-' + generation)
      return link.href as T
    }
    case 'open_instance_share_url':
    case 'open_instance_window': {
      // Browser preview has no Tauri webview windows; deliberately do NOT
      // window.open here so the browser never navigates to a profile page.
      return undefined as T
    }
    case 'open_early_loading_window':
    case 'close_early_loading_window':
    case 'report_launch_stage':
    case 'cancel_instance_launch':
      // Browser preview: no frameless windows; the launch flow continues
      // without the progress UI.
      return undefined as T
    case 'get_early_loading_context': {
      const id = String(args?.instance_id ?? '')
      const inst = db.instances.find((i) => i.id === id)
      return {
        instance_id: id,
        name: inst?.name ?? id,
        profile: inst?.last_profile ?? inst?.default_profile ?? null,
      } as T
    }
    case 'open_external':
      // Browser preview: a real new tab is the expected behavior here.
      window.open(String(args?.url ?? ''), '_blank', 'noopener,noreferrer')
      return undefined as T
    case 'open_launcher_directory':
    case 'open_launcher_log':
    case 'open_instance_log':
    case 'open_instance_directory':
      // Browser preview has no file manager; the target path is reported as-is.
      return 'C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher' as T
    case 'read_instance_log_tail':
      // Browser preview: the mock never writes instance logs; no tail.
      return [] as T
    case 'get_launcher_directory':
      return 'C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher' as T
    case 'pick_data_dir':
      // Browser preview: no real folder dialog; report the default path so
      // the flow (validate -> pointer file -> restart hint) stays testable.
      return 'C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher' as T
    case 'commit_data_dir':
      return String(args?.path ?? '') as T
    case 'get_data_dir_source':
      return { path: 'C:\\Users\\Administrator\\AppData\\Roaming\\in.dsh-plug.dsh-launcher', source: 'default', notice: null } as T
    case 'export_modpack': {
      const input = args?.input as { out_file?: string } | undefined
      return String(input?.out_file ?? './profile-1.0.0.dspack') as T
    }
    case 'export_dshhome_modpack': {
      const input = args?.input as { out_file?: string } | undefined
      return String(input?.out_file ?? './dsh-home-pack-1.0.0.dspack') as T
    }
    case 'start_import_modpack_task':
      return 'task-mock-modpack' as T
    case 'pending_deep_link':
      return null as T
    case 'create_launch_shortcut':
      return undefined as T
    case 'set_instance_icon':    case 'clear_instance_icon':
      return undefined as T
    case 'read_instance_icon':
      return null as T
    case 'read_launcher_icon':
      return null as T
    case 'set_launcher_icon':
    case 'clear_launcher_icon':
      return undefined as T
    case 'list_instance_skills':
      return [
        {
          name: 'conventional-commits',
          description: 'Conventional Commits 提交规范',
          kind: 'dir',
          entry: 'conventional-commits',
          origin: {
            repo: 'https://github.com/Gu-ZT/skills#/conventional-commits',
            commit: '0123456789abcdef0123456789abcdef01234567',
            tag: null,
          },
        },
      ] as T
    case 'export_skills':
      return undefined as T
    case 'install_skill_repo':
      return ['conventional-commits'] as T
    case 'open_skills_directory':
      return 'C:\\Users\\Administrator\\dsh-homes\\demo\\skills' as T
    case 'read_agents_md':
      return '# AGENTS.md\n\n示例内容。\n' as T
    case 'write_agents_md':
      return undefined as T
    case 'guess_crash_plugin':
      return null as T
    case 'export_instance_log':
      return 'C:\\Users\\Administrator\\Downloads\\demo.log' as T
    case 'list_repo_skills':
      return [
        {
          name: 'conventional-commits',
          description: 'Conventional Commits 提交规范',
          subpath: 'conventional-commits',
        },
        {
          name: 'minecraft-modder-neoforge',
          description: '提供 Minecraft 模组开发辅助。默认使用 NeoForge 26.1.2 和 Minecraft 26.1.2。',
          subpath: 'minecraft-modder-neoforge',
        },
      ] as T
    case 'check_skill_updates':
      return [
        { name: 'conventional-commits', current: '0123456', latest: '89abcde' },
      ] as T
    case 'import_skill_zip':
      return ['my-skill'] as T
    case 'update_skill':
      return 'v1.0.0' as T
    case 'delete_skill':
      return undefined as T
    case 'import_skill_file':
    case 'create_skill':
      return 'my-skill' as T
    // ---- MCP servers (browser preview keeps them in the mock db) ----
    case 'list_mcp_servers':
      return (db.mcp[mcpScopeKey(args)] ?? []) as T
    case 'save_mcp_server': {
      const key = mcpScopeKey(args)
      const list = [...(db.mcp[key] ?? [])]
      const server = { ...(args?.server as McpServer) }
      const originalId = String(args?.originalId ?? '')
      const index = originalId ? list.findIndex((s) => s.id === originalId) : -1
      const taken = list.filter((_, i) => i !== index).map((s) => s.id)
      server.id = taken.includes(`mcp-${server.serverName}`)
        ? `mcp-${server.serverName}-2`
        : `mcp-${server.serverName}`
      if (index >= 0) list[index] = server
      else list.push(server)
      db.mcp[key] = list
      saveDb(db)
      return list as T
    }
    case 'delete_mcp_server': {
      const key = mcpScopeKey(args)
      db.mcp[key] = (db.mcp[key] ?? []).filter((s) => s.id !== String(args?.id))
      saveDb(db)
      return db.mcp[key] as T
    }
    // ---- Model providers (issue #89) ----
    case 'list_provider_catalog':
      return { providers: MOCK_CATALOG, notice: null } as T
    case 'list_provider_routes': {
      const key = providerScopeKey(args)
      return mockProviderRoutes([...(db.providers[key] ?? [])]) as T
    }
    case 'save_provider_route': {
      const key = providerScopeKey(args)
      const list = [...(db.providers[key] ?? [])]
      const route = { ...(args?.route as ProviderRoute) }
      const originalId = String(args?.originalId ?? '')
      const apiKey = String(args?.apiKey ?? '')
      if (apiKey) {
        const ref = route.apiKeyEnv || `${route.id.toUpperCase().replace(/[^A-Z0-9]+/g, '_')}_API_KEY`
        db.credentials[ref] = true
      }
      if (route.official) {
        saveDb(db)
        // The real backend re-reads the scope, DeepSeek card included.
        return mockProviderRoutes(list) as T
      }
      const index = originalId ? list.findIndex((r) => r.id === originalId) : -1
      if (index >= 0) list[index] = { ...route, id: originalId }
      else list.push(route)
      db.providers[key] = list
      saveDb(db)
      return mockProviderRoutes(list) as T
    }
    case 'delete_provider_route': {
      const key = providerScopeKey(args)
      const id = String(args?.id ?? '')
      if (id === 'deepseek-official') {
        delete db.credentials['DEEPSEEK_API_KEY']
      } else {
        const removed = (db.providers[key] ?? []).find((r) => r.id === id)
        db.providers[key] = (db.providers[key] ?? []).filter((r) => r.id !== id)
        if (removed) {
          const ref = removed.apiKeyEnv || `${removed.id.toUpperCase().replace(/[^A-Z0-9]+/g, '_')}_API_KEY`
          const stillUsed = db.providers[key].some(
            (r) => (r.apiKeyEnv || `${r.id.toUpperCase().replace(/[^A-Z0-9]+/g, '_')}_API_KEY`) === ref,
          )
          if (!stillUsed) delete db.credentials[ref]
        }
      }
      saveDb(db)
      return mockProviderRoutes(db.providers[key] ?? []) as T
    }
    // The browser preview never touches the network.
    case 'discover_provider_models': {
      const providerId = String((args?.input as DiscoverModelsInput | undefined)?.provider ?? '')
      const prefix = providerId || 'custom'
      return [
        { id: `${prefix}-discovered-1`, name: `${prefix} discovered 1`, contextWindow: 131072, maxTokens: 32768, input: [] },
        { id: `${prefix}-discovered-2`, name: `${prefix} discovered 2`, contextWindow: 262144, maxTokens: 65536, input: [] },
      ] as T
    }
    case 'read_modpack_manifest':
      return {
        manifestVersion: 4,
        type: 'profile',
        name: 'all-about-whales',
        displayName: { 'en-US': 'All About Whales', 'zh-CN': '大肥鱼套装' },
        version: '1.0.0',
        description: '',
        author: 'hxh230802',
        dshVersion: '0.1.1-rc.2',
        profileName: 'all-about-whales',
        bundles: ['@deepseek-ai/dsh-base', '@deepseek-ai/dsh-web-app'],
        dependencies: { 'dsh-pet': '0.2.0' },
        files: [
          {
            path: 'data/models/whale-onboard.bin',
            sha256: 'abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789',
            size: 5242880,
            urls: ['https://example.com/whale-onboard.bin'],
          },
        ],
      } as T
    case 'inspect_packforge_archive': {
      const input = args?.input as InspectPackforgeArchiveInput
      const version = input.source.endsWith('.tgz') ? 3 : 6
      const manifest: ModpackManifest = {
        manifestVersion: version,
        name: 'example-pack',
        displayName: { 'en-US': 'Example Pack', 'zh-CN': '示例整合包' },
        type: 'profile',
        version: '1.1.0',
        profileName: 'example',
        dshVersion: '0.2.3-alpha.2',
        bundles: [],
        dependencies: { '@example/plugin': '1.0.0' },
        plugins: { '@example/plugin': { name: 'Example', source: { type: 'npm', registry: 'https://registry.example/npm/' } } },
      }
      return { archive_id: 'example-archive', manifest, size: input.size ?? 256, sha256: input.sha256 ?? 'a'.repeat(64), warnings: [] } as T
    }
    case 'list_packforge_resources': {
      const { target } = args?.input as PackforgeInstallTargetInput
      const instance = db.instances.find(row => row.id === target.instance_id)
      const current = db.versions.find(version => version.id === instance?.version_id)?.version
      const shared = !!instance && db.instances.filter(row => row.home_id === instance.home_id).length > 1
      return {
        version: '0.2.3-alpha.2', current_version: current,
        switch_required: !!target.update && !!current && current !== '0.2.3-alpha.2', shared_home: shared, warnings: [],
        items: [
          { key: 'provider:home:example', id: 'example', kind: 'provider', providerType: 'openai-completions', scope: 'home', destination: 'cordis.patch.yml', name: 'Example Models', credentialRefs: ['EXAMPLE_KEY'], missingCredentials: ['EXAMPLE_KEY'] },
          { key: 'skill:home:example', id: 'example', kind: 'skill', scope: 'home', destination: 'skills/example', name: 'Example Skill' },
        ],
      } satisfies PackforgeResourceList as T
    }
    case 'preview_packforge_install': {
      const updating = !!(args?.input as PreviewPackforgeInstallInput).target.update
      const path = 'profiles/example/package.json'
      return {
        plan_id: updating ? 'example-update' : 'example-install',
        unknown_base: updating,
        changes: [{ path, action: updating ? 'keep' : 'add', conflict: updating }],
        conflicts: updating ? [{ path }] : [],
      } satisfies PackforgeInstallPlan as T
    }
    case 'start_packforge_install': {
      const updating = (args?.input as { plan_id: string }).plan_id === 'example-update'
      const task: TaskInfo = {
        id: mockNewId('t'), kind: updating ? 'update-modpack' : 'import-modpack',
        label: 'Example Pack', version: '1.1.0', state: 'done', percent: 100,
        created_at: Date.now(), message: null, instance_id: null, instance_name: null, logs: [],
      }
      mockTasks.set(task.id, task)
      return task.id as T
    }
    case 'discard_packforge_archive':
      return undefined as T
    case 'list_packforge_installations':
      return [] as T
    case 'get_packforge_market_detail':
      return {
        manifestVersion: 6, type: 'profile', name: 'example-pack', version: '1.1.0', bundles: [], dependencies: {},
        resources: { 'skill.json': [{ id: 'example', name: 'Example Skill', scope: 'home' }] },
      } satisfies ModpackManifest as T
    case 'inspect_packforge_export': {
      const input = args?.input as InspectPackforgeExportInput
      return {
        candidates: { skills: [{ key: 'skill:home:example', id: 'example', scope: 'home', name: 'Example Skill' }] },
        units: Object.fromEntries(input.profiles.map(profile => [profile, { bundles: [], dependencies: { '@example/plugin': '1.0.0' } }])),
        dsh_version: '0.2.3-alpha.2', dsh_versions: ['0.2.3-alpha.2'],
      } satisfies PackforgeExportChoices as T
    }
    case 'list_instance_status':
      return Object.values(db.running) as T
    case 'check_instance_health':
      // Browser preview has no real dependency tree: report healthy.
      return {
        instance_id: String(args?.instance_id ?? ''),
        profile: String(args?.profile ?? ''),
        findings: [],
      } as T
    case 'check_plugin_compatibility':
      return { instance_id: String(args?.instance_id ?? ''), profile: String(args?.profile ?? ''),
        version: '', runtime: 'windows', status: 'complete', checked_at: new Date().toISOString(),
        findings: [], initial_findings: [], actions: [], unresolved: [], started: false, handoff_pending: false } as T
    case 'get_cua_settings':
      return db.cua.settings as T
    case 'update_cua_settings': {
      const settings = db.cua.settings
      if (args && 'root' in args) {
        const root = String(args.root ?? '').trim() || settings.default_root
        if (!/^(?:[a-z]:[\\/]|\\\\[^\\]+\\[^\\]+|\/)/i.test(root)) {
          fail('助手根目录必须是绝对路径')
        }
        settings.root = root
      }
      if (typeof args?.autoComplete === 'boolean') {
        settings.auto_complete = args.autoComplete
      }
      saveDb(db)
      return settings as T
    }
    case 'list_cua_releases':
      return (db.cua.settings.target ? MOCK_CUA_VERSIONS.map(version => ({
        version, prerelease: Boolean(semver.prerelease(version)), installed: db.cua.installed.includes(version),
      })) : []) as T
    case 'start_download_cua_task': {
      const version = String(args?.version ?? '')
      if (!db.cua.settings.target || !MOCK_CUA_VERSIONS.includes(version)) {
        fail('没有适用于当前平台的助手发布包')
      }
      if ([...mockTasks.values()].some(task => task.kind === 'download-cua' && task.version === version
        && (task.state === 'queued' || task.state === 'running'))) {
        fail('此版本的助手正在下载')
      }
      const task: TaskInfo = {
        id: mockNewId('t'), kind: 'download-cua', label: `下载 Computer Use 助手 ${version}`,
        version, state: 'running', percent: 0, created_at: Date.now(), message: null,
        instance_id: null, instance_name: null, logs: [],
      }
      mockTasks.set(task.id, task)
      emitTaskProgress({ id: task.id, state: task.state, percent: 0, message: null, instance_id: null })
      setTimeout(() => {
        if (task.state !== 'running') {
          return
        }
        const current = loadDb()
        const installed = current.cua.installed.includes(version)
        if (!installed) {
          current.cua.installed.push(version)
          saveDb(current)
        }
        const line = installed ? '已复用完整助手' : '助手已下载并通过 SHA-256 校验'
        task.logs.push(line)
        emitTaskLog({ id: task.id, line })
        task.state = 'done'
        task.percent = 100
        emitTaskProgress({ id: task.id, state: 'done', percent: 100, message: null, instance_id: null })
      }, 900)
      return task.id as T
    }
    case 'get_settings':
      return db.settings as T
    case 'get_proxy_password_status': {
      const key = 'proxy:' + args?.scope + ':' + (args?.instanceId ?? '')
      return Boolean(db.credentials[key]) as T
    }
    case 'save_browser_settings': {
      const instanceId = args?.instanceId
      let password = args?.password
      if (instanceId) {
        const instance = db.instances.find(row => row.id === instanceId)
        if (!instance) { throw new Error('实例不存在') }
        const browser = { ...args?.browser as BrowserOverrides }
        if ((browser.storage ?? db.settings.browser.storage) === 'shared') {
          browser.proxy = instance.browser?.proxy ?? null
          password = undefined
        }
        instance.browser = browser
      } else {
        db.settings.browser = args?.browser as BrowserSettings
      }
      if (typeof password === 'string') {
        const key = instanceId ? 'proxy:instance:' + instanceId : 'proxy:browser:'
        db.credentials[key] = password.length > 0
      }
      saveDb(db)
      return undefined as T
    }
    case 'fetch_news': {
      return newsPreview.replaceAll('{{launcher-icon}}', launcherIcon) as T
    }
    case 'update_settings': {
      const { proxy_password, ...patch } = args?.settings as Partial<LauncherSettings> & { proxy_password?: string }
      if (typeof proxy_password === 'string') {
        db.credentials['proxy:launcher:'] = proxy_password.length > 0
      }
      db.settings = { ...db.settings, ...patch }
      saveDb(db)
      return db.settings as T
    }
    case 'dismiss_update_version': {
      const version = String(args?.version ?? '').trim()
      if (version && !db.settings.update_suppressed.includes(version)) {
        db.settings.update_suppressed.push(version)
        saveDb(db)
      }
      return undefined as T
    }
    case 'check_launcher_update': {
      // Browser preview: honor the channel; the release channel reports the
      // same fake dev build as up-to-date so the filter is observable.
      const channel = (args?.channel as string | undefined) ?? 'dev'
      const dev = channel !== 'release'
      return {
        current: '0.2.0-dev.1',
        channel: dev ? 'dev' : 'stable',
        up_to_date: !dev,
        latest: dev ? '0.2.0-dev.2' : null,
        url: dev ? 'https://github.com/dsh-plugins/dsh-launcher/releases' : null,
        published_at: dev ? new Date().toISOString() : null,
      } as T
    }
    // ---- Plugin marketplace mocks (browser preview) ----
    case 'list_plugin_sources': {
      const sources = db.settings.plugin_sources
      return (sources && sources.length > 0 ? sources : seedDb().settings.plugin_sources) as T
    }
    case 'fetch_plugin_market': {
      const q = ((args?.query as string) ?? '').trim().toLowerCase()
      const all: MarketPlugin[] = [
        {
          id: '@dsh-plugin/dsh-approve-for-me',
          name: 'DSH Approve For Me',
          source: 'dsh-plugins',
          confidence: 'official',
          sources: ['dsh-plugins'],
          repo: 'dsh-plugins/dsh-approve-for-me',
          description: [{ language: 'zh-CN', content: '审查并自动批准命令执行，新增「替我同意」沙箱权限选项' }],
          urls: {
            homepage: 'https://github.com/dsh-plugins/dsh-approve-for-me',
            repository: 'https://github.com/dsh-plugins/dsh-approve-for-me',
            issues: 'https://github.com/dsh-plugins/dsh-approve-for-me/issues',
          },
          relationship: [{ kind: 'dependency', id: '@dsh-plugin/dsh-loader', versions: '>=1.3.0' }],
        },
        {
          id: '@dsh-plugin/dsh-auxiliary',
          name: { en: 'Auxiliary models', zh: '辅助模型' },
          source: 'dsh-plugins',
          confidence: 'official',
          sources: ['dsh-plugins'],
          repo: 'dsh-plugins/dsh-auxiliary',
          description: [{ language: 'zh-CN', content: '辅助工具集：图像描述、任务看板等' }],
          urls: {
            repository: 'https://github.com/dsh-plugins/dsh-auxiliary',
            issues: 'https://github.com/dsh-plugins/dsh-auxiliary/issues',
          },
          relationship: [{ kind: 'dependency', id: '@dsh-plugin/dsh-loader', versions: '>=1.3.0' }],
        },
        {
          id: '@dsh-plugin/dsh-loader',
          name: 'DSH Loader',
          source: 'dsh-plugins',
          confidence: 'official',
          sources: ['dsh-plugins'],
          repo: 'dsh-plugins/dsh-loader',
          description: [{ language: 'zh-CN', content: 'DSH 插件加载器，所有插件的基础' }],
          urls: { repository: 'https://github.com/dsh-plugins/dsh-loader' },
        },
        {
          id: '@furongjun1999/dsh-memory',
          name: 'dsh-memory',
          source: 'awesome-dsh-plugin',
          confidence: 'curated',
          sources: ['awesome-dsh-plugin'],
          repo: 'FuRongJun-1999/dsh-memory',
          category: 'agi',
          stars: 35,
          downloads: 1856,
          description: [
            { language: 'en', content: 'White-box AGI architecture exploration.' },
            { language: 'zh', content: '白箱AGI架构探索：元认知、持续学习、世界模型。' },
          ],
          urls: { repository: 'https://github.com/FuRongJun-1999/dsh-memory' },
        },
        {
          id: 'github:0imzero/dsh-workspace-menu',
          name: 'dsh-workspace-menu',
          source: 'awesome-dsh-plugin',
          confidence: 'curated',
          sources: ['awesome-dsh-plugin'],
          repo: '0imzero/dsh-workspace-menu',
          category: 'ui',
          description: [
            { language: 'en', content: 'Workspace/chat context menu for the DSH home page.' },
            { language: 'zh', content: 'DSH 主页工作区/会话增强菜单。' },
          ],
          urls: { repository: 'https://github.com/0imzero/dsh-workspace-menu' },
        },
        {
          id: '@dshget/theme-switcher',
          name: 'dshget-theme-switcher',
          source: 'dshget',
          confidence: 'aggregated',
          sources: ['dshget'],
          repo: 'dshget/theme-switcher',
          category: 'ui',
          description: [
            { language: 'en', content: 'Aggregated from the dshget registry: theme switcher plugin.' },
            { language: 'zh', content: '来自 dshget 聚合源：主题切换插件。' },
          ],
          urls: { repository: 'https://github.com/dshget/theme-switcher' },
        },
        {
          id: 'github:some-user/dsh-live-notifier',
          name: 'dsh-live-notifier',
          source: 'github-topic',
          confidence: 'unverified',
          sources: ['github-topic'],
          repo: 'some-user/dsh-live-notifier',
          category: 'live',
          description: [
            { language: 'en', content: 'Found via the GitHub topic channel; not reviewed by anyone.' },
            { language: 'zh', content: '通过 GitHub topic 频道发现，尚未经过任何审核。' },
          ],
          urls: { repository: 'https://github.com/some-user/dsh-live-notifier' },
        },
      ]
      const plugins = !q ? all : all.filter((p) => {
        const desc = Array.isArray(p.description)
          ? p.description.map((d) => d.content).join(' ')
          : (p.description ?? '')
        const name = typeof p.name === 'string' ? p.name : Object.values(p.name).join(' ')
        return (p.id + name + desc).toLowerCase().includes(q)
      })
      return { plugins, warnings: [] } as T
    }
    case 'fetch_modpack_market': {
      // Mirrors the real PackForge index: one dshhome pack, one plain-string
      // profile pack, one locale-map profile pack with a missing sha256.
      return [
        {
          id: 'hxh230802.dsh-game-skin',
          name: 'dsh-home-pack',
          version: '1.0.0',
          displayName: 'dsh-game-skin',
          description: '',
          author: 'HXH',
          category: 'uncategorized',
          dshVersion: '0.1.2-alpha.5',
          downloadUrl: 'https://github.com/hxh230802/dsh-game-skin/releases/download/v1.0.0/dsh-game-skin-1.0.0.dspack',
          size: 9478,
          updatedAt: '2026-09-08',
          type: 'dshhome',
          profileCount: 5,
          bundleCount: 16,
          depCount: 7,
        },
        {
          id: 'hxh230802.better-sidebar',
          name: 'better-sidebar',
          version: '1.0.0',
          displayName: '更好的侧边栏',
          description: '为DSH提供更好的侧边栏',
          author: 'HXH',
          category: 'uncategorized',
          downloadUrl: 'https://github.com/hxh230802/better-sidebar/releases/download/v1.0.0/better-sidebar-1.0.0.dspack',
          size: 18067,
          updatedAt: '2026-09-02',
          type: 'profile',
          profileName: 'better-sidebar',
          bundleCount: 4,
          depCount: 2,
        },
        {
          id: 'DSH-PackForge.all-about-whales',
          name: 'all-about-whales',
          version: '1.0.0',
          displayName: { 'en-US': 'All About Whales', 'zh-CN': '大肥鱼套装' },
          description: {
            'en-US': 'Make your DSH smell like big fat whales (beautify webUI with DeepSeek mascot theme)',
            'zh-CN': '让你的DSH充满大肥鱼的味道（用DeepSeek吉祥物主题美化webUI）',
          },
          author: 'hxh230802',
          category: 'coding',
          dshVersion: '0.1.0-rc.8',
          downloadUrl: 'https://github.com/DSH-PackForge/all-about-whales/releases/download/v1.0.0/all-about-whales-1.0.0.dspack',
          size: 6670,
          updatedAt: '2026-09-01',
          type: 'profile',
          profileName: 'all-about-whales',
          bundleCount: 6,
          depCount: 4,
        },
      ] as T
    }
    case 'fetch_plugin_versions': {
      const pluginId = args?.plugin_id as string
      const channel = args?.channel as PluginChannel
      const page = (args?.page as number) ?? 1
      if (channel === 'alpha') {
        // Simulate pagination: each page yields 2 fake commits; 3 pages total.
        const totalPages = 3
        const per = 2
        const start = (page - 1) * per
        const items = [
          { version: 'abc1234def5678', label: '2026-04-10 · fix: something', published_at: '2026-04-10' },
          { version: 'bbb2222ccc3333', label: '2026-04-09 · feat: another', published_at: '2026-04-09' },
          { version: 'ccc3333ddd4444', label: '2026-04-08 · chore: deps', published_at: '2026-04-08' },
          { version: 'ddd4444eee5555', label: '2026-04-07 · fix: typo', published_at: '2026-04-07' },
          { version: 'eee5555fff6666', label: '2026-04-06 · feat: api', published_at: '2026-04-06' },
          { version: 'fff6666aaa1111', label: '2026-04-05 · docs: readme', published_at: '2026-04-05' },
        ]
        const slice = items.slice(start, start + per)
        return {
          versions: slice.map((c, i) => ({
            version: c.version,
            channel: 'alpha',
            label: c.label,
            published_at: c.published_at,
            is_default: page === 1 && i === 0,
          })),
          has_more: page < totalPages,
        } as T
      }
      void pluginId
      if (channel === 'beta') {
        return {
          versions: [
            { version: '0.4.0-next.1', channel: 'beta', label: '2026-04-08', published_at: '2026-04-08', is_default: true },
            { version: '0.4.0-next.0', channel: 'beta', label: '2026-04-01', published_at: '2026-04-01', is_default: false },
          ],
          has_more: false,
        } as T
      }
      return {
        versions: [
          { version: '1.3.0', channel: 'stable', label: '2026-04-05', published_at: '2026-04-05', is_default: true },
          { version: '1.2.0', channel: 'stable', label: '2026-03-20', published_at: '2026-03-20', is_default: false },
        ],
        has_more: false,
      } as T
    }
    case 'list_installed_plugins': {
      return [
        { id: '@dsh-plugin/dsh-auxiliary', name: { zh: '辅助模型', en: 'Auxiliary models' }, version: '^0.4.1', enabled: true, cordis_id: 'dsh-auxiliary' },
        { id: '@dsh-plugin/dsh-thought-buddy', version: '^0.3.1', enabled: false, cordis_id: 'dsh-thought-buddy' },
        { id: 'my-git-plugin', version: 'github:owner/my-git-plugin#v1.0.0', enabled: true, cordis_id: 'my-git-plugin' },
      ] as T
    }
    case 'check_plugin_updates': {
      return [
        { id: '@dsh-plugin/dsh-auxiliary', current: '0.4.1', latest: '0.5.0', has_update: true, source: 'dsh-plugins', channel: 'stable' },
        { id: '@dsh-plugin/dsh-thought-buddy', current: '0.3.1', latest: '0.3.1', has_update: false, channel: 'stable' },
      ] as T
    }
    case 'set_plugins_enabled':
      return undefined as T
    case 'uninstall_plugin':
      return undefined as T
    case 'start_terminal_session': {
      const input = args?.input as StartTerminalInput
      return {
        instanceId: input.instanceId,
        running: true,
        exitCode: null,
      } as T
    }
    case 'write_terminal_input':
    case 'resize_terminal_session':
    case 'close_terminal_session':
      return undefined as T
    case 'list_profile_infos': {
      const homeId = String(args?.home_id ?? '')
      const home = db.homes.find((h) => h.id === homeId)
      if (!home) fail('DSH_HOME 不存在')
      const base: string[] = home.path.endsWith('.dsh') ? ['web', 'demo', 'pack'] : ['web']
      const names = [...base, ...(mockProfiles[homeId] ?? [])]
      return names.map((name) => ({
        name,
        kind: name.includes('tui') ? ('tui' as const) : ('web' as const),
      })) as T
    }
    case 'start_tui_session':
      return undefined as T
    case 'write_tui_input':
    case 'resize_tui_session':
      return undefined as T
    case 'scan_local_dsh':
      return {
        homes: [
          {
            path: 'C:\\Users\\Administrator\\.dsh-dev',
            profiles: [
              { name: 'web', kind: 'web' },
              { name: 'dsh-tui', kind: 'tui' },
            ],
            already_known: false,
          },
        ],
        env_dsh_home: undefined,
      } as T
    case 'validate_local_version':
      return {
        dir: String(args?.dir ?? ''),
        version: '0.1.1-rc.2',
        layout: 'checkout',
        ready: true,
        already_known: false,
      } as T
    case 'import_scanned':
      // Per-item breakdown mirrors the real command (issue #39): a mix of
      // added / skipped so the wizard's result detail list is exercisable.
      return {
        homes_added: 1,
        versions_added: 1,
        instances_added: 2,
        skipped_known: 1,
        items: [
          { kind: 'version', name: 'C:\\dsh\\versions\\0.1.2-alpha.1', status: 'added' },
          { kind: 'home', name: 'C:\\Users\\Administrator\\.dsh', status: 'added' },
          { kind: 'instance', name: '.dsh — web', status: 'added' },
          { kind: 'instance', name: '.dsh — tui', status: 'added' },
          {
            kind: 'instance',
            name: 'existing — web',
            status: 'skipped',
            reason: '同名实例已存在',
          },
        ],
      } as T
    case 'detect_external_running':
      return [] as T
    case 'start_install_plugin_file_task':
      return 'task-mock-plugin-file' as T
    case 'start_install_plugin_task': {
      const input = args?.input as InstallPluginInput
      const instance = db.instances.find((item) => item.id === input.instanceId)
      if (!instance) {
        return fail('实例不存在')
      }
      const id = mockNewId('t')
      const task: TaskInfo = {
        id,
        kind: 'install-plugin',
        label: `安装插件 ${input.pluginId}@${input.version} 到「${instance.name}」的 Profile「${input.profile}」`,
        version: input.version,
        state: 'done',
        percent: 100,
        created_at: Date.now(),
        message: null,
        instance_id: input.instanceId,
        instance_name: null,
        logs: [`mock install ${input.pluginId}@${input.version}`],
      }
      mockTasks.set(id, task)
      return id as T
    }
    default:
      fail(`mock: unknown command ${cmd}`)
  }
}
// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

export const api = {
  isTauri,

  getRuntimeStatus: () => call<RuntimeStatus>('get_runtime_status'),

  listHomes: () => call<DshHome[]>('list_homes'),
  createHome: (name: string, path: string) => call<DshHome>('create_home', { name, path }),
  removeHome: (id: string) => call<void>('remove_home', { id }),
  listHomeLinks: (homeId: string) => call<HomeLinkInfo[]>('list_home_links', { homeId }),
  setHomeLink: (homeId: string, entry: string, target: string) =>
    call<void>('set_home_link', { homeId, entry, target }),
  clearHomeLink: (homeId: string, entry: string) =>
    call<void>('clear_home_link', { homeId, entry }),
  suggestHomeLinkTargets: (homeId: string, entry: string) =>
    call<HomeLinkSuggestion[]>('suggest_home_link_targets', { homeId, entry }),
  defaultDedicatedHomePath: (name: string) => call<string>('default_dedicated_home_path', { name }),

  listVersions: () => call<DshVersion[]>('list_versions'),
  fetchAvailableVersions: () => call<RemoteVersion[]>('fetch_available_versions'),
  loadVersionIcons: () => call<VersionIcons>('load_version_icons'),
  removeVersion: (id: string) => call<void>('remove_version', { id }),
  /** 后台安装本地版本，供启动器后续创建实例时复用。 */
  startDownloadVersionTask: (version: string) => call<string>('start_download_version_task', { version }),
  startRepairVersionTask: (versionId: string) => call<string>('start_repair_version_task', { version_id: versionId }),

  startCreateInstanceTask: (
    name: string,
    version: string,
    homeId: string | null,
    dedicated: boolean,
    dedicatedHomeName: string | null = null,
  ) =>
    call<string>('start_create_instance_task', {
      name,
      version,
      home_id: homeId,
      dedicated,
      dedicated_home_name: dedicatedHomeName,
    }),
  /** WSL distros available for WSL instances (issue #19); empty when WSL is unavailable. */
  listWslDistros: () => call<string[]>('list_wsl_distros'),
  /** Starts the WSL instance creation task: provisions node/pnpm/version + HOME inside the distro. */
  startCreateWslInstanceTask: (name: string, version: string, distro: string) =>
    call<string>('start_create_wsl_instance_task', { input: { name, version, distro } }),
  listTasks: () => call<TaskInfo[]>('list_tasks'),
  removeTask: (id: string) => call<void>('remove_task', { id }),
  cancelTask: (id: string) => call<void>('cancel_task', { id }),

  listInstances: () => call<DshInstance[]>('list_instances'),
  createInstance: (input: NewInstanceInput) => call<DshInstance>('create_instance', { input }),
  updateInstance: (input: DshInstance) => call<DshInstance>('update_instance', { input }),
  listWebInterfaces: () => call<WebInterface[]>('list_web_interfaces'),
  setInstanceWebAccess: (instanceId: string, access: WebAccess, port: number | null) =>
    call<DshInstance>('set_instance_web_access', { instance_id: instanceId, access, port }),
  getInstanceShareUrl: (id: string) => call<string>('get_instance_share_url', { id }),
  openInstanceShareUrl: (id: string) => call<void>('open_instance_share_url', { id }),
  setInstancePort: (instanceId: string, port: number | null) =>
    call<DshInstance>('set_instance_port', { instance_id: instanceId, port }),
  /** Sets the instance's TUI working directory; null or empty = DSH_HOME (issue #97). */
  setInstanceTuiCwd: (instanceId: string, path: string | null) =>
    call<DshInstance>('set_instance_tui_cwd', { instance_id: instanceId, path }),
  deleteInstance: (id: string) => call<void>('delete_instance', { id }),
  copyInstance: (input: CopyInstanceInput) => call<DshInstance>('copy_instance', { input }),
  /** Full-content copy into a new dedicated HOME (background task). */
  startCopyInstanceTask: (input: { source_id: string; name: string; home_name?: string | null }) =>
    call<string>('start_copy_instance_task', { input }),

  listProfiles: (homeId: string) => call<string[]>('list_profiles', { home_id: homeId }),
  createProfile: (homeId: string, name: string) =>
    call<string>('create_profile', { home_id: homeId, name }),
  copyProfile: (homeId: string, source: string, name: string) =>
    call<string>('copy_profile', { home_id: homeId, source, name }),
  renameProfile: (homeId: string, oldName: string, newName: string) =>
    call<string>('rename_profile', { home_id: homeId, old_name: oldName, new_name: newName }),
  deleteProfile: (homeId: string, name: string) =>
    call<void>('delete_profile', { home_id: homeId, name }),
  /** Sets an instance icon from a local image path or http(s) URL. */
  setInstanceIcon: (instanceId: string, source: string) =>
    call<void>('set_instance_icon', { instanceId, source }),
  /** Restores the launcher default icon for an instance. */
  clearInstanceIcon: (instanceId: string) => call<void>('clear_instance_icon', { instanceId }),
  /** Resolves the displayable icon (URL or data URL); null = launcher default. */
  readInstanceIcon: (instanceId: string) => call<string | null>('read_instance_icon', { instanceId }),
  /** Sets a custom launcher icon ("window" = title bar/taskbar, "tray") from a local image (issue #59). */
  setLauncherIcon: (kind: string, path: string) => call<void>('set_launcher_icon', { kind, path }),
  /** Restores a launcher icon to the default (issue #59). */
  clearLauncherIcon: (kind: string) => call<void>('clear_launcher_icon', { kind }),
  /** Reads a custom launcher icon as a data URL; null = default (issue #59). */
  readLauncherIcon: (kind: string) => call<string | null>('read_launcher_icon', { kind }),
  /** Lists skills in an instance HOME's skills directory. */
  listInstanceSkills: (homeId: string) => call<SkillInfo[]>('list_instance_skills', { homeId }),
  /** Opens the instance HOME's skills directory in the system file manager (issue #60). */
  openSkillsDirectory: (homeId: string) => call<string>('open_skills_directory', { homeId }),
  /** Exports the selected skills (on-disk entry names) into one ZIP archive (issue #61). */
  exportSkills: (homeId: string, entries: string[], target: string) =>
    call<void>('export_skills', { home_id: homeId, entries, target }),
  /** Reads the home's AGENTS.md (empty string when missing) (issue #57). */
  readAgentsMd: (homeId: string) => call<string>('read_agents_md', { home_id: homeId }),
  /** Writes the home's AGENTS.md (issue #57). */
  writeAgentsMd: (homeId: string, content: string) =>
    call<void>('write_agents_md', { home_id: homeId, content }),
  /** Heuristic crash-suspect plugin name for the crash dialog; null = unknown (issue #64). */
  guessCrashPlugin: (instanceId: string) => call<string | null>('guess_crash_plugin', { instance_id: instanceId }),
  /** Copies the instance's runtime log to a user-chosen path (issue #64). */
  exportInstanceLog: (instanceId: string, target: string) =>
    call<string>('export_instance_log', { instance_id: instanceId, target }),
  /** Installs skill(s) from a source repo URL; resolves to installed skill names. */
  installSkillRepo: (homeId: string, url: string) =>
    call<string[]>('install_skill_repo', { homeId, url }),
  /** Lists the skills a source repo offers (for the install picker). */
  listRepoSkills: (url: string) => call<RepoSkillInfo[]>('list_repo_skills', { url }),
  /** Compares recorded commits with remote HEADs; resolves to outdated skills. */
  checkSkillUpdates: (homeId: string) => call<SkillUpdateInfo[]>('check_skill_updates', { homeId }),
  /** Imports skills from a ZIP (root SKILL.md or top-level dirs with SKILL.md). */
  importSkillZip: (homeId: string, path: string) =>
    call<string[]>('import_skill_zip', { homeId, path }),
  /** Reinstalls a repo-sourced skill from its origin; resolves to the new version. */
  updateSkill: (homeId: string, name: string) => call<string>('update_skill', { homeId, name }),
  deleteSkill: (homeId: string, name: string) => call<void>('delete_skill', { homeId, name }),
  /** Imports a local SKILL.md into the HOME. */
  importSkillFile: (homeId: string, path: string) =>
    call<string>('import_skill_file', { homeId, path }),
  /** Creates a skill from pasted content (frontmatter auto-added when missing). */
  createSkill: (homeId: string, name: string, description: string, content: string) =>
    call<string>('create_skill', { homeId, name, description, content }),
  /**
   * MCP servers of one scope: `profile: null` reads `<HOME>/cordis.patch.yml`,
   * a profile name reads `<HOME>/profiles/<profile>/cordis.patch.yml`.
   */
  listMcpServers: (homeId: string, profile: string | null) =>
    call<McpServer[]>('list_mcp_servers', { homeId, profile }),
  /**
   * Creates or updates one MCP server; `originalId` names the row being edited
   * (null when adding). Rejects before writing when validation fails, and
   * resolves to the scope's servers as re-read from disk.
   */
  saveMcpServer: (homeId: string, profile: string | null, server: McpServer, originalId: string | null) =>
    call<McpServer[]>('save_mcp_server', { homeId, profile, server, originalId }),
  /** Deletes one MCP server row; resolves to the scope's remaining servers. */
  deleteMcpServer: (homeId: string, profile: string | null, id: string) =>
    call<McpServer[]>('delete_mcp_server', { homeId, profile, id }),
  /**
   * Built-in providers the installed catalogue can supply (issue #89). Read
   * from the instance's `@earendil-works/pi-ai` package, so the launcher offers
   * the same list DSH's own models page does.
   */
  listProviderCatalog: (instanceId: string) =>
    call<ProviderCatalog>('list_provider_catalog', { instanceId }),
  /**
   * Configured routes of one scope, DeepSeek card first (issue #89).
   * `profile: null` reads `<HOME>/cordis.patch.yml`; a profile name reads
   * `<HOME>/profiles/<profile>/cordis.patch.yml`.
   */
  listProviderRoutes: (homeId: string, profile: string | null, instanceId: string | null) =>
    call<ProviderRoute[]>('list_provider_routes', { homeId, profile, instanceId }),
  /**
   * Creates or updates one route (issue #89). `apiKey` travels separately and
   * is write-only: it is stored in `.credentials.yaml` and never read back.
   * Resolves to the scope's routes as re-read from disk.
   */
  saveProviderRoute: (
    homeId: string,
    profile: string | null,
    instanceId: string | null,
    route: ProviderRoute,
    originalId: string | null,
    apiKey: string,
  ) =>
    call<ProviderRoute[]>('save_provider_route', {
      homeId,
      profile,
      instanceId,
      route,
      originalId,
      apiKey,
    }),
  /** Deletes one route and its credential when nothing else refers to it. */
  deleteProviderRoute: (homeId: string, profile: string | null, instanceId: string | null, id: string) =>
    call<ProviderRoute[]>('delete_provider_route', { homeId, profile, instanceId, id }),
  /** Asks an endpoint which models it serves; built-ins skip the request. */
  discoverProviderModels: (input: DiscoverModelsInput) =>
    call<CatalogModel[]>('discover_provider_models', { input }),
  exportModpack: (input: ExportModpackInput) => call<string>('export_modpack', { input }),
  exportDshhomeModpack: (input: ExportDshhomeInput) =>
    call<string>('export_dshhome_modpack', { input }),
  inspectPackforgeExport: (input: InspectPackforgeExportInput) =>
    call<PackforgeExportChoices>('inspect_packforge_export', { input }),
  inspectPackforgeArchive: (input: InspectPackforgeArchiveInput) =>
    call<PackforgeArchive>('inspect_packforge_archive', { input }),
  listPackforgeResources: (input: PackforgeInstallTargetInput) =>
    call<PackforgeResourceList>('list_packforge_resources', { input }),
  previewPackforgeInstall: (input: PreviewPackforgeInstallInput) =>
    call<PackforgeInstallPlan>('preview_packforge_install', { input }),
  startPackforgeInstall: (input: { plan_id: string; resolutions?: Record<string, 'upstream'> }) =>
    call<string>('start_packforge_install', { input }),
  discardPackforgeArchive: (archiveId: string) =>
    call<void>('discard_packforge_archive', { input: { archive_id: archiveId } }),
  listPackforgeInstallations: (instanceId: string) =>
    call<PackforgeInstallation[]>('list_packforge_installations', { input: { instance_id: instanceId } }),
  getPackforgeMarketDetail: (id: string) =>
    call<ModpackManifest>('get_packforge_market_detail', { input: { id } }),
  /** Pre-reads a modpack's manifest before installing (for the confirm dialog). */
  readModpackManifest: (source: string) => call<ModpackManifest>('read_modpack_manifest', { source }),
  /** Fetches the PackForge modpack market index (issue #17). */
  fetchModpackMarket: () => call<MarketModpack[]>('fetch_modpack_market'),
  /** Cold-start deep link from process argv (null when launched normally). */
  pendingDeepLink: () => call<string | null>('pending_deep_link'),
  /** Writes a Windows .url shortcut launching an instance via dsh-launcher://launch. */
  createLaunchShortcut: (instanceId: string, profile: string, destPath: string) =>
    call<void>('create_launch_shortcut', { instanceId, profile, destPath }),
  /** Imports a modpack (.dspack / legacy .tgz path or URL) as a background task creating a new instance. */
  startImportModpackTask: (input: ImportModpackInput) =>
    call<string>('start_import_modpack_task', { input }),

  startInstance: (id: string, profile: string) => call<void>('start_instance', { id, profile }),
  /** Opens the frameless early-loading window for an instance launch. */
  openEarlyLoading: (instanceId: string) =>
    call<void>('open_early_loading_window', { instance_id: instanceId }),
  /** Closes the early-loading window (e.g. once the DSH window is up). */
  closeEarlyLoading: (instanceId: string) =>
    call<void>('close_early_loading_window', { instance_id: instanceId }),
  /** Title/profile context rendered by the early-loading window. */
  getEarlyLoadingContext: (instanceId: string) =>
    call<EarlyLoadingContext>('get_early_loading_context', { instance_id: instanceId }),
  /** Reports a launch-stage update to the early-loading window. */
  reportLaunchStage: (instanceId: string, stage: LaunchStage, percent?: number, detail?: string) =>
    call<void>('report_launch_stage', {
      instance_id: instanceId,
      stage,
      percent: percent ?? null,
      detail: detail ?? null,
    }),
  /** Forwards the compatibility report to the early-loading window (rendered inline there). */
  reportLaunchCompat: (instanceId: string, report: CompatibilityReport) =>
    call<void>('report_launch_compat', { instance_id: instanceId, report_json: JSON.stringify(report) }),
  /** Cancels a launch in progress (stops the spawned process if any). */
  cancelInstanceLaunch: (instanceId: string) =>
    call<void>('cancel_instance_launch', { instance_id: instanceId }),
  checkInstanceHealth: (instanceId: string, profile: string) =>
    call<DoctorReport>('check_instance_health', { instance_id: instanceId, profile }),
  checkPluginCompatibility: (instanceId: string, profile: string) =>
    call<CompatibilityReport>('check_plugin_compatibility', { instance_id: instanceId, profile }),
  startCompatibleInstance: (id: string, profile: string) =>
    call<CompatibilityReport>('start_compatible_instance', { id, profile }),
  stopInstance: (id: string) => call<void>('stop_instance', { id }),
  openInstanceWindow: (id: string) => call<void>('open_instance_window', { id }),
  /** Opens an external http(s) URL in the system browser. */
  openExternal: (url: string) => call<void>('open_external', { url }),
  listInstanceStatus: () => call<InstanceStatus[]>('list_instance_status'),

  getSettings: () => call<LauncherSettings>('get_settings'),
  getCuaSettings: () => call<CuaSettings>('get_cua_settings'),
  updateCuaSettings: (patch: { autoComplete?: boolean; root?: string | null }) =>
    call<CuaSettings>('update_cua_settings', patch),
  listCuaReleases: () => call<CuaRelease[]>('list_cua_releases'),
  startDownloadCuaTask: (version: string) => call<string>('start_download_cua_task', { version }),
  updateSettings: (settings: Partial<LauncherSettings> & { proxy_password?: string }) => call<LauncherSettings>('update_settings', { settings }),
  saveBrowserSettings: (instanceId: string | null, browser: BrowserOverrides, password?: string) =>
    call<void>('save_browser_settings', { instanceId, browser, password }),
  getProxyPasswordStatus: (scope: ProxyPasswordScope, instanceId: string | null = null) =>
    call<boolean>('get_proxy_password_status', { scope, instanceId }),
  fetchNews: (source: string) => call<string>('fetch_news', { source }),

  /** Starts the one-click Node.js install background task (issue #23). */
  startInstallNodeTask: () => call<string>('start_install_node_task'),
  /**
   * Reinstalls over a managed runtime that exists but is incomplete (issue
   * #101). Refused by the backend when the runtime is already complete.
   */
  repairManagedNode: () => call<string>('start_install_node_task', { repair: true }),
  /** Checks GitHub for a newer launcher release on the given channel. */
  checkLauncherUpdate: (channel: 'dev' | 'release' = 'dev') =>
    call<LauncherUpdateInfo>('check_launcher_update', { channel }),
  /** "Never remind" on the update notice: suppresses exactly this version. */
  dismissUpdateVersion: (version: string) =>
    call<void>('dismiss_update_version', { version }),
  /** The launcher's own data directory (shown next to the open button). */
  getLauncherDirectory: () => call<string>('get_launcher_directory'),
  /** Opens a folder picker for relocating the data dir (issue #43). */
  pickDataDir: () => call<string>('pick_data_dir'),
  /** Validates the chosen directory and writes the pending pointer file. */
  commitDataDir: (path: string) => call<string>('commit_data_dir', { path }),
  /** Where the data dir came from: \"env\" | \"pointer\" | \"default\". */
  getDataDirSource: () => call<DataDirInfo>('get_data_dir_source'),
  /** Opens the launcher data directory in the system file manager. */
  openLauncherDirectory: () => call<string>('open_launcher_directory'),
  /** Reveals the launcher runtime log (latest.log) with the file selected. */
  openLauncherLog: () => call<string>('open_launcher_log'),
  /** Reveals one instance's runtime log with the file selected. */
  openInstanceLog: (instanceId: string) => call<string>('open_instance_log', { instanceId }),
  /** Reads the tail of one instance's runtime log (launch-failure dialog). */
  readInstanceLogTail: (instanceId: string, maxLines = 30) =>
    call<string[]>('read_instance_log_tail', { instanceId, maxLines }),
  /** Opens an instance's DSH_HOME directory in the file manager. */
  openInstanceDirectory: (instanceId: string) =>
    call<string>('open_instance_directory', { instanceId }),
  /** The running launcher's own version (stamped at build time by CI). */
  async getLauncherVersion(): Promise<string> {
    if (isTauri) {
      const { getVersion } = await import('@tauri-apps/api/app')
      return getVersion()
    }
    return '0.2.0-dev.1'
  },

  // Plugin marketplace
  fetchPluginMarket: (query?: string) => call<MarketResult>('fetch_plugin_market', { query: query ?? null }),
  /** The configurable plugin source registry (issue #plugin-sources). */
  listPluginSources: () => call<PluginSourceConfig[]>('list_plugin_sources'),
  fetchPluginVersions: (pluginId: string, channel: PluginChannel, page = 1, repo?: string) =>
    call<PluginVersionPage>('fetch_plugin_versions', { plugin_id: pluginId, channel, page, repo: repo ?? null }),
  listInstalledPlugins: (instanceId: string, profile: string) =>
    call<InstalledPlugin[]>('list_installed_plugins', { instance_id: instanceId, profile }),
  /** Checks each installed npm plugin against the registry's latest dist-tag (issue #27). */
  checkPluginUpdates: (instanceId: string, profile: string) =>
    call<PluginUpdateInfo[]>('check_plugin_updates', { instance_id: instanceId, profile }),
  setPluginsEnabled: (input: SetPluginsEnabledInput) => call<void>('set_plugins_enabled', { input }),
  uninstallPlugin: (input: UninstallPluginInput) => call<void>('uninstall_plugin', { input }),
  startInstallPluginTask: (input: InstallPluginInput) => call<string>('start_install_plugin_task', { input }),
  /** Installs a plugin from a local .tgz tarball (file picker / drag-drop). */
  startInstallPluginFileTask: (instanceId: string, profile: string, path: string) =>
    call<string>('start_install_plugin_file_task', { instance_id: instanceId, profile, path }),

  // Embedded terminal (PTY session)
  startTerminalSession: (input: StartTerminalInput) =>
    call<TerminalStatus>('start_terminal_session', { input }),
  writeTerminalInput: (input: TerminalIpcInput) =>
    call<void>('write_terminal_input', { input }),
  resizeTerminalSession: (input: TerminalIpcInput) =>
    call<void>('resize_terminal_session', { input }),
  closeTerminalSession: (input: TerminalIpcInput) =>
    call<void>('close_terminal_session', { input }),
  async onTerminalData(cb: Listener<TerminalData>): Promise<() => void> {
    if (isTauri) {
      const { listen } = await import('@tauri-apps/api/event')
      const un = await listen<TerminalData>('terminal://data', (e) => cb(e.payload))
      return un
    }
    terminalDataListeners.add(cb)
    return () => terminalDataListeners.delete(cb)
  },
  async onTerminalStatus(cb: Listener<TerminalStatus>): Promise<() => void> {
    if (isTauri) {
      const { listen } = await import('@tauri-apps/api/event')
      const un = await listen<TerminalStatus>('terminal://status', (e) => cb(e.payload))
      return un
    }
    terminalStatusListeners.add(cb)
    return () => terminalStatusListeners.delete(cb)
  },

  // TUI instance sessions (issue #31)
  listProfileInfos: (homeId: string) => call<ProfileInfo[]>('list_profile_infos', { home_id: homeId }),
  startTuiSession: (input: TuiSessionInput) => call<void>('start_tui_session', { input }),
  writeTuiInput: (input: TuiWriteInput) => call<void>('write_tui_input', { input }),
  resizeTuiSession: (input: TuiSessionInput) => call<void>('resize_tui_session', { input }),

  // Local environment scan / import (issue #31)
  scanLocalDsh: () => call<ScanReport>('scan_local_dsh'),
  validateLocalVersion: (dir: string) => call<ScannedVersion>('validate_local_version', { dir }),
  importScanned: (input: ImportScannedInput) => call<ImportReport>('import_scanned', { input }),
  detectExternalRunning: () => call<ExternalStatus[]>('detect_external_running'),
  async onTuiData(cb: Listener<TuiData>): Promise<() => void> {
    if (isTauri) {
      const { listen } = await import('@tauri-apps/api/event')
      const un = await listen<TuiData>('tui://data', (e) => cb(e.payload))
      return un
    }
    // Browser preview: no live session; nothing to stream.
    return () => {}
  },

  async onInstanceStatus(cb: Listener<InstanceStatus>): Promise<() => void> {
    if (isTauri) {
      const { listen } = await import('@tauri-apps/api/event')
      const un = await listen<InstanceStatus>('instance://status', (e) => cb(e.payload))
      return un
    }
    statusListeners.add(cb)
    return () => statusListeners.delete(cb)
  },

  async onTaskProgress(cb: Listener<TaskProgress>): Promise<() => void> {
    if (isTauri) {
      const { listen } = await import('@tauri-apps/api/event')
      const un = await listen<TaskProgress>('task://progress', (e) => cb(e.payload))
      return un
    }
    taskProgressListeners.add(cb)
    return () => taskProgressListeners.delete(cb)
  },

  /** Early-loading window: stage updates forwarded via report_launch_stage. */
  async onEarlyLoadingProgress(cb: Listener<EarlyLoadingProgress>): Promise<() => void> {
    if (isTauri) {
      const { listen } = await import('@tauri-apps/api/event')
      const un = await listen<EarlyLoadingProgress>('early-loading://progress', (e) => cb(e.payload))
      return un
    }
    // Browser preview: no launch pipeline; nothing to stream.
    return () => {}
  },

  /** Early-loading window: compatibility report forwarded via report_launch_compat. */
  async onEarlyLoadingCompat(cb: Listener<CompatibilityReport>): Promise<() => void> {
    if (isTauri) {
      const { listen } = await import('@tauri-apps/api/event')
      const un = await listen<CompatibilityReport>('early-loading://compatibility', (e) => cb(e.payload))
      return un
    }
    return () => {}
  },

  async onTaskLog(cb: Listener<TaskLog>): Promise<() => void> {
    if (isTauri) {
      const { listen } = await import('@tauri-apps/api/event')
      const un = await listen<TaskLog>('task://log', (e) => cb(e.payload))
      return un
    }
    taskLogListeners.add(cb)
    return () => taskLogListeners.delete(cb)
  },
}
