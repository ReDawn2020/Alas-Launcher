import { useEffect, useRef, useState, type ComponentType, type ReactNode } from "react";
import {
  Accessibility16Regular,
  Box16Regular,
  Braces16Regular,
  Code16Regular,
  Color16Regular,
  ChevronDown16Regular,
  Flash16Regular,
  Globe16Regular,
  Image16Regular,
  OptionsSpeaker16Regular,
  Play16Regular,
  Power20Regular,
  Video16Regular,
  VideoProhibited16Regular,
  Window16Regular,
  Wrench16Regular,
} from "@fluentui/react-icons";
import {
  Button,
  ColorArea,
  ColorPicker,
  ColorSlider,
  Dialog,
  DialogActions,
  DialogBody,
  DialogContent,
  DialogSurface,
  DialogTitle,
  Dropdown,
  Input,
  Menu,
  MenuItem,
  MenuList,
  MenuPopover,
  MenuTrigger,
  Option,
  Popover,
  PopoverSurface,
  PopoverTrigger,
  SplitButton,
  Switch,
  type ColorPickerProps,
} from "@fluentui/react-components";
import { command, SETTINGS_CHANGED_EVENT, type SettingsChangedDetail } from "./bridge";
import { TinyColor } from "@ctrl/tinycolor";
import type { LauncherSettings, RepositoryDirectory, RepositorySettings, UpdateStatus } from "./types";
import { resolveSettings } from "./settings";
import { normalizeHex } from "./theme";
import styles from "./launcher.module.css";
import { useInstantDialog } from "./useInstantDialog";

// UI 语言选项；label 用各语言母语名（惯例不翻译），value 为 locale 码。
export const languageOptions = [
  { value: "auto", label: "" },
  { value: "zh-CN", label: "简体中文" },
  { value: "zh-TW", label: "繁體中文" },
  { value: "ja", label: "日本語" },
  { value: "en", label: "English" },
  { value: "zh-neko", label: "猫娘语 (ฅ'ω'ฅ)" },
] as const;

type SourceLabel = "download" | "python" | "nodejs" | "pypi" | "auto" | "official" | "cnb" | "github" | "nju" | "ustc" | "npmmirror" | "aliyun" | "astral" | "pypi_name" | "tsinghua" | "tencent" | "huawei";
const sourceGroups = [
  { field: "downloadSource", label: "download", icon: Wrench16Regular, options: ["auto", "cnb", "github"] },
  { field: "pythonSource", label: "python", icon: Braces16Regular, options: ["auto", "nju", "ustc", "npmmirror", "aliyun", "cnb", "astral"] },
  { field: "nodejsSource", label: "nodejs", icon: Code16Regular, options: ["auto", "npmmirror", "nju", "official"] },
  { field: "pypiSource", label: "pypi", icon: Box16Regular, options: ["auto", "pypi", "tsinghua", "ustc", "aliyun", "tencent", "huawei", "nju"] },
] as const;

// 设置项：图标 + 标题 + 右侧控件，不附加说明文字。
// 标题同时作为控件的 aria-label，图标由 SVG 自带 aria-hidden。
function SettingCard({
  icon: Icon,
  title,
  status,
  children,
}: {
  icon: ComponentType;
  title: string;
  status?: string;
  children?: ReactNode;
}) {
  return (
    <div className={styles.settingCard}>
      <span className={styles.settingCardIcon}><Icon /></span>
      <div className={styles.settingCardTitle}>
        {title}
        {status && <div className={styles.settingCardStatus} role="status">{status}</div>}
      </div>
      {children && <div className={styles.settingCardControl}>{children}</div>}
    </div>
  );
}

