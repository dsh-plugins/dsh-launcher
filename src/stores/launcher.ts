import { defineStore } from 'pinia'
import { defaultBrowserSettings } from '@/api/types'
import { api } from '@/api'
import type {
  DshHome,
  DshInstance,
  DshVersion,
  ExternalStatus,
  InstanceStatus,
  LauncherSettings,
  MarketModpack,
  MarketPlugin,
  MarketSourceWarning,
  PluginChannel,
  PluginSource,
  PluginSourceConfig,
  PluginVersionInfo,
  RemoteVersion,
  RuntimeStatus,
  TaskInfo,
  VersionIcons,
} from '@/api/types'

/** Wizard state carried across the plugin install flow. */
export interface PluginWizardState {
  plugin: MarketPlugin
  channel: PluginChannel
  version: PluginVersionInfo | null
}

/** Context handed to the modpack export page. */
export interface ModpackExportState {
  /** Instance id (for navigating back to the editor). */
  instanceId: string
  homeId: string
  profile: string
  /** Instance display name used as the default displayName field. */
  displayName: string
}

/** Context handed to the multi-profile (dshhome) modpack export page. */
export interface ModpackExportMultiState {
  instanceId: string
  homeId: string
  /** Instance display name used as the default displayName field. */
  displayName: string
  /** Instance's default profile (pre-selected and the default defaultProfile). */
  defaultProfile?: string
}

interface LauncherState {
  homes: DshHome[]
  versions: DshVersion[]
  instances: DshInstance[]
  settings: LauncherSettings
  statusById: Record<string, InstanceStatus>
  tasks: Record<string, TaskInfo>
  remoteVersions: RemoteVersion[]
  versionIcons: VersionIcons
  remoteLoading: boolean
  runtime: RuntimeStatus | null
  marketPlugins: MarketPlugin[]
  marketWarnings: MarketSourceWarning[]
  marketError: string | null
  marketLoading: boolean
  marketLoadedAt: number | null
  /** Configurable plugin catalog sources (issue #plugin-sources). */
  pluginSources: PluginSourceConfig[]
  pluginSourcesLoadedAt: number | null
  /** Search box of the plugin market page, persisted across navigations. */
  pluginMarketSearch: string
  pluginMarketPage: number
  /** Source filter ('' = all, else a source id) of the market page. */
  pluginMarketSource: PluginSource | ''
  /** Scroll offset of the plugin market page's scrollbar, in px. */
  pluginMarketScrollTop: number
  /** PackForge modpack market index entries (issue #17). */
  marketModpacks: MarketModpack[]
  modpackMarketLoading: boolean
  modpackMarketLoadedAt: number | null
  /** Search box of the modpack market page, persisted across navigations. */
  modpackMarketSearch: string
  modpackMarketPage: number
  pluginWizard: PluginWizardState | null
  modpackExport: ModpackExportState | null
  modpackExportMulti: ModpackExportMultiState | null
  /** Instances running outside the launcher (issue #31): id → info. */
  externals: Record<string, ExternalStatus>
  /** Profile currently selected on the launch (Home) page; the plugin
   * install wizard preselects it (session-scoped). */
  homeProfile: string | null
  /** Incremented whenever a background task is queued from a page that
   * stays put; App.vue plays the fly-to-tasks animation on change. */
  taskFlyTick: number
  /** Last failed launch (sync error or unexpected exit) for the error dialog. */
  launchError: { instanceId: string; message: string; exitCode: number | null } | null
  loaded: boolean
}

