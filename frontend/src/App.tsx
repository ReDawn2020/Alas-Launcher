// Content rank: launch action > service/task status > version and logs.
// WinUI 3 / Fluent 2 look via official @fluentui/react-components; layout
// tokens (Mica backdrop, hero ramp, spacing) stay in launcher.module.css.
// One primary action per state, all state logic identical to before.
import { lazy, Suspense, useEffect, useMemo, useRef, useState, type ComponentType } from "react";
import { Button, Spinner } from "@fluentui/react-components";
import { convertFileSrc } from "@tauri-apps/api/core";
import {
  ArrowClockwise16Filled,
  ArrowClockwise16Regular,
  ArrowDownload16Regular,
  ArrowLeft16Regular,
  DismissRegular,
  ErrorCircle16Regular,
  FullScreenMaximizeRegular,
  Info16Regular,
  Open16Filled,
  Play16Filled,
  Settings16Regular,
  Stop16Regular,
  SubtractRegular,
  Wrench16Filled,
  Wrench16Regular,
} from "@fluentui/react-icons";
import { command, getContext, native, SETTINGS_CHANGED_EVENT, subscribe, type SettingsChangedDetail } from "./bridge";
import { translator, type Key } from "./i18n";
import { acceptSnapshot, busy, displayPhase, type ConflictProcess, type Context, type LauncherSettings, type Snapshot } from "./types";

// 启动阶段在取消按钮上方轮播的小贴士，第一条是双击取消说明。
const TIP_KEYS: Key[] = Array.from({ length: 2 }, (_, index) => `tip_${index}` as Key);
const TIP_INTERVAL_MS = 2000;
import { Confirm } from "./Confirm";

import background from "../../bg/bg.mp4";
import backgroundPoster from "../../bg/loading.webp";
import styles from "./launcher.module.css";

const ErrorDialog = lazy(() => import("./ErrorDialog").then(m => ({ default: m.ErrorDialog })));
const SettingsDialog = lazy(() => import("./SettingsDialog").then(m => ({ default: m.SettingsDialog })));

const mainIcons: Record<string, ComponentType> = {
  launcher_start: Play16Filled,
  launcher_deploy: ArrowDownload16Regular,
  launcher_open_webui: Open16Filled,
  launcher_repair: Wrench16Filled,
  retry_backend_connection: ArrowClockwise16Filled,
};