// 设置弹窗：开关即时生效（settings_set 保存并应用副作用），失败回滚。
export function SettingsDialog({
  title,
  platform,
  interfaceGroupLabel,
  sourcesGroupLabel,
  startupGroupLabel,
  repositoryGroupLabel,
  repositoryUrlLabel,
  repositoryBranchLabel,
  repositoryHint,
  repositorySaveLabel,
  repositorySavedLabel,
  setupGroupLabel,
  defaultSetupOpen = false,
  repositoryDirLabel,
  repositoryDirHint,
  repositoryDirSaveLabel,
  repositoryDirSavedLabel,
  repositoryDirPickLabel,
  repositoryDirClearLabel,
  repositoryDirExistingLabel,
  repositoryDirNewLabel,
  repositoryDirPendingLabel,
  repositoryDirEffectiveLabel,
  updateGroupLabel,
  updateCurrentLabel,
  updateLatestLabel,
  updateCheckLabel,
  updateApplyLabel,
  updateUpToDateLabel,
  updateNotConfiguredLabel,
  currentVersion,
  languageLabel,
  autoLanguageLabel,
  accentColorLabel,
  defaultAccentColor,
  customBackgroundImageLabel,
  customBackgroundVideoLabel,
  backgroundVideoStatus,
  selectFileLabel,
  clearLabel,
  resetLabel,
  applyLabel,
  cancelLabel,
  launchOnStartupLabel,
  autoStartServiceLabel,
  skipRepositoryLabel,
  skipRepositoryHint,
  skipLauncherLabel,
  buildFrontendLabel,
  buildFrontendHint,
  keepWebviewOnTrayLabel,
  reducedMotionLabel,
  disableBackgroundVideoLabel,
  audioEnabledLabel,
  systemNotificationsLabel,
  preventSleepLabel,
  closeLabel,
  unsupportedLabel,
  useProxyLabel,
  proxyLabel,
  proxyPlaceholder,
  sourceLabels,
  language,
  onLanguageChange,
  onReducedMotionChange,
  onAudioChange,
  onDisableBackgroundVideoChange,
  onCustomBackgroundVideoChange,
  onClose,
}: {
  title: string;
  platform: string;
  interfaceGroupLabel: string;
  sourcesGroupLabel: string;
  startupGroupLabel: string;
  repositoryGroupLabel: string;
  repositoryUrlLabel: string;
  repositoryBranchLabel: string;
  repositoryHint: string;
  repositorySaveLabel: string;
  repositorySavedLabel: string;
  /** 首次启动/未配置时的安装与仓库合并分组标题。 */
  setupGroupLabel: string;
  /** 首次启动自动展开安装与仓库分组，方便直接填写。 */
  defaultSetupOpen?: boolean;
  repositoryDirLabel: string;
  repositoryDirHint: string;
  repositoryDirSaveLabel: string;
  repositoryDirSavedLabel: string;
  repositoryDirPickLabel: string;
  repositoryDirClearLabel: string;
  repositoryDirExistingLabel: string;
  repositoryDirNewLabel: string;
  repositoryDirPendingLabel: string;
  repositoryDirEffectiveLabel: string;
  updateGroupLabel: string;
  updateCurrentLabel: string;
  updateLatestLabel: string;
  updateCheckLabel: string;
  updateApplyLabel: string;
  updateUpToDateLabel: string;
  updateNotConfiguredLabel: string;
  currentVersion: string;
  languageLabel: string;
  autoLanguageLabel: string;
  accentColorLabel: string;
  defaultAccentColor: string;
  customBackgroundImageLabel: string;
  customBackgroundVideoLabel: string;
  backgroundVideoStatus?: string;
  selectFileLabel: string;
  clearLabel: string;
  resetLabel: string;
  applyLabel: string;
  cancelLabel: string;
  launchOnStartupLabel: string;
  autoStartServiceLabel: string;
  skipRepositoryLabel: string;
  skipRepositoryHint: string;
  skipLauncherLabel: string;
  buildFrontendLabel: string;
  buildFrontendHint: string;
  keepWebviewOnTrayLabel: string;
  reducedMotionLabel: string;
  disableBackgroundVideoLabel: string;
  audioEnabledLabel: string;
  systemNotificationsLabel: string;
  preventSleepLabel: string;
  closeLabel: string;
  unsupportedLabel: string;
  useProxyLabel: string;
  proxyLabel: string;
  proxyPlaceholder: string;
  sourceLabels: Record<SourceLabel, string>;
  language: string | null;
  onLanguageChange?: (locale: string | null) => void;
  onReducedMotionChange?: (reduced: boolean) => void;
  onAudioChange?: (enabled: boolean) => void;
  onDisableBackgroundVideoChange?: (disabled: boolean) => void;
  onCustomBackgroundVideoChange?: (path: string | null) => void;
  onClose: () => void;
}) {
  const [settings, setSettings] = useState<LauncherSettings | null>(null);
  const [closing, setClosing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const [colorOpen, setColorOpen] = useState(false);
  const [colorDraft, setColorDraft] = useState(() => new TinyColor(defaultAccentColor).toHsv());
  const [hexDraft, setHexDraft] = useState(defaultAccentColor);
  const [repository, setRepository] = useState<RepositorySettings | null>(null);
  const [repositoryDraft, setRepositoryDraft] = useState<RepositorySettings>({ url: "", branch: "" });
  const [repositorySaved, setRepositorySaved] = useState(false);
  const [repositoryDirectory, setRepositoryDirectory] = useState<RepositoryDirectory | null>(null);
  const [repositoryDirectoryDraft, setRepositoryDirectoryDraft] = useState("");
  const [repositoryDirectorySaved, setRepositoryDirectorySaved] = useState(false);
  const [restartPending, setRestartPending] = useState(false);
  const [setupOpen, setSetupOpen] = useState(defaultSetupOpen);
  const [setupRequested, setSetupRequested] = useState(defaultSetupOpen);
  const [updateInfo, setUpdateInfo] = useState<UpdateStatus | null>(null);
  const [updateBusy, setUpdateBusy] = useState(false);
  const [updateError, setUpdateError] = useState("");
  const [proxyDraft, setProxyDraft] = useState<string | null>(null);
  const savingRef = useRef(false);
  useInstantDialog();
  useEffect(() => {
    setSettings(current => current && current.language !== language ? { ...current, language } : current);
  }, [language]);
  useEffect(() => {
    let disposed = false;
    void command<LauncherSettings>("settings_get")
      .then((value) => { if (!disposed) {
        const saved = resolveSettings(value);
        setSettings(saved);
        onLanguageChange?.(saved.language);
        setProxyDraft(value?.proxy ?? null);
      } })
      .catch((error) => { if (!disposed) setError(String(error)); });
    return () => { disposed = true; };
  }, []);
  // 第一次展开才检查目录。折叠再展开复用草稿，不重复读取或覆盖编辑。
  useEffect(() => {
    if (!setupRequested) return;
    let disposed = false;
    void command<RepositorySettings>("repository_get")
      .then((value) => {
        if (!disposed && value) { setRepository(value); setRepositoryDraft(value); }
      })
      .catch((error) => { if (!disposed) setError(String(error)); });
    void command<RepositoryDirectory>("repository_directory_get")
      .then((value) => {
        if (!disposed && value) {
          setRepositoryDirectory(value);
          setRepositoryDirectoryDraft(value.saved);
        }
      })
      .catch((error) => { if (!disposed) setError(String(error)); });
    return () => {
      disposed = true;
    };
  }, [setupRequested]);
  const persistSettings = async (next: LauncherSettings, previous: LauncherSettings, refreshImage = false) => {
    try {
      const result = await command<LauncherSettings>("settings_set", { settings: next });
      const saved = resolveSettings(result ?? next);
      setSettings(saved);
      onLanguageChange?.(saved.language);
      onReducedMotionChange?.(saved.reducedMotion);
      onAudioChange?.(saved.audioEnabled);
      onDisableBackgroundVideoChange?.(saved.disableBackgroundVideo);
      window.dispatchEvent(new CustomEvent<SettingsChangedDetail>(SETTINGS_CHANGED_EVENT, {
        detail: { settings: saved, refreshImage },
      }));
      return saved;
    } catch (error) {
      setSettings(previous);
      setError(String(error));
      return null;
    }
  };
  const update = async (patch: Partial<LauncherSettings>) => {
    if (!settings || savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    setError("");
    const next = resolveSettings({ ...settings, ...patch });
    setSettings(next);
    try { await persistSettings(next, settings); }
    finally { savingRef.current = false; setSaving(false); }
  };
  const pickBackground = async (kind: "image" | "video") => {
    if (!settings || savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    setError("");
    try {
      const path = await command<string | null>("pick_background_file", { kind });
      if (path) {
        const next = {
          ...settings,
          ...(kind === "image"
            ? { customBackgroundImage: path, disableBackgroundVideo: true }
            : { customBackgroundVideo: path, disableBackgroundVideo: false }),
        };
        setSettings(next);
        const saved = await persistSettings(next, settings, kind === "image");
        if (saved && kind === "video") {
          onCustomBackgroundVideoChange?.(saved.customBackgroundVideo);
        }
      }
    } catch (error) { setError(String(error)); }
    finally { savingRef.current = false; setSaving(false); }
  };
  const saveRepository = async () => {
    if (!repository || savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    setError("");
    setRepositorySaved(false);
    try {
      const saved = await command<RepositorySettings>("repository_set", {
        repository: { url: repositoryDraft.url.trim(), branch: repositoryDraft.branch.trim() },
      });
      setRepository(saved);
      setRepositoryDraft(saved);
      setRepositorySaved(true);
    } catch (error) { setError(String(error)); }
    finally { savingRef.current = false; setSaving(false); }
  };
  const editRepository = (patch: Partial<RepositorySettings>) => {
    setRepositoryDraft((current) => ({ ...current, ...patch }));
    setRepositorySaved(false);
  };
  const repositoryChanged = repository !== null && (
    repositoryDraft.url.trim() !== repository.url || repositoryDraft.branch.trim() !== repository.branch
  );
  const saveRepositoryDirectory = async () => {
    if (!repositoryDirectory || savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    setError("");
    setRepositoryDirectorySaved(false);
    try {
      const saved = await command<RepositoryDirectory>("repository_directory_set", { path: repositoryDirectoryDraft.trim() });
      setRepositoryDirectory(saved);
      setRepositoryDirectoryDraft(saved.saved);
      setRepositoryDirectorySaved(true);
      // 安装目录在本次进程里还没生效：关闭整个设置窗口时自动重启。
      setRestartPending(!saved.applied);
    } catch (error) { setError(String(error)); }
    finally { savingRef.current = false; setSaving(false); }
  };
  const pickRepositoryDirectory = async () => {
    if (savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    setError("");
    setRepositoryDirectorySaved(false);
    try {
      const picked = await command<string | null>("repository_directory_pick");
      if (picked) {
        setRepositoryDirectoryDraft(picked);
        // 选完立即保存：避免用户忘记点保存，导致启动器继续按 exe 同目录安装。
        const saved = await command<RepositoryDirectory>("repository_directory_set", { path: picked });
        setRepositoryDirectory(saved);
        setRepositoryDirectoryDraft(saved.saved);
        setRepositoryDirectorySaved(true);
        setRestartPending(!saved.applied);
      }
    } catch (error) { setError(String(error)); }
    finally { savingRef.current = false; setSaving(false); }
  };
  // 等 Fluent 的退出动效结束再卸载。窗口隐藏或渲染时钟停滞时也能关闭。
  useEffect(() => {
    if (!closing) return;
    const timeout = window.setTimeout(onClose, 400);
    return () => window.clearTimeout(timeout);
  }, [closing, onClose]);
  const closeSettings = () => {
    if (restartPending) {
      setRestartPending(false);
      // 重启会退出当前进程，等待失败也只记录，不影响关闭窗口。
      void command("launcher_restart").catch(() => {});
    }
    if (restartPending || document.hidden || settings?.reducedMotion ||
        matchMedia("(prefers-reduced-motion: reduce)").matches || !Element.prototype.animate) {
      onClose();
    } else {
      setClosing(true);
    }
  };
  const fillLabel = (template: string, params: Record<string, string>) =>
    template.replace(/%\{(\w+)\}/g, (_, name: string) => params[name] ?? `%{${name}}`);
  const repositoryDirectoryChanged = repositoryDirectory !== null && repositoryDirectoryDraft.trim() !== repositoryDirectory.saved;
  const checkLauncherUpdate = async () => {
    if (updateBusy) return;
    setUpdateBusy(true);
    setUpdateError("");
    try { setUpdateInfo(await command<UpdateStatus>("launcher_update_check")); }
    catch (error) { setUpdateError(String(error)); }
    finally { setUpdateBusy(false); }
  };
  const applyLauncherUpdate = async () => {
    if (updateBusy) return;
    setUpdateBusy(true);
    setUpdateError("");
    try { await command<null>("launcher_update_apply"); }
    catch (error) { setUpdateError(String(error)); }
    finally { setUpdateBusy(false); }
  };
  const accentValue = normalizeHex(settings?.accentColor ?? "") ?? defaultAccentColor;
  const parsedHexDraft = normalizeHex(hexDraft);
  const onColorChange: ColorPickerProps["onColorChange"] = (_event, data) => {
    const color = { ...data.color, a: data.color.a ?? 1 };
    setColorDraft(color);
    setHexDraft(new TinyColor(color).toHexString());
  };
  return (
    <Dialog
      open={!closing}
      surfaceMotion={{ onMotionFinish: (_, data) => { if (data.direction === "exit") onClose(); } }}
      modalType="alert"
      aria-labelledby="settings-title"
      onOpenChange={(_event, data) => {
        if (!data.open) closeSettings();
      }}
    >
      <DialogSurface className={styles.dialog} aria-labelledby="settings-title">
        <DialogBody>
          <DialogTitle id="settings-title">{title}</DialogTitle>
          <DialogContent className={styles.settingsContent}>
            {error && <p role="alert" data-selectable>{error}</p>}
            {settings && (
              <div className={styles.settingsRows}>
                <div className={styles.settingsGroupTitle}>
                  <button type="button"
                    className={`${styles.setupToggle}${setupOpen ? ` ${styles.setupToggleOpen}` : ""}`}
                    aria-expanded={setupOpen}
                    onClick={() => { setSetupRequested(true); setSetupOpen((open) => !open); }}>
                    <span>{setupGroupLabel}</span>
                    <ChevronDown16Regular className={styles.setupToggleIcon} />
                  </button>
                </div>
                <div className={styles.setupPanel} data-open={setupOpen} inert={!setupOpen}>
                  <div className={styles.setupBody}>
                    <p className={styles.repositoryHint}>{repositoryDirHint}</p>
                    {repositoryDirectory?.warning && (
                      <p className={styles.repositoryHint} role="alert">{repositoryDirectory.warning}</p>
                    )}
                    {repositoryDirectory?.detected && (
                      <p className={styles.repositoryHint}>
                        {repositoryDirectory.detected.hasGui || repositoryDirectory.detected.hasSettings || repositoryDirectory.detected.hasEnvironment
                          ? repositoryDirExistingLabel
                          : repositoryDirNewLabel}
                      </p>
                    )}
                    {repositoryDirectory && <div className={styles.repositoryForm}>
                      <label className={styles.repositoryField}>
                        <span>{repositoryDirLabel}</span>
                        <Input aria-label={repositoryDirLabel} value={repositoryDirectoryDraft} disabled={saving}
                          placeholder={repositoryDirectory.resolved}
                          onChange={(_event, data) => {
                            setRepositoryDirectoryDraft(data.value);
                            setRepositoryDirectorySaved(false);
                          }} />
                      </label>
                      {repositoryDirectory.saved !== "" && (
                        <p className={styles.repositoryHint}>
                          {fillLabel(repositoryDirEffectiveLabel, { repository: repositoryDirectory.resolved, data: repositoryDirectory.dataDir })}
                        </p>
                      )}
                      <div className={styles.repositoryActions}>
                        <Button type="button" size="small" disabled={saving} onClick={() => void pickRepositoryDirectory()}>
                          {repositoryDirPickLabel}
                        </Button>
                        <Button type="button" size="small" disabled={saving || !repositoryDirectoryDraft}
                          onClick={() => { setRepositoryDirectoryDraft(""); setRepositoryDirectorySaved(false); }}>
                          {repositoryDirClearLabel}
                        </Button>
                        {repositoryDirectorySaved && repositoryDirectory.applied && <span role="status">{repositoryDirSavedLabel}</span>}
                        {repositoryDirectory.saved !== "" && !repositoryDirectory.applied && (
                          <span role="status">{fillLabel(repositoryDirPendingLabel, { path: repositoryDirectory.saved })}</span>
                        )}
                        <Button type="button" size="small" disabled={saving || !repositoryDirectoryChanged}
                          onClick={() => void saveRepositoryDirectory()}>
                          {repositoryDirSaveLabel}
                        </Button>
                      </div>
                    </div>}
                    <div className={styles.settingsGroupTitle}>{repositoryGroupLabel}</div>
                    <p className={styles.repositoryHint}>{repositoryHint}</p>
                    {repository && <form className={styles.repositoryForm} data-selectable
                      onSubmit={(event) => { event.preventDefault(); void saveRepository(); }}>
                      <label className={styles.repositoryField}>
                        <span>{repositoryUrlLabel}</span>
                        <Input aria-label={repositoryUrlLabel} value={repositoryDraft.url} disabled={saving}
                          required onChange={(_event, data) => editRepository({ url: data.value })} />
                      </label>
                      <label className={styles.repositoryField}>
                        <span>{repositoryBranchLabel}</span>
                        <Input aria-label={repositoryBranchLabel} value={repositoryDraft.branch} disabled={saving}
                          required onChange={(_event, data) => editRepository({ branch: data.value })} />
                      </label>
                      <div className={styles.repositoryActions}>
                        {repositorySaved && <span role="status">{repositorySavedLabel}</span>}
                        <Button type="submit" size="small" disabled={saving || !repositoryChanged || !repositoryDraft.url.trim() || !repositoryDraft.branch.trim()}>
                          {repositorySaveLabel}
                        </Button>
                      </div>
                    </form>}
                  </div>
                </div>
                <div className={styles.settingsGroupTitle}>{updateGroupLabel}</div>
                <p className={styles.repositoryHint}>
                  {updateCurrentLabel}: {currentVersion}
                  {updateInfo?.latest ? ` · ${updateLatestLabel}: ${updateInfo.latest}` : ""}
                  {updateInfo && !updateInfo.configured ? ` · ${updateNotConfiguredLabel}` : ""}
                  {updateInfo?.configured && !updateInfo.available ? ` · ${updateUpToDateLabel}` : ""}
                </p>
                <SettingCard icon={Globe16Regular} title={skipLauncherLabel}>
                  <Switch aria-label={skipLauncherLabel} disabled={saving || updateBusy}
                    checked={settings.skipLauncherCheck}
                    onChange={(_e, data) => void update({ skipLauncherCheck: data.checked })} />
                </SettingCard>
                {updateInfo?.notes && <p className={styles.repositoryHint}>{updateInfo.notes}</p>}
                <div className={styles.repositoryActions}>
                  <Button type="button" size="small" disabled={updateBusy || saving} onClick={() => void checkLauncherUpdate()}>
                    {updateCheckLabel}
                  </Button>
                  <Button type="button" size="small" disabled={updateBusy || saving || !updateInfo?.available} onClick={() => void applyLauncherUpdate()}>
                    {updateApplyLabel}
                  </Button>
                </div>
                {updateError && <p role="alert">{updateError}</p>}
                <div className={styles.settingsGroupTitle}>{interfaceGroupLabel}</div>
                <SettingCard icon={Globe16Regular} title={languageLabel}>
                  <Dropdown aria-label={languageLabel} disabled={saving}
                    value={
                      (settings.language ?? "auto") === "auto"
                        ? autoLanguageLabel
                        : (languageOptions.find(
                            (o) => o.value === settings.language,
                          )?.label ?? autoLanguageLabel)
                    }
                    selectedOptions={[settings.language ?? "auto"]}
                    onOptionSelect={(_e, data) => {
                      const value = String(data.optionValue ?? "auto");
                      void update({ language: value === "auto" ? null : value });
                    }}
                  >
                    {languageOptions.map((option) => (
                      <Option key={option.value} value={option.value}>
                        {option.value === "auto" ? autoLanguageLabel : option.label}
                      </Option>
                    ))}
                  </Dropdown>
                </SettingCard>
                <SettingCard icon={Color16Regular} title={accentColorLabel}>
                  <div className={styles.settingActions}>
                    <Popover size="small" open={colorOpen} onOpenChange={(_event, data) => {
                      if (data.open) {
                        setColorDraft(new TinyColor(accentValue).toHsv());
                        setHexDraft(accentValue);
                      }
                      setColorOpen(data.open);
                    }}>
                      <PopoverTrigger>
                        <Button size="small" className={styles.settingActionMain}
                          disabled={saving} aria-label={accentColorLabel}>
                          <span className={styles.settingColorDot}
                            style={{ backgroundColor: accentValue }} aria-hidden="true" />
                          <span className={styles.settingHexText}>{accentValue.toUpperCase()}</span>
                        </Button>
                      </PopoverTrigger>
                      <PopoverSurface className={styles.colorPopover}>
                        <ColorPicker color={colorDraft} onColorChange={onColorChange}>
                          <ColorSlider />
                          <ColorArea />
                        </ColorPicker>
                        <Input aria-label={accentColorLabel} value={hexDraft}
                          aria-invalid={!parsedHexDraft}
                          onChange={(_event, data) => {
                            setHexDraft(data.value);
                            const hex = normalizeHex(data.value);
                            if (hex) setColorDraft(new TinyColor(hex).toHsv());
                          }} />
                        <div className={styles.colorPopoverActions}>
                          <Button size="small" disabled={saving || !settings.accentColor}
                            onClick={() => {
                              void update({ accentColor: null });
                              setColorOpen(false);
                            }}>
                            {resetLabel}
                          </Button>
                          <Button size="small" onClick={() => setColorOpen(false)}>{cancelLabel}</Button>
                          <Button appearance="primary" size="small" disabled={saving || !parsedHexDraft}
                            onClick={() => {
                              if (!parsedHexDraft) return;
                              void update({ accentColor: parsedHexDraft });
                              setColorOpen(false);
                            }}>
                            {applyLabel}
                          </Button>
                        </div>
                      </PopoverSurface>
                    </Popover>
                  </div>
                </SettingCard>
                <SettingCard icon={Image16Regular} title={customBackgroundImageLabel}>
                  <Menu>
                    <MenuTrigger disableButtonEnhancement>
                      {(menuButton) => (
                        <SplitButton size="small" className={styles.settingActionMain}
                          menuButton={menuButton}
                          primaryActionButton={{
                            "aria-label": customBackgroundImageLabel,
                            onClick: () => void pickBackground("image"),
                          }}
                          disabled={saving}>{selectFileLabel}</SplitButton>
                      )}
                    </MenuTrigger>
                    <MenuPopover>
                      <MenuList>
                        <MenuItem disabled={!settings.customBackgroundImage}
                          onClick={() => void update({ customBackgroundImage: null })}>
                          {clearLabel}
                        </MenuItem>
                      </MenuList>
                    </MenuPopover>
                  </Menu>
                </SettingCard>
                <SettingCard icon={Video16Regular} title={customBackgroundVideoLabel}
                  status={backgroundVideoStatus}>
                  <Menu>
                    <MenuTrigger disableButtonEnhancement>
                      {(menuButton) => (
                        <SplitButton size="small" className={styles.settingActionMain}
                          menuButton={menuButton}
                          primaryActionButton={{
                            "aria-label": customBackgroundVideoLabel,
                            onClick: () => void pickBackground("video"),
                          }}
                          disabled={saving}>{selectFileLabel}</SplitButton>
                      )}
                    </MenuTrigger>
                    <MenuPopover>
                      <MenuList>
                        <MenuItem disabled={!settings.customBackgroundVideo}
                          onClick={() => void update({ customBackgroundVideo: null })}>
                          {clearLabel}
                        </MenuItem>
                      </MenuList>
                    </MenuPopover>
                  </Menu>
                </SettingCard>
                <SettingCard icon={Accessibility16Regular} title={reducedMotionLabel}>
                  <Switch aria-label={reducedMotionLabel} disabled={saving}
                    checked={settings.reducedMotion}
                    onChange={(_e, data) => void update({ reducedMotion: data.checked })} />
                </SettingCard>
                <SettingCard icon={OptionsSpeaker16Regular} title={audioEnabledLabel}>
                  <Switch aria-label={audioEnabledLabel} disabled={saving}
                    checked={settings.audioEnabled}
                    onChange={(_e, data) => void update({ audioEnabled: data.checked })} />
                </SettingCard>
                <SettingCard icon={Window16Regular} title={systemNotificationsLabel}>
                  <Switch aria-label={systemNotificationsLabel} disabled={saving}
                    checked={settings.systemNotifications}
                    onChange={(_e, data) => void update({ systemNotifications: data.checked })} />
                </SettingCard>
                <SettingCard icon={VideoProhibited16Regular} title={disableBackgroundVideoLabel}>
                  <Switch aria-label={disableBackgroundVideoLabel} disabled={saving}
                    checked={settings.disableBackgroundVideo}
                    onChange={(_e, data) => void update({ disableBackgroundVideo: data.checked })} />
                </SettingCard>
                <div className={styles.settingsGroupTitle}>{sourcesGroupLabel}</div>
                {sourceGroups.map((group) => {
                  const selected = settings[group.field] ?? "auto";
                  const name = (value: string) => sourceLabels[(value === "pypi" ? "pypi_name" : value) as SourceLabel];
                  const label = sourceLabels[group.label];
                  return (
                    <SettingCard key={group.field} icon={group.icon} title={label}>
                      <Dropdown aria-label={label} disabled={saving} value={name(selected)} selectedOptions={[selected]}
                        onOptionSelect={(_event, data) => void update({ [group.field]: data.optionValue ?? "auto" })}>
                        {group.options.map((value) => <Option key={value} value={value}>{name(value)}</Option>)}
                      </Dropdown>
                    </SettingCard>
                  );
                })}
                <SettingCard icon={Globe16Regular} title={useProxyLabel}>
                  <Switch aria-label={useProxyLabel} disabled={saving}
                    checked={settings.useProxy}
                    onChange={(_event, data) => void update({ useProxy: data.checked })} />
                </SettingCard>
                <SettingCard icon={Globe16Regular} title={proxyLabel}>
                  <Input aria-label={proxyLabel} placeholder={proxyPlaceholder}
                    disabled={saving || !settings.useProxy}
                    value={proxyDraft ?? ""}
                    onChange={(_event, data) => setProxyDraft(data.value)}
                    onBlur={() => {
                      const next = proxyDraft?.trim() ?? "";
                      void update({ proxy: next === "" ? null : next });
                    }} />
                </SettingCard>
                <div className={styles.settingsGroupTitle}>{startupGroupLabel}</div>
                <SettingCard icon={Code16Regular} title={skipRepositoryLabel}>
                  <Switch aria-label={skipRepositoryLabel} aria-describedby="skip-repo-hint" disabled={saving}
                    checked={settings.skipRepositoryUpdate}
                    onChange={(_e, data) => void update({ skipRepositoryUpdate: data.checked })} />
                </SettingCard>
                <p id="skip-repo-hint" className={styles.repositoryHint}>{skipRepositoryHint}</p>
                <SettingCard icon={Code16Regular} title={buildFrontendLabel}>
                  <Switch aria-label={buildFrontendLabel} aria-describedby="build-frontend-hint" disabled={saving}
                    checked={settings.buildFrontend}
                    onChange={(_event, data) => void update({ buildFrontend: data.checked })} />
                </SettingCard>
                <p id="build-frontend-hint" className={styles.repositoryHint}>{buildFrontendHint}</p>
                <SettingCard icon={Flash16Regular}
                  title={platform === "windows" ? launchOnStartupLabel : `${launchOnStartupLabel}（${unsupportedLabel}）`}>
                  <Switch aria-label={launchOnStartupLabel}
                    checked={settings.launchOnStartup}
                    disabled={saving || platform !== "windows"}
                    onChange={(_e, data) => void update({ launchOnStartup: data.checked })} />
                </SettingCard>
                <SettingCard icon={Play16Regular} title={autoStartServiceLabel}>
                  <Switch aria-label={autoStartServiceLabel} disabled={saving}
                    checked={settings.autoStartService}
                    onChange={(_e, data) => void update({ autoStartService: data.checked })} />
                </SettingCard>
                <SettingCard icon={Window16Regular}
                  title={platform === "windows" ? keepWebviewOnTrayLabel : `${keepWebviewOnTrayLabel}（${unsupportedLabel}）`}>
                  <Switch aria-label={keepWebviewOnTrayLabel}
                    checked={settings.keepWebviewOnTray}
                    disabled={saving || platform !== "windows"}
                    onChange={(_e, data) => void update({ keepWebviewOnTray: data.checked })} />
                </SettingCard>
                <SettingCard icon={Power20Regular} title={preventSleepLabel}>
                  <Switch aria-label={preventSleepLabel} disabled={saving}
                    checked={settings.preventSleep}
                    onChange={(_e, data) => void update({ preventSleep: data.checked })} />
                </SettingCard>
              </div>
            )}
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" onClick={closeSettings}>
              {closeLabel}
            </Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