export const useLauncherStore = defineStore('launcher', {
  state: (): LauncherState => ({
    homes: [],
    versions: [],
    instances: [],
    settings: {
      locale: 'zh-CN',
      minimize_to_tray: true,
      autostart: false,
      last_instance_id: null,
      news_enabled: true,
      news_source: 'https://dsh-plug.in/api/news.md',
      theme: 'system',
      log_level: 'info',
      skill_repos: [],
      plugin_sources: [],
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
      update_channel: 'dev',
      update_suppressed: [],
      silent_autostart: false,
      autostart_instances: [],
      autostart_open_windows: true,
    },
    statusById: {},
    tasks: {},
    remoteVersions: [],
    versionIcons: { chat: null, platform: null },
    remoteLoading: false,
    runtime: null,
    marketPlugins: [],
    marketWarnings: [],
    marketError: null,
    marketLoading: false,
    marketLoadedAt: null,
    pluginSources: [],
    pluginSourcesLoadedAt: null,
    pluginMarketSearch: '',
    pluginMarketPage: 1,
    pluginMarketSource: '' as PluginSource | '',
    pluginMarketScrollTop: 0,
    marketModpacks: [],
    modpackMarketLoading: false,
    modpackMarketLoadedAt: null,
    modpackMarketSearch: '',
    modpackMarketPage: 1,
    pluginWizard: null,
    modpackExport: null,
    modpackExportMulti: null,
    externals: {},
    homeProfile: null,
    taskFlyTick: 0,
    launchError: null,
    loaded: false,
  }),

  getters: {
    versionById: (s) => (id: string) => s.versions.find((v) => v.id === id),
    homeById: (s) => (id: string) => s.homes.find((h) => h.id === id),
    instanceById: (s) => (id: string) => s.instances.find((i) => i.id === id),
    statusOf: (s) => (id: string): InstanceStatus =>
      s.statusById[id] ?? { id, state: 'stopped', url: null, profile: null, exit_code: null },
    /** Info about an externally running instance (issue #31), if detected. */
    externalOf: (s) => (id: string): ExternalStatus | undefined => s.externals[id],
    taskList: (s) => Object.values(s.tasks).sort((a, b) => b.created_at - a.created_at),
    // A queued task is pending work too, so both counts treat it as active.
    runningTaskCount: (s) =>
      Object.values(s.tasks).filter((t) => t.state === 'running' || t.state === 'queued').length,
    instanceNameBusy: (s) => (name: string) =>
      Object.values(s.tasks).some(
        (t) => (t.state === 'running' || t.state === 'queued') && t.instance_name === name,
      ),
    downloadVersionBusy: (s) => (version: string) =>
      Object.values(s.tasks).some(
        (t) => t.kind === 'download-version' && t.version === version &&
          (t.state === 'running' || t.state === 'queued'),
      ),
    repairVersionBusy: (s) => (versionId: string) =>
      Object.values(s.tasks).some(
        (task) => task.kind === 'repair-version' && task.version_id === versionId &&
          (task.state === 'running' || task.state === 'queued'),
      ),
  },

  actions: {
    async loadVersionIcons() {
      try {
        this.versionIcons = await api.loadVersionIcons()
      } catch {
        // 仅用于装饰，无法加载时继续显示版本页的默认图标。
      }
    },

    async init() {
      // Attach the status listener BEFORE the initial snapshot fetch, and
      // buffer events until the snapshot is applied. Otherwise an exit event
      // fired between fetch and listener attach is lost, leaving the UI
      // showing "running" for a process the backend already forgot (stop then
      // reported "实例未在运行").
      const pending: InstanceStatus[] = []
      let live = false
      const applyStatus = (st: InstanceStatus) => {
        if (st.state === 'stopped' || st.state === 'exited') {
          delete this.statusById[st.id]
          // Unexpected FAILURE exit (not a user-initiated stop): surface a
          // dialog with the error and the log tail (issue #30). A clean exit
          // (code 0) is a normal shutdown — e.g. typing `exit` in a TUI
          // terminal — and must not trigger the dialog. A null exit code
          // means the waiter could not capture it, which is still worth
          // reporting for the launch-failure use case.
          if (st.state === 'exited' && st.exit_code !== 0) {
            this.reportLaunchError({ instanceId: st.id, message: '', exitCode: st.exit_code })
          }
        } else {
          this.statusById[st.id] = st
          // The launcher is now driving this instance, so it is no longer
          // "running externally" (issue #31): drop a stale external badge.
          delete this.externals[st.id]
        }
      }
      await api.onInstanceStatus((st) => {
        if (live) applyStatus(st)
        else pending.push(st)
      })

      const [homes, versions, instances, settings, statuses, tasks, runtime, externals] =
        await Promise.all([
          api.listHomes(),
          api.listVersions(),
          api.listInstances(),
          api.getSettings(),
          api.listInstanceStatus(),
          api.listTasks(),
          api.getRuntimeStatus(),
          api.detectExternalRunning(),
        ])
      this.homes = homes
      this.versions = versions
      this.instances = instances
      this.settings = settings
      this.statusById = Object.fromEntries(statuses.map((st) => [st.id, st]))
      this.tasks = Object.fromEntries(tasks.map((t) => [t.id, t]))
      this.runtime = runtime
      this.externals = Object.fromEntries(externals.map((e) => [e.id, e]))
      this.loaded = true
      live = true
      pending.forEach(applyStatus)

      await api.onTaskProgress(async (p) => {
        const existing = this.tasks[p.id]
        if (existing) {
          existing.state = p.state
          existing.percent = p.percent
          existing.message = p.message
          existing.instance_id = p.instance_id
        } else {
          // 任务列表可能晚于进度事件返回，事件本身不包含任务类型。
          this.tasks[p.id] = {
            id: p.id,
            kind: '',
            label: '',
            version: '',
            state: p.state,
            percent: p.percent,
            created_at: Date.now(),
            message: p.message,
            instance_id: p.instance_id,
            instance_name: null,
            logs: [],
          }
        }
        if (p.state !== 'done') {
          return
        }
        try {
          if (p.instance_id) {
            await Promise.all([this.refreshInstances(), this.refreshVersions(), this.refreshHomes()])
          } else if (!existing?.kind || existing.kind === 'download-version') {
            const task = existing?.kind ? existing : (await api.listTasks()).find((task) => task.id === p.id)
            if (task && this.tasks[p.id]?.kind === '') {
              this.tasks[p.id] = task
            }
            if (task?.kind === 'download-version') {
              await this.refreshVersions()
            }
          }
        } catch (e) {
          console.error(`刷新已完成任务 ${p.id} 对应的列表失败`, e)
        }
      })

      await api.onTaskLog((l) => {
        const existing = this.tasks[l.id]
        if (!existing) return
        if (existing.logs.length >= 1000) existing.logs.shift()
        existing.logs.push(l.line)
      })
    },

    async refreshInstances() {
      this.instances = await api.listInstances()
    },
    async refreshVersions() {
      this.versions = await api.listVersions()
    },
    async refreshHomes() {
      this.homes = await api.listHomes()
    },
    async refreshSettings() {
      this.settings = await api.getSettings()
    },
    async refreshTasks() {
      const tasks = await api.listTasks()
      this.tasks = Object.fromEntries(tasks.map((t) => [t.id, t]))
    },

    async checkRuntime() {
      this.runtime = await api.getRuntimeStatus()
    },

    /** Plays the fly-to-tasks animation on pages that queue a task without
     * navigating away (App.vue watches taskFlyTick). */
    notifyTaskQueued() {
      this.taskFlyTick += 1
    },

    /** Waits for the instance to report `running` with a URL, then opens its
     * window. TUI instances run without a URL — the backend already opened
     * their terminal window in `start_instance`, so reaching running is done. */
    async openWindowWhenReady(id: string) {
      const deadline = Date.now() + 120_000
      for (;;) {
        const st = this.statusOf(id)
        if (st.state === 'running' && st.url) {
          await api.openInstanceWindow(id)
          return
        }
        if (st.state === 'running' && !st.url) {
          // TUI: running without a URL; the terminal window is already open.
          return
        }
        if (st.state === 'exited' || Date.now() > deadline) {
          // Last attempt: surface the backend's own error if it is not ready.
          await api.openInstanceWindow(id)
          return
        }
        await new Promise((r) => setTimeout(r, 500))
      }
    },

    async refreshRemoteVersions() {
      if (this.remoteLoading) {
        return
      }
      this.remoteLoading = true
      try {
        this.remoteVersions = await api.fetchAvailableVersions()
      } finally {
        this.remoteLoading = false
      }
    },

    /** 保留来源警告，成功刷新后替换旧结果，整体请求失败时保留已有目录。 */
    async refreshMarketPlugins(force = false) {
      if (this.marketLoading) { return }
      if (!force && this.marketPlugins.length > 0 && this.marketLoadedAt) { return }
      this.marketLoading = true
      this.marketError = null
      try {
        const result = await api.fetchPluginMarket()
        this.marketPlugins = result.plugins
        this.marketWarnings = result.warnings
        this.marketLoadedAt = Date.now()
      } catch (error) {
        this.marketError = String(error)
      } finally {
        this.marketLoading = false
      }
    },

    /** Load the configurable plugin source registry (cached until force=true). */
    async refreshPluginSources(force = false) {
      if (!force && this.pluginSources.length > 0 && this.pluginSourcesLoadedAt) { return }
      this.pluginSources = await api.listPluginSources()
      this.pluginSourcesLoadedAt = Date.now()
    },

    /** Load the PackForge modpack market index (issue #17; cached until
     * force=true). Errors propagate so the page can show its retry alert. */
    async refreshModpackMarket(force = false) {
      if (this.modpackMarketLoading) return
      if (!force && this.marketModpacks.length > 0 && this.modpackMarketLoadedAt) return
      this.modpackMarketLoading = true
      try {
        this.marketModpacks = await api.fetchModpackMarket()
        this.modpackMarketLoadedAt = Date.now()
      } finally {
        this.modpackMarketLoading = false
      }
    },

    /** Opens the launch-failure dialog (sync error or unexpected exit). */
    reportLaunchError(payload: { instanceId: string; message: string; exitCode: number | null }) {
      this.launchError = payload
    },
    dismissLaunchError() {
      this.launchError = null
    },
  },
})
