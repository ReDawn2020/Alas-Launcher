export type Phase =
  | "checking"
  | "update_available"
  | "updating"
  | "idle"
  | "deploying"
  | "starting"
  | "running"
  | "stopping"
  | "repairing"
  | "cancelling"
  | "error";
export type Operation = "check" | "update" | "deploy" | "start" | "stop" | "repair";
export interface Progress {
  title: string;
  detail: string;
  subtitle: string;
  progress: number;
  uv_progress?: { progress: number; detail: string; task_id: number };
  is_error: boolean;
  terminal: boolean;
  sequence: number;
}
export interface CrashReport {
  code: number | null;
  /** 人话一句话崩溃原因。 */
  summary: string;
  /** 原始日志/Traceback，可展开查看。 */
  detail: string;
}
export interface ConflictProcess {
  pid: number;
  name: string;
  reason: string;
  allowed: boolean;
}
export interface Snapshot {
  sequence: number;
  task_id: number;
  phase: Phase;
  operation: Operation | null;
  update_version: string | null;
  /** 更新清单中的更新说明，缺省为 null。 */
  update_notes: string | null;
  update_checked: boolean;
  backend_running: boolean;
  deployment_required: boolean;
  progress: Progress | null;
  error: string | null;
  error_code: number | null;
  error_hint: string | null;
  /** 后端崩溃报告（启动失败/运行期意外退出时填充）。 */
  crash: CrashReport | null;
  connection_error: string | null;
  message: string | null;
  conflict: ConflictProcess[] | null;
  can_start: boolean;
  can_start_offline?: boolean;
  can_deploy: boolean;
  can_repair: boolean;
  can_stop: boolean;
  can_check: boolean;
  can_update: boolean;
  can_cancel: boolean;
}
export interface Context {
  locale: string;
  version: string;
  platform: string;
  /** 仓库是否已定位到 gui.py 或保存过仓库地址；false 时首页首次引导填写仓库。 */
  repositoryConfigured: boolean;
}
export interface LauncherSettings {
  launchOnStartup: boolean;
  autoStartService: boolean;
  skipRepositoryUpdate: boolean;
  skipLauncherCheck: boolean;
  buildFrontend: boolean;
  keepWebviewOnTray: boolean;
  reducedMotion: boolean;
  disableBackgroundVideo: boolean;
  preventSleep: boolean;
  /** 背景音乐使用背景视频自身的音轨。 */
  audioEnabled: boolean;
  systemNotifications: boolean;
  language: string | null;
  accentColor: string | null;
  customBackgroundImage: string | null;
  customBackgroundVideo: string | null;
  downloadSource: "auto" | "cnb" | "github";
  pythonSource: "auto" | "nju" | "ustc" | "npmmirror" | "aliyun" | "cnb" | "astral";
  nodejsSource: "auto" | "official" | "npmmirror" | "nju";
  pypiSource: "auto" | "pypi" | "tsinghua" | "ustc" | "aliyun" | "tencent" | "huawei" | "nju";
  /** 是否启用本地代理；关闭时即使填了地址也直连。 */
  useProxy: boolean;
  /** 可选本地代理地址（如 http://127.0.0.1:10809），留空表示直连。 */
  proxy: string | null;
}
export interface RepositorySettings {
  url: string;
  branch: string;
}

/** 安装目录里已有的文件/记录。 */
export interface DirectoryState {
  base: string;
  repository: string;
  data: string;
  hasGui: boolean;
  hasGit: boolean;
  complete: boolean;
  hasSettings: boolean;
  hasEnvironment: boolean;
  hasTools: boolean;
}

/** 设置页“指定目录”：saved 为空表示使用 exe 旁的 .alas/Alas，resolved/dataDir 是本次进程实际位置。 */
export interface RepositoryDirectory {
  saved: string;
  resolved: string;
  dataDir: string;
  warning: string | null;
  /** 保存的安装目录是否已在本次进程生效；false 表示需要重启启动器。 */
  applied: boolean;
  detected: DirectoryState | null;
}

/** 启动器自更新状态（来自自建清单）。 */
export interface UpdateStatus {
  current: string;
  latest: string | null;
  notes: string | null;
  url: string | null;
  available: boolean;
  configured: boolean;
}

/** Legacy update fields may still arrive, but never control this UI. */
export const displayPhase = (phase?: Phase) =>
  phase === "checking" || phase === "updating" || phase === "update_available"
    ? "idle"
    : phase ?? "idle";

export const busy = (s: Snapshot) =>
  [
    "deploying",
    "starting",
    "stopping",
    "repairing",
    "cancelling",
  ].includes(s.phase);
export function acceptSnapshot(
  current: Snapshot | null,
  next: Snapshot,
): Snapshot | null {
  return Number.isSafeInteger(next.sequence) &&
    next.sequence >= 0 &&
    (!current || next.sequence > current.sequence)
    ? next
    : current;
}