export function App({ defaultAccentColor = "#4cc2ff" }: { defaultAccentColor?: string } = {}) {
  const [context, setContext] = useState<Context>({
    locale: "zh-CN",
    version: "",
    platform: "windows",
    repositoryConfigured: true,
  });
  const [state, setState] = useState<Snapshot | null>(null);
  const [dialog, setDialog] = useState<"repair" | "close" | null>(null);
  const [pending, setPending] = useState(false);
  const [bridgeError, setBridgeError] = useState("");
  const [actionError, setActionError] = useState("");
  const [armCancel, setArmCancel] = useState(false);
  const [tipIndex, setTipIndex] = useState(0);
  const [errorDialogOpen, setErrorDialogOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [conflicts, setConflicts] = useState<ConflictProcess[] | null>(null);
  const [killConfirmOpen, setKillConfirmOpen] = useState(false);
  const video = useRef<HTMLVideoElement>(null);
  const [localeOverride, setLocaleOverride] = useState<string | null>(null);
  const [reducedMotion, setReducedMotion] = useState(false);
  const [audioEnabled, setAudioEnabled] = useState(false);
  const [disableBackgroundVideo, setDisableBackgroundVideo] = useState(false);
  const [mediaPrefsLoaded, setMediaPrefsLoaded] = useState(false);
  const [customBackgroundImage, setCustomBackgroundImage] = useState<string | null>(null);
  const [customBackgroundVideo, setCustomBackgroundVideo] = useState({
    path: null as string | null,
    revision: 0,
  });
  const [failedVideoSrc, setFailedVideoSrc] = useState<string | null>(null);
  const [backgroundRevision, setBackgroundRevision] = useState(0);
  const customVideoSrc = native && customBackgroundVideo.path
    ? `${convertFileSrc(customBackgroundVideo.path)}?v=${customBackgroundVideo.revision}`
    : null;
  const videoFailed = customVideoSrc !== null && customVideoSrc === failedVideoSrc;
  const videoSrc = !videoFailed && customVideoSrc ? customVideoSrc : background;
  const posterSrc = native && customBackgroundImage
    ? `${convertFileSrc(customBackgroundImage)}?v=${backgroundRevision}`
    : backgroundPoster;
  const t = useMemo(
    () => translator(localeOverride ?? context.locale),
    [localeOverride, context.locale],
  );
  const acknowledged = useRef(false);
  useEffect(() => {
    if (native && state && context.version && mediaPrefsLoaded && !acknowledged.current) {
      acknowledged.current = true;
      void command("launcher_ready").catch((error) => setBridgeError(String(error)));
    }
  }, [state, context.version, mediaPrefsLoaded]);
  const connection = location.hash.startsWith("#/connection-error");
  useEffect(() => {
    document.documentElement.lang = localeOverride ?? context.locale;
  }, [localeOverride, context.locale]);
  useEffect(() => {
    let disposed = false;
    let cleanup: (() => void) | undefined;
    getContext()
      .then((c) => {
        if (!disposed) {
          setContext(c);
          // 首次启动且尚未配置仓库时，自动打开设置窗口引导填写地址与分支。
          if (c.repositoryConfigured === false) setSettingsOpen(true);
        }
      })
      .catch((e) => setBridgeError(String(e)));
    // 保存事件已有完整快照；无快照的旧事件仍回退到读取数据库。
    const applySettings = (s: LauncherSettings, refreshImage = false) => {
      if (disposed) return;
      setLocaleOverride(s?.language ?? null);
      setReducedMotion(!!s?.reducedMotion);
      setAudioEnabled(!!s?.audioEnabled);
      setDisableBackgroundVideo(!!s?.disableBackgroundVideo);
      setCustomBackgroundImage(s?.customBackgroundImage ?? null);
      const path = s?.customBackgroundVideo ?? null;
      setCustomBackgroundVideo((current) => current.path === path ? current : {
        path,
        revision: Math.max(Date.now(), current.revision + 1),
      });
      if (refreshImage) setBackgroundRevision((revision) => revision + 1);
      setMediaPrefsLoaded(true);
    };
    let revision = 0;
    const loadSettings = (event?: Event) => {
      const request = ++revision;
      const detail = (event as CustomEvent<SettingsChangedDetail> | undefined)?.detail;
      if (detail?.settings) {
        applySettings(detail.settings, detail.refreshImage);
        return;
      }
      command<LauncherSettings>("settings_get")
        .then((s) => { if (request === revision) applySettings(s); })
        .catch(() => {
          /* 设置读取失败时沿用系统语言与默认偏好 */
        })
        .finally(() => { if (!disposed) setMediaPrefsLoaded(true); });
    };
    loadSettings();
    window.addEventListener("focus", loadSettings);
    window.addEventListener(SETTINGS_CHANGED_EVENT, loadSettings);
    subscribe(
      (s) => {
        if (!disposed) {
          setState((current) => acceptSnapshot(current, s));
        }
      },
      () => {
        if (!disposed) setDialog("close");
      },
    )
      .then((fn) => {
        if (disposed) fn();
        else cleanup = fn;
      })
      .catch((e) => {
        if (!disposed) setBridgeError(String(e));
      });
    return () => {
      disposed = true;
      window.removeEventListener("focus", loadSettings);
      window.removeEventListener(SETTINGS_CHANGED_EVENT, loadSettings);
      cleanup?.();
    };
  }, []);
  // Rust 用 Page Visibility 同步隐藏/最小化；背景视频只遵守启动器的减弱动效开关，
  // 避免系统动画偏好覆盖用户在此处明确选择的播放设置。
  // 手动写 muted property，避免 WebView 对 React 静音属性处理不一致。
  useEffect(() => {
    if (video.current) video.current.muted = !audioEnabled;
  }, [mediaPrefsLoaded, audioEnabled, disableBackgroundVideo, videoSrc]);
  useEffect(() => {
    const element = video.current;
    const sync = () => {
      if (!element) return;
      if (document.hidden || reducedMotion || disableBackgroundVideo) {
        element.pause();
      } else {
        void element.play().catch(() => {});
      }
    };
    // 先呈现静态背景与启动入口，首屏绘制后才允许解码视频。
    const first = requestAnimationFrame(() => { second = requestAnimationFrame(sync); });
    let second = 0;
    document.addEventListener("visibilitychange", sync);
    return () => {
      cancelAnimationFrame(first);
      cancelAnimationFrame(second);
      document.removeEventListener("visibilitychange", sync);
      element?.pause();
    };
  }, [mediaPrefsLoaded, reducedMotion, disableBackgroundVideo, videoSrc]);
  // CSS 动画（步骤文字淡入、进度填充过渡）随设置一并停用。
  useEffect(() => {
    document.documentElement.classList.toggle("reduced-motion", reducedMotion);
  }, [reducedMotion]);
  // 主页完全禁止右键：不弹系统默认菜单，也不弹自定义菜单。捕获阶段拦截，
  // 避免子元素 stopPropagation 让菜单漏出来。拖拽与文本选择仅在
  // data-selectable 区域放行（错误日志仍可复制）；F5 / Ctrl+R 同样屏蔽。
  useEffect(() => {
    const blockContextMenu = (event: Event) => event.preventDefault();
    const blockUnlessSelectable = (event: Event) => {
      const target = event.target;
      if (
        target instanceof Element &&
        target.closest("[data-selectable]")
      )
        return;
      event.preventDefault();
    };
    const blockReload = (event: KeyboardEvent) => {
      if (
        event.key === "F5" ||
        (event.ctrlKey && event.key.toLowerCase() === "r")
      )
        event.preventDefault();
    };
    document.addEventListener("contextmenu", blockContextMenu, true);
    document.addEventListener("selectstart", blockUnlessSelectable);
    document.addEventListener("dragstart", blockUnlessSelectable);
    document.addEventListener("keydown", blockReload);
    return () => {
      document.removeEventListener("contextmenu", blockContextMenu, true);
      document.removeEventListener("selectstart", blockUnlessSelectable);
      document.removeEventListener("dragstart", blockUnlessSelectable);
      document.removeEventListener("keydown", blockReload);
    };
  }, []);
  useEffect(() => {
    if (!connection || !state?.backend_running) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const retry = async () => {
      try {
        if (await command<boolean>("retry_backend_connection")) return;
      } catch {
        /* Manual retry remains available. */
      }
      if (!stopped) timer = setTimeout(() => void retry(), 1000);
    };
    timer = setTimeout(() => void retry(), 1000);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [connection, state?.backend_running, state?.task_id]);
  const act = async (name: string, taskId?: number) => {
    if (pending) return;
    setPending(true);
    setActionError("");
    try {
      if (taskId === undefined) await command<string | boolean>(name);
      else await command(name, { taskId });
      setDialog(null);
    } catch (error) {
      setActionError(String(error));
      setDialog(null);
    } finally {
      setPending(false);
    }
  };
  const phase = displayPhase(state?.phase);
  const active = !!state && busy(state);
  const error = state?.error;
  // 连接错误整页收敛为单个报错弹窗（ConnectionDialog），不再走通用错误弹窗。
  const shownError = connection ? null : actionError || error || bridgeError;
  const mainAction = state?.backend_running
    ? "launcher_open_webui"
    : phase === "error" && state?.operation === "repair"
      ? "launcher_repair"
      : state?.deployment_required ? "launcher_deploy" : "launcher_start";
  const mainLabel = state?.backend_running
    ? "open_webui"
    : phase === "error" && state?.operation === "repair"
      ? "retry_repair"
      : state?.deployment_required ? "deploy" : phase === "error" ? "retry_start" : "start";
  const canAct =
    (state?.backend_running && phase === "running") || state?.can_start || state?.can_deploy ||
    (mainAction === "launcher_repair" && state?.can_repair);
  const handleMain = () =>
    mainAction === "launcher_repair"
      ? setDialog("repair")
      : void act(mainAction);
  const MainIcon = mainIcons[mainAction];
  // 空闲态去掉面板卡片，只在右下角保留主操作按钮。
  // 后端运行中不视为空闲：面板承载停止服务与禁用态修复入口。
  const idle =
    !connection &&
    !active &&
    !shownError &&
    !state?.backend_running;
  // 任务进行中同样收起面板：右下角大按钮以转圈与轮播文字表达进度。
  const launching = active && !connection && !error;
  // 两段式取消：第一次点击进入待确认态并保持，再次点击才取消；
  // 任务结束（launching 变 false）时自动复位。
  useEffect(() => {
    if (!launching) {
      setArmCancel(false);
      setTipIndex(0);
      return;
    }
    const timer = window.setInterval(
      () => setTipIndex((index) => (index + 1) % TIP_KEYS.length),
      TIP_INTERVAL_MS,
    );
    return () => window.clearInterval(timer);
  }, [launching]);
  // 出现新错误时自动弹出错误报告（PCL 风格）；关闭后可经“查看错误详情”重开。
  useEffect(() => {
    if (shownError) setErrorDialogOpen(true);
  }, [shownError, state?.task_id]);
  const killConflicts = async () => {
    if (pending || !conflicts?.length) return;
    setPending(true);
    setActionError("");
    try {
      await command<number[]>("launcher_kill_conflicts");
      setKillConfirmOpen(false);
      setConflicts(null);
      await command("launcher_start_after_conflict");
    } catch (error) {
      setActionError(String(error));
      setKillConfirmOpen(false);
      try {
        const current = await command<ConflictProcess[]>("launcher_conflicts");
        if (current.length) setConflicts(current);
      } catch {
        setConflicts(null);
      }
    } finally {
      setPending(false);
    }
  };
  // 弹窗标题优先按分类错误码（deploy ErrorCodes 10-13 / gui EXIT_* 70-76），
  // 无码时回退按操作类型，再回退通用文案。
  const errorCodeTitles: Record<number, Parameters<typeof t>[0]> = {
    10: "err_command",
    11: "err_git_fetch",
    12: "err_git_merge",
    13: "err_deps",
    70: "err_startup",
    71: "err_backend",
    72: "err_deps",
    73: "err_frontend",
    74: "err_backend",
    75: "err_backend",
    76: "err_backend",
  };
  const errorTitle =
    (state?.error_code != null && errorCodeTitles[state.error_code]) ||
    (!state || !state.operation
      ? t("error")
      : state.operation === "repair"
        ? t("repair_failed")
        : state.operation === "deploy"
          ? t("deploy_failed")
          : t("launch_failed"));
  const handleLaunchClick = () => {
    if (armCancel) {
      setArmCancel(false);
      void act("launcher_cancel");
    } else {
      setArmCancel(true);
    }
  };
  return (
    <div className={styles.shell}>
      <img className={styles.backgroundStill} src={posterSrc} alt="" aria-hidden="true"
        onError={(event) => {
          if (event.currentTarget.getAttribute("src") !== backgroundPoster) {
            event.currentTarget.src = backgroundPoster;
          }
        }} />
      {mediaPrefsLoaded && !disableBackgroundVideo && (
        <video
          key={videoSrc}
          ref={video}
          className={styles.background}
          src={videoSrc}
          poster={posterSrc}
          preload="none"
          loop
          playsInline
          aria-hidden="true"
          onError={videoSrc === customVideoSrc ? () => setFailedVideoSrc(videoSrc) : undefined}
        />
      )}
      <div className={styles.shade} />
      {!connection && (
        <>
      <header
          className={styles.titlebar}
          onPointerDown={(e) => {
            if (!native || !e.isPrimary || e.button !== 0) return;
            const target = e.target;
            if (target instanceof Element && target.closest("button, a, input, [data-no-drag]")) return;
            void command("window_start_dragging").catch(() => {});
          }}
          onDoubleClick={(e) => {
            if (!native) return;
            const target = e.target;
            if (target instanceof Element && target.closest("button, a, input, [data-no-drag]")) return;
            void command("window_toggle_maximize").catch(() => {});
          }}
        >
          <div className={styles.brand}>
            <img className={styles.logo} src="/icon.png" alt="" />
            <span className={styles.wordmark}>
              ALAS<span>++</span>
            </span>
            {/* 品牌副标题固定在标题栏，版本号移入悬浮提示，避免两处同名信息混淆。 */}
            <span className={styles.brandVersion} title={context.version}>
              ReDawnUI
            </span>
          </div>
          <div className={styles.windowControls}>
            <Button
              appearance="transparent"
                className={styles.captionButton}
                aria-label={t("settings")}
                title={t("settings")}
                icon={<Settings16Regular fontSize={16} />}
                onClick={() => setSettingsOpen(true)}
              />
              <Button
                appearance="transparent"
                className={styles.captionButton}
                aria-label={t("minimize")}
                title={t("minimize")}
                icon={<SubtractRegular fontSize={16} />}
                onClick={() => void act("window_minimize")}
              />
              <Button
                appearance="transparent"
                className={styles.captionButton}
                aria-label={t("maximize")}
                title={t("maximize")}
                icon={<FullScreenMaximizeRegular fontSize={16} />}
                onClick={() => void act("window_toggle_maximize")}
              />
              <Button
                appearance="transparent"
                className={`${styles.captionButton} ${styles.closeButton}`}
                aria-label={t("close")}
                title={t("close")}
                icon={<DismissRegular fontSize={16} />}
                onClick={() =>
                  active ? setDialog("close") : void act("window_close")
                }
              />
            </div>
        </header>
      <main className={styles.main}>
        <section className={styles.hero} />
        {idle || launching ? (
          <div className={styles.idleBar}>
            <div className={styles.secondaryActions}>
              <Button
                  appearance="transparent"
                  size="small"
                  icon={<Wrench16Regular />}
                  onClick={() => setDialog("repair")}
                  disabled={pending || !state?.can_repair}
                  title={
                    state?.backend_running ? t("repair_disabled") : t("repair")
                  }
                >
                  {t("repair")}
                </Button>
              <Button
                appearance="transparent"
                size="small"
                icon={<ArrowDownload16Regular />}
                onClick={() => void act("download_today_launcher_log")}
                disabled={pending}
              >
                {t("export_log")}
              </Button>
            </div>
            <div className={styles.launchStack}>
              {launching && (
                <span className={styles.launchHint} aria-hidden="true">
                  <Info16Regular fontSize={14} />
                  <span key={tipIndex} className={styles.launchTip}>
                    {t(TIP_KEYS[tipIndex])}
                  </span>
                </span>
              )}
              <div className={styles.launchAnchor}>
              <Button
              appearance="primary"
              size="large"
              className={`${styles.primary} ${launching ? styles.launchingButton : ""}`}
              title={!launching && state?.deployment_required ? t("deploy_hint") : undefined}
              onClick={launching ? handleLaunchClick : handleMain}
              disabled={
                launching ? undefined : pending || !canAct || !!bridgeError
              }
              icon={
                launching ? (
                  armCancel ? (
                    <DismissRegular />
                  ) : (
                    <Spinner size="small" />
                  )
                ) : MainIcon ? (
                  <MainIcon />
                ) : undefined
              }
            >
              {launching && (
                <span
                  className={styles.launchFill}
                  style={{ transform: `scaleX(${Math.max(0, Math.min(100, state?.progress?.progress ?? 0)) / 100})` }}
                  aria-hidden="true"
                />
              )}
              {launching ? (
                armCancel ? (
                  <span className={styles.launchText} key="arm">
                    {t("press_again_cancel")}
                  </span>
                ) : (
                  <LaunchActivity t={t} state={state} />
                )
              ) : (
                t(mainLabel)
              )}
            </Button>
            </div>
            </div>
          </div>
        ) : (
          <div className={styles.bottomStack}>
          <section className={styles.panel} aria-label={t("status")}>
            {!active && !error && state?.message && (
              <p className={styles.taskDetail}>{state.message}</p>
            )}
            {!active && !error && !state?.message && !state?.backend_running && (
              <p className={styles.taskDetail}>
                {t(state?.deployment_required ? "deploy_hint" : "start_hint")}
              </p>
            )}
            {shownError && state?.message && (
              <p className={styles.taskDetail}>{state.message}</p>
            )}
          </section>
          <div className={styles.actions}>
              <div className={styles.secondaryActions}>
                <Button
                    appearance="transparent"
                    size="small"
                    icon={<Wrench16Regular />}
                    onClick={() => setDialog("repair")}
                    disabled={pending || !state?.can_repair}
                    title={
                      state?.backend_running ? t("repair_disabled") : t("repair")
                    }
                  >
                    {t("repair")}
                  </Button>
                {state?.can_stop && (
                  <Button
                    appearance="transparent"
                    size="small"
                    icon={<Stop16Regular />}
                    onClick={() => void act("launcher_stop")}
                    disabled={pending}
                  >
                    {t("stop")}
                  </Button>
                )}
                <Button
                  appearance="transparent"
                  size="small"
                  icon={<ArrowDownload16Regular />}
                  onClick={() => void act("download_today_launcher_log")}
                  disabled={pending}
                >
                  {t("export_log")}
                </Button>
                {phase === "error" && (
                  <Button
                    appearance="transparent"
                    size="small"
                    icon={<ArrowLeft16Regular />}
                    onClick={() => void act("launcher_back")}
                    disabled={pending}
                  >
                    {t("back")}
                  </Button>
                )}
              </div>
              <div className={styles.launchStack}>
                {shownError && (
                  <button
                    type="button"
                    className={styles.errorSummary}
                    onClick={() => setErrorDialogOpen(true)}
                  >
                    <ErrorCircle16Regular aria-hidden="true" />
                    <span>{t("details")}</span>
                  </button>
                )}
                <div className={styles.launchAnchor}>
                <Button
                  appearance="primary"
                  size="large"
                  className={styles.primary}
                  onClick={handleMain}
                  disabled={pending || !canAct || !!bridgeError}
                  icon={
                    active ? (
                      reducedMotion ? (
                        <ArrowClockwise16Regular />
                      ) : (
                        <Spinner size="extra-small" />
                      )
                    ) : MainIcon ? (
                      <MainIcon />
                    ) : undefined
                  }
                >
                      {active ? t(phase) : t(mainLabel)}
                </Button>
                </div>
              </div>
            </div>
          </div>
        )}
      </main>
        </>
      )}
      {dialog && (
        <Confirm
          title={t(dialog === "repair" ? "repair_title" : "close_title")}
          body={t(dialog === "repair" ? "repair_body" : "close_body")}
          confirm={t(dialog === "repair" ? "repair_confirm" : "exit_confirm")}
          cancel={t("cancel")}
          pending={pending}
          onCancel={() => setDialog(null)}
          onConfirm={() =>
            void act(
              dialog === "repair"
                ? "launcher_repair"
                : "launcher_cancel_and_exit",
            )
          }
        />
      )}
      {conflicts && conflicts.length > 0 && !killConfirmOpen && (
        <Confirm
          title={t("conflict_title")}
          body={`${t("conflict_body")}\n\n${conflicts
            .map((item) => `PID ${item.pid} · ${item.name} — ${item.reason}${item.allowed ? "" : ` · ${t("conflict_blocked")}`}`)
            .join("\n")}`}
          confirm={t("conflict_kill")}
          cancel={t("cancel")}
          pending={pending}
          onCancel={() => setConflicts(null)}
          onConfirm={() => {
            if (conflicts.some((item) => !item.allowed)) {
              setActionError(t("conflict_blocked"));
              setConflicts(null);
            } else setKillConfirmOpen(true);
          }}
        />
      )}
      {killConfirmOpen && conflicts && conflicts.length > 0 && (
        <Confirm
          title={t("conflict_confirm_title")}
          body={t("conflict_confirm_body")}
          confirm={t("conflict_kill_confirm")}
          cancel={t("cancel")}
          pending={pending}
          onCancel={() => setKillConfirmOpen(false)}
          onConfirm={() => void killConflicts()}
        />
      )}
      <Suspense fallback={null}>
      {shownError && errorDialogOpen && (
        <ErrorDialog
          title={state?.can_start_offline ? t("err_git_fetch") : errorTitle}
          offline={state?.can_start_offline && state.can_start && phase === "error" && !actionError ? {
            label: t("offline_once"), pending,
            onClick: () => void act("launcher_start_offline", state.task_id),
          } : undefined}
          advice={state?.error_hint && !connection ? state.error_hint : undefined}
          log={shownError}
          hint={state?.can_start_offline ? t("offline_hint") : t("need_log_help")}
          downloadLabel={t("download_error_log")}
          packingLabel={t("packing_log")}
          closeLabel={t("close")}
          onDownload={async () => {
            try {
              const target = await command<string | null>("prompt_log_archive_path");
              if (!target) return false;
              await command("download_log_archive", { target });
              return true;
            } catch {
              return false;
            }
          }}
          onClose={() => setErrorDialogOpen(false)}
        />
      )}
      {settingsOpen && (
        <SettingsDialog
          title={t("settings")}
          interfaceGroupLabel={t("settings_group_interface")}
          sourcesGroupLabel={t("settings_group_sources")}
          startupGroupLabel={t("settings_group_startup")}
          repositoryGroupLabel={t("settings_group_repository")}
          repositoryUrlLabel={t("settings_repository_url")}
          repositoryBranchLabel={t("settings_repository_branch")}
          repositoryHint={t("settings_repository_hint")}
          repositorySaveLabel={t("settings_repository_save")}
          repositorySavedLabel={t("settings_repository_saved")}
          setupGroupLabel={t("settings_group_install_repository")}
          defaultSetupOpen={context.repositoryConfigured === false}
          repositoryDirLabel={t("settings_repository_dir")}
          repositoryDirHint={t("settings_repository_dir_hint")}
          repositoryDirSaveLabel={t("settings_repository_dir_save")}
          repositoryDirSavedLabel={t("settings_repository_dir_saved")}
          repositoryDirPickLabel={t("settings_repository_dir_pick")}
          repositoryDirClearLabel={t("settings_repository_dir_clear")}
          repositoryDirExistingLabel={t("settings_repository_dir_existing")}
          repositoryDirNewLabel={t("settings_repository_dir_new")}
          repositoryDirPendingLabel={t("settings_repository_dir_pending")}
          repositoryDirEffectiveLabel={t("settings_repository_dir_effective")}
          updateGroupLabel={t("settings_group_launcher_update")}
          updateCurrentLabel={t("settings_launcher_update_current")}
          updateLatestLabel={t("settings_launcher_update_latest")}
          updateCheckLabel={t("settings_launcher_update_check")}
          updateApplyLabel={t("settings_launcher_update_apply")}
          updateUpToDateLabel={t("settings_launcher_update_uptodate")}
          updateNotConfiguredLabel={t("settings_launcher_update_unconfigured")}
          currentVersion={context.version}
          sourceLabels={{ download: t("settings_download_source"), python: t("settings_python_source"), nodejs: t("settings_nodejs_source"), pypi: t("settings_pypi_source"),  auto: t("source_auto"), official: t("source_official"), cnb: t("source_cnb"), github: t("source_github"), nju: t("source_nju"), ustc: t("source_ustc"), npmmirror: t("source_npmmirror"), aliyun: t("source_aliyun"), astral: t("source_astral"), pypi_name: t("source_pypi"), tsinghua: t("source_tsinghua"), tencent: t("source_tencent"), huawei: t("source_huawei") }}
          platform={context.platform}
          languageLabel={t("settings_language")}
          autoLanguageLabel={t("lang_auto")}
          accentColorLabel={t("settings_accent_color")}
          defaultAccentColor={defaultAccentColor}
          customBackgroundImageLabel={t("settings_custom_background_image")}
          customBackgroundVideoLabel={t("settings_custom_background_video")}
          backgroundVideoStatus={videoFailed
            ? t("settings_background_video_failed")
            : !disableBackgroundVideo && reducedMotion
              ? t("settings_background_video_paused")
              : undefined}
          disableBackgroundVideoLabel={t("settings_disable_background_video")}
          audioEnabledLabel={t("settings_audio")}
          systemNotificationsLabel={t("settings_system_notifications")}
          onCustomBackgroundVideoChange={(path) => {
            // 显式重选可重试先前失败的解码；普通设置保存不刷新视频。
            setCustomBackgroundVideo((current) => ({
              path,
              revision: Math.max(Date.now(), current.revision + 1),
            }));
          }}
          selectFileLabel={t("settings_select_file")}
          clearLabel={t("settings_clear")}
          resetLabel={t("settings_reset")}
          applyLabel={t("settings_apply")}
          cancelLabel={t("cancel")}
          launchOnStartupLabel={t("settings_launch_on_startup")}
          autoStartServiceLabel={t("settings_auto_start_service")}
          skipRepositoryLabel={t("settings_skip_repository")}
          skipRepositoryHint={t("settings_skip_repository_hint")}
          skipLauncherLabel={t("settings_skip_launcher")}
          buildFrontendLabel={t("settings_build_frontend")}
          buildFrontendHint={t("settings_build_frontend_hint")}
          keepWebviewOnTrayLabel={t("settings_keep_webview_tray")}
          reducedMotionLabel={t("settings_reduced_motion")}
          preventSleepLabel={t("settings_prevent_sleep")}
          closeLabel={t("close")}
          unsupportedLabel={t("not_supported")}
          useProxyLabel={t("settings_use_proxy")}
          proxyLabel={t("settings_proxy")}
          proxyPlaceholder={t("settings_proxy_placeholder")}
          language={localeOverride}
          onLanguageChange={setLocaleOverride}
          onReducedMotionChange={setReducedMotion}
          onAudioChange={setAudioEnabled}
          onDisableBackgroundVideoChange={setDisableBackgroundVideo}
          onClose={() => setSettingsOpen(false)}
        />
      )}
      </Suspense>
    </div>
  );
}

// 任务进行中：按钮内仅显示当前步骤名（progress.title），无百分比与
// uv/git 具体输出；取消阶段固定显示“正在取消”，避免残留旧步骤标题；
// 步骤切换时由 launchText 动画呈现淡入效果。
function LaunchActivity({
  t,
  state,
}: {
  t: ReturnType<typeof translator>;
  state: Snapshot | null;
}) {
  const text =
    state?.phase === "cancelling"
      ? t("cancelling")
      : state?.progress?.title ?? (state ? t(displayPhase(state.phase)) : "");
  if (!text) return null;
  return (
    <span className={styles.launchText} key={text}>
      {text}
    </span>
  );
}
