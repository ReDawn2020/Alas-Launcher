import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { acceptSnapshot, type LauncherSettings, type RepositorySettings, type Snapshot } from "./types";
import { resolveSettings } from "./settings";
import { translator, localeKeys } from "./i18n";
import dictionaries from "virtual:launcher-locales";

const bridge = vi.hoisted(() => ({
  native: false,
  command: vi.fn(),
  getContext: vi.fn(),
  receive: (_s: Snapshot) => {},
  close: () => {},
}));
const ready = (): Snapshot => ({
  sequence: 1,
  task_id: 1,
  phase: "idle",
  operation: null,
  update_version: null,
  update_notes: null,
  update_checked: true,
  backend_running: false,
  deployment_required: false,
  progress: null,
  error: null,
  error_code: null,
  error_hint: null,
  crash: null,
  connection_error: null,
  message: null,
  conflict: null,
  can_start: true,
  can_deploy: false,
  can_repair: true,
  can_stop: false,
  can_check: false,
  can_update: false,
  can_cancel: false,
});
const repository = (): RepositorySettings => ({ url: "https://example.com/my-alas.git", branch: "ReDawnUI" });
const defaultCommand = async (name: string) => {
  if (name === "settings_get") return resolveSettings();
  if (name === "repository_get") return repository();
  if (name === "repository_directory_get")
    return { saved: "", resolved: "C:\\ALAS\\Alas", dataDir: "C:\\ALAS\\.alas", warning: null, applied: false, detected: null };
};
vi.mock("./bridge", async (importOriginal) => ({
  SETTINGS_CHANGED_EVENT: (await importOriginal<typeof import("./bridge")>()).SETTINGS_CHANGED_EVENT,
  get native() { return bridge.native; },
  command: bridge.command,
  subscribeLogArchiveProgress: async () => () => {},
  getContext: bridge.getContext,
  subscribe: async (receive: (s: Snapshot) => void, close: () => void) => {
    bridge.receive = receive;
    bridge.close = close;
    receive(ready());
    return () => {};
  },
}));
beforeEach(() => {
  bridge.native = false;
  bridge.command.mockReset().mockImplementation(defaultCommand);
  bridge.getContext.mockReset().mockResolvedValue({ locale: "en", version: "2.2.5", platform: "windows", repositoryConfigured: true });
  window.matchMedia = vi.fn().mockReturnValue({
    matches: false,
    addEventListener() {},
    removeEventListener() {},
  });
  vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue();
  vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(() => {});
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});
const mount = async () => {
  render(<App />);
  await screen.findByRole("button", { name: /Run$/ });
};
const openSettings = async () => {
  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  // 安装目录与代码仓库现在是可折叠分组；等待数据到位后展开再操作表单。
  const toggle = await screen.findByRole("button", { name: "Install directory & repository" });
  await act(async () => { await Promise.resolve(); });
  if (toggle.getAttribute("aria-expanded") !== "true") fireEvent.click(toggle);
  await screen.findByRole("textbox", { name: "Repository URL" });
};
const send = (s: Partial<Snapshot>) => act(() => bridge.receive({ ...ready(), sequence: 2, ...s }));
const mockSettings = (initial: LauncherSettings = resolveSettings()) => {
  let settings = initial;
  bridge.command.mockImplementation(async (name: string, args?: { settings?: LauncherSettings }) => {
    if (name === "settings_set") settings = args!.settings!;
    if (name === "settings_get" || name === "settings_set") return settings;
    return defaultCommand(name);
  });
};

describe("launcher settings", () => {
  it("reports a settings save failure and rolls the switch back", async () => {
    bridge.command.mockImplementation(async (name: string) => {
      if (name === "settings_set") throw new Error("Settings permission denied");
      return defaultCommand(name);
    });
    await mount();
    await openSettings();
    const toggle = screen.getByRole("switch", { name: "Start the service on launch" });
    fireEvent.click(toggle);
    expect(await screen.findByRole("alert")).toHaveProperty("textContent", "Error: Settings permission denied");
    expect(toggle).toHaveProperty("checked", false);
  });
  it("does not replace unreadable saved settings with editable defaults", async () => {
    await mount();
    bridge.command.mockImplementation(async (name: string) => {
      if (name === "settings_get") throw new Error("Cannot read saved settings");
      return defaultCommand(name);
    });
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(await screen.findByRole("alert")).toHaveProperty("textContent", "Error: Cannot read saved settings");
    expect(screen.queryByRole("switch", { name: "Start the service on launch" })).toBeNull();
    expect(bridge.command.mock.calls.some(([name]) => name === "settings_set")).toBe(false);
  });
  it("keeps media settings in the supported contract while removing retired controls", async () => {
    const media = resolveSettings({ audioEnabled: true, customBackgroundVideo: "old.mp4" });
    const legacy = { ...media, skipUpdate: true, updateChannel: "canary", useMirrorChyan: true, mirrorChyanCdk: "old" };
    bridge.command.mockImplementation(async (name: string, args?: { settings: LauncherSettings }) => {
      if (name === "settings_get") return legacy;
      if (name === "settings_set") return args!.settings;
      return defaultCommand(name);
    });
    await mount();
    await openSettings();
    expect(screen.getByRole("switch", { name: "Play background music" })).toHaveProperty("checked", true);
    expect(screen.getByRole("switch", { name: "Disable background video" })).toHaveProperty("checked", false);
    expect(screen.getByText("Choose file", { selector: 'button[aria-label="Custom background video"]' })).toBeTruthy();
    for (const label of ["Skip updates", "Use MirrorChyan for source updates"]) {
      expect(screen.queryByRole("switch", { name: label })).toBeNull();
    }
    for (const label of ["Update channel", "Update download source"]) {
      expect(screen.queryByRole("combobox", { name: label })).toBeNull();
    }
    expect(screen.queryByLabelText("MirrorChyan CDK")).toBeNull();
    fireEvent.click(screen.getByRole("switch", { name: "Start the service on launch" }));
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("settings_set", { settings: { ...media, autoStartService: true } }));
  });
  it("keeps repository and launcher update preferences independent across restarts", async () => {
    mockSettings();
    await mount();
    await openSettings();
    const repo = () => screen.getByRole("switch", { name: "Skip ALAS updates on startup" });
    const self = () => screen.getByRole("switch", { name: "Skip launcher update checks on startup" });
    expect(repo()).toHaveProperty("checked", false);
    fireEvent.click(repo());
    await waitFor(() => expect(repo()).toHaveProperty("checked", true));
    expect(self()).toHaveProperty("checked", false);
    fireEvent.click(self());
    await waitFor(() => expect(self()).toHaveProperty("checked", true));
    cleanup();
    await mount();
    await openSettings();
    expect(repo()).toHaveProperty("checked", true);
    expect(self()).toHaveProperty("checked", true);
    expect(bridge.command.mock.calls.some(([name]) => name === "launcher_start")).toBe(false);
  });
  it("launches offline only for an eligible repository failure without persisting anything", async () => {
    await mount();
    await send({ phase: "error", operation: "start", error: "Git fetch failed", can_start_offline: true });
    const button = await screen.findByRole("button", { name: "Start offline once" });
    expect(screen.getByText(/this launch only/i)).toBeTruthy();
    fireEvent.click(button);
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("launcher_start_offline", { taskId: 1 }));
    expect(bridge.command.mock.calls.some(([name]) => name === "settings_set")).toBe(false);
    await send({ sequence: 3, task_id: 2, phase: "error", operation: "start", error: "local file error" });
    expect(screen.queryByRole("button", { name: "Start offline once" })).toBeNull();
  });
  it("defaults to the bundled frontend and saves local builds without starting a task", async () => {
    mockSettings(resolveSettings({ preventSleep: true }));
    await mount();
    await openSettings();
    const toggle = () => screen.getByRole("switch", { name: "Build frontend locally" });
    expect(toggle()).toHaveProperty("checked", false);
    fireEvent.click(toggle());
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("settings_set", {
      settings: resolveSettings({ preventSleep: true, buildFrontend: true }),
    }));
    cleanup();
    await mount();
    await openSettings();
    expect(toggle()).toHaveProperty("checked", true);
    expect(bridge.command.mock.calls.some(([name]) => /launcher_(start|repair)/.test(name))).toBe(false);
  });
  it("saves named mirrors without showing URL paths", async () => {
    mockSettings();
    await mount();
    await openSettings();
    fireEvent.click(screen.getByRole("combobox", { name: "Python source" }));
    const options = await screen.findAllByRole("option");
    expect(options.every(option => !option.textContent?.includes("http"))).toBe(true);
    fireEvent.click(screen.getByRole("option", { name: "Taobao mirror" }));
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("settings_set", { settings: { ...resolveSettings(), pythonSource: "npmmirror" } }));
  });
  it("saves the Node.js mirror independently and restores it after remounting", async () => {
    mockSettings(resolveSettings({ pythonSource: "npmmirror" }));
    await mount();
    await openSettings();
    fireEvent.click(screen.getByRole("combobox", { name: "Node.js source" }));
    expect((await screen.findAllByRole("option")).map(option => option.textContent)).toEqual(["Auto", "Taobao mirror", "Nanjing University", "Official source"]);
    fireEvent.click(screen.getByRole("option", { name: "Nanjing University" }));
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("settings_set", { settings: { ...resolveSettings(), nodejsSource: "nju", pythonSource: "npmmirror" } }));
    cleanup();
    await mount();
    await openSettings();
    expect(screen.getByRole("combobox", { name: "Node.js source" }).textContent).toContain("Nanjing University");
  });
  it("saves reduced motion and sleep prevention independently", async () => {
    mockSettings();
    await mount();
    await openSettings();
    fireEvent.click(screen.getByRole("switch", { name: "Reduce motion" }));
    await waitFor(() => expect(document.documentElement.classList.contains("reduced-motion")).toBe(true));
    fireEvent.click(screen.getByRole("switch", { name: "Prevent automatic sleep" }));
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("settings_set", { settings: { ...resolveSettings(), reducedMotion: true, preventSleep: true } }));
  });
  it("syncs language on focus with the dialog open and restores system language", async () => {
    await mount();
    await openSettings();
    mockSettings(resolveSettings({ language: "ja" }));
    fireEvent.focus(window);
    const ja = translator("ja");
    const field = await screen.findByRole("combobox", { name: ja("settings_language") });
    await waitFor(() => expect(field.textContent).toContain("日本語"));
    fireEvent.click(field);
    fireEvent.click(await screen.findByRole("option", { name: ja("lang_auto") }));
    await screen.findByRole("combobox", { name: "Language" });
    expect(document.documentElement.lang).toBe("en");
    expect(bridge.command).toHaveBeenCalledWith("settings_set", { settings: expect.objectContaining({ language: null }) });
  });
  it("keeps all five language choices", async () => {
    await mount();
    await openSettings();
    fireEvent.click(screen.getByRole("combobox", { name: "Language" }));
    expect((await screen.findAllByRole("option")).map(option => option.textContent)).toEqual([
      "Follow system", "简体中文", "繁體中文", "日本語", "English", "猫娘语 (ฅ'ω'ฅ)",
    ]);
  });
  it("accepts an accent color typed one character at a time", async () => {
    mockSettings();
    await mount();
    await openSettings();
    fireEvent.click(screen.getByRole("button", { name: "Accent color" }));
    const input = await screen.findByRole("textbox", { name: "Accent color" });
    const apply = screen.getByRole("button", { name: "Apply" });
    fireEvent.change(input, { target: { value: "#f0" } });
    expect(input).toHaveProperty("value", "#f0");
    expect(apply).toHaveProperty("disabled", true);
    fireEvent.change(input, { target: { value: "#F00707" } });
    fireEvent.click(apply);
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("settings_set", { settings: { ...resolveSettings(), accentColor: "#f00707" } }));
  });
});

describe("repository settings", () => {
  it("loads the existing repository, saves only on confirmation, and never updates or starts it", async () => {
    let saved = repository();
    bridge.command.mockImplementation(async (name: string, args?: { repository: RepositorySettings }) => {
      if (name === "repository_get") return saved;
      if (name === "repository_set") { saved = args!.repository; return saved; }
      return defaultCommand(name);
    });
    await mount();
    await openSettings();
    expect(screen.getByRole("textbox", { name: "Repository URL" })).toHaveProperty("value", saved.url);
    const save = screen.getByRole("button", { name: "Save repository settings" });
    expect(save).toHaveProperty("disabled", true);
    fireEvent.change(screen.getByRole("textbox", { name: "Repository URL" }), { target: { value: " https://example.com/custom.git " } });
    fireEvent.change(screen.getByRole("textbox", { name: "Branch" }), { target: { value: " custom-branch " } });
    expect(bridge.command.mock.calls.some(([name]) => name === "repository_set")).toBe(false);
    fireEvent.click(save);
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("repository_set", { repository: { url: "https://example.com/custom.git", branch: "custom-branch" } }));
    expect(await screen.findByRole("status")).toHaveProperty("textContent", "Repository settings saved.");
    expect(save).toHaveProperty("disabled", true);
    expect(bridge.command.mock.calls.some(([name]) => /update|launcher_start|settings_set/.test(name))).toBe(false);
    cleanup();
    await mount();
    await openSettings();
    expect(screen.getByRole("textbox", { name: "Branch" })).toHaveProperty("value", "custom-branch");
  });
  it("keeps rejected repository edits available for correction and retry", async () => {
    bridge.command.mockImplementation(async (name: string) => {
      if (name === "repository_set") throw new Error("Invalid branch");
      return defaultCommand(name);
    });
    await mount();
    await openSettings();
    const branch = screen.getByRole("textbox", { name: "Branch" });
    const save = screen.getByRole("button", { name: "Save repository settings" });
    fireEvent.change(branch, { target: { value: "bad branch" } });
    fireEvent.click(save);
    expect(await screen.findByRole("alert")).toHaveProperty("textContent", "Error: Invalid branch");
    expect(branch).toHaveProperty("value", "bad branch");
    expect(save).toHaveProperty("disabled", false);
    fireEvent.change(branch, { target: { value: "" } });
    expect(save).toHaveProperty("disabled", true);
    expect(screen.queryByText("Repository settings saved.")).toBeNull();
  });
});

describe("install directory", () => {
  it("keeps the install and repository group collapsed by default", async () => {
    bridge.command.mockImplementation(async (name: string) => {
      if (name === "repository_directory_get")
        return { saved: "C:\\ALAS", resolved: "C:\\ALAS\\Alas", dataDir: "C:\\ALAS\\.alas", warning: null, applied: true, detected: null };
      return defaultCommand(name);
    });
    await mount();
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const toggle = await screen.findByRole("button", { name: "Install directory & repository" });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("textbox", { name: "Repository URL" })).toBeNull();
    expect(bridge.command.mock.calls.some(([name]) => name === "repository_get" || name === "repository_directory_get")).toBe(false);
    fireEvent.click(toggle);
    const branch = await screen.findByRole("textbox", { name: "Branch" });
    fireEvent.change(branch, { target: { value: "draft" } });
    fireEvent.click(toggle);
    fireEvent.click(toggle);
    expect(branch).toHaveProperty("value", "draft");
    expect(bridge.command.mock.calls.filter(([name]) => name === "repository_get")).toHaveLength(1);
  });
  it("restarts the launcher after closing settings when the install directory is not applied", async () => {
    bridge.command.mockImplementation(async (name: string) => {
      if (name === "repository_directory_pick") return "D:\\ALAS";
      if (name === "repository_directory_set")
        return { saved: "D:\\ALAS", resolved: "C:\\ALAS\\Alas", dataDir: "C:\\ALAS\\.alas", warning: null, applied: false, detected: null };
      return defaultCommand(name);
    });
    await mount();
    await openSettings();
    fireEvent.click(screen.getByRole("button", { name: "Browse…" }));
    expect(await screen.findByText(/closing settings/i)).toBeTruthy();
    const dialog = screen.getByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Close" }));
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("launcher_restart"));
  });
});

describe("background media", () => {
  const enableNativeAssets = () => {
    bridge.native = true;
    vi.stubGlobal("__TAURI_INTERNALS__", {
      convertFileSrc: (filePath: string) => `http://asset.localhost/${encodeURIComponent(filePath)}`,
    });
  };
  const video = () => document.querySelector<HTMLVideoElement>("video")!;
  const poster = () => document.querySelector<HTMLImageElement>("img[aria-hidden='true']")!;
  const chooseFile = (kind: "image" | "video") => screen.getByText("Choose file", {
    selector: `button[aria-label="Custom background ${kind}"]`,
  });
  const clearFile = async (kind: "image" | "video") => {
    const menuButton = within(screen.getByRole("alertdialog"))
      .getAllByRole("button", { name: `Custom background ${kind}` })
      .find(button => button.hasAttribute("aria-haspopup"))!;
    fireEvent.click(menuButton);
    fireEvent.click(await screen.findByRole("menuitem", { name: "Clear" }));
  };
  it.each([
    { disableBackgroundVideo: true },
    { reducedMotion: true },
  ])("waits for saved media preferences before loading or playing video: %j", async (saved) => {
    let complete!: (settings: LauncherSettings) => void;
    const pending = new Promise<LauncherSettings>((resolve) => { complete = resolve; });
    bridge.command.mockImplementation((name: string) => name === "settings_get" ? pending : defaultCommand(name));
    await mount();
    expect(video()).toBeNull();
    expect(HTMLMediaElement.prototype.play).not.toHaveBeenCalled();
    await act(async () => { complete(resolveSettings(saved)); });
    if (saved.disableBackgroundVideo) expect(video()).toBeNull();
    else expect(video()).not.toBeNull();
    expect(HTMLMediaElement.prototype.play).not.toHaveBeenCalled();
  });
  it("plays the built-in looping video muted by default without autoplay", async () => {
    await mount();
    expect(poster()).toBeTruthy();
    expect(video().getAttribute("src")).toContain("bg.mp4");
    expect(video().getAttribute("poster")).toBe(poster().getAttribute("src"));
    expect(video()).toHaveProperty("muted", true);
    expect(video()).toHaveProperty("loop", true);
    expect(video()).toHaveProperty("playsInline", true);
    expect(video()).toHaveProperty("preload", "none");
    expect(video().hasAttribute("autoplay")).toBe(false);
    await waitFor(() => expect(HTMLMediaElement.prototype.play).toHaveBeenCalled());
    expect(document.querySelector("audio")).toBeNull();
  });
  it("restores audio and disabled video, then applies both switches without reloading the video", async () => {
    mockSettings(resolveSettings({ audioEnabled: true, disableBackgroundVideo: true }));
    await mount();
    expect(video()).toBeNull();
    expect(poster()).toBeTruthy();
    await openSettings();
    const audio = screen.getByRole("switch", { name: "Play background music" });
    const disabled = screen.getByRole("switch", { name: "Disable background video" });
    expect(audio).toHaveProperty("checked", true);
    expect(disabled).toHaveProperty("checked", true);
    fireEvent.click(disabled);
    await waitFor(() => expect(video()).toHaveProperty("muted", false));
    const element = video();
    await waitFor(() => expect(element.play).toHaveBeenCalled());
    const source = element.src;
    vi.mocked(element.pause).mockClear();
    vi.mocked(element.play).mockClear();
    fireEvent.click(audio);
    await waitFor(() => expect(element).toHaveProperty("muted", true));
    expect(element.pause).not.toHaveBeenCalled();
    expect(element.play).not.toHaveBeenCalled();
    expect(video()).toBe(element);
    expect(video().src).toBe(source);
    fireEvent.click(disabled);
    await waitFor(() => expect(video()).toBeNull());
    expect(bridge.command).toHaveBeenCalledWith("settings_set", {
      settings: resolveSettings({ audioEnabled: false, disableBackgroundVideo: true }),
    });
    cleanup();
    await mount();
    expect(video()).toBeNull();
  });
  it("reuses saved settings without extra reads or reloading an unchanged custom image and video", async () => {
    enableNativeAssets();
    mockSettings(resolveSettings({ customBackgroundImage: "C:/backgrounds/still.webp", customBackgroundVideo: "C:/backgrounds/loop.mp4" }));
    await mount();
    await openSettings();
    const image = poster();
    const imageSrc = image.src;
    const element = video();
    const videoSrc = element.src;
    const reads = bridge.command.mock.calls.filter(([name]) => name === "settings_get").length;
    const toggle = screen.getByRole("switch", { name: "Start the service on launch" });
    fireEvent.click(toggle);
    await waitFor(() => expect(toggle).toHaveProperty("disabled", false));
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("settings_set", { settings: resolveSettings({ customBackgroundImage: "C:/backgrounds/still.webp", customBackgroundVideo: "C:/backgrounds/loop.mp4", autoStartService: true }) }));
    expect(bridge.command.mock.calls.filter(([name]) => name === "settings_get")).toHaveLength(reads);
    expect(poster()).toBe(image);
    expect(image.src).toBe(imageSrc);
    expect(video()).toBe(element);
    expect(element.src).toBe(videoSrc);
    expect(element.poster).toBe(imageSrc);
  });
  it("switches a playing video to the selected image, refreshes reused paths, and restores the built-in image on clear", async () => {
    enableNativeAssets();
    const path = "C:/backgrounds/custom.webp";
    let settings = resolveSettings();
    bridge.command.mockImplementation(async (name: string, args?: { settings: LauncherSettings }) => {
      if (name === "pick_background_file") return path;
      if (name === "settings_set") settings = args!.settings;
      if (name === "settings_get" || name === "settings_set") return settings;
      return defaultCommand(name);
    });
    await mount();
    const background = poster();
    const original = background.src;
    expect(video()).not.toBeNull();
    await openSettings();
    fireEvent.click(chooseFile("image"));
    await waitFor(() => expect(background.src).toContain(encodeURIComponent(path)));
    expect(video()).toBeNull();
    expect(settings.disableBackgroundVideo).toBe(true);
    expect(screen.getByRole("switch", { name: "Disable background video" })).toHaveProperty("checked", true);
    expect(bridge.command).toHaveBeenCalledWith("pick_background_file", { kind: "image" });
    const first = background.src;
    fireEvent.click(chooseFile("image"));
    await waitFor(() => expect(background.src).not.toBe(first));
    await clearFile("image");
    await waitFor(() => expect(settings.customBackgroundImage).toBeNull());
    await waitFor(() => expect(background.src).toBe(original));
    expect(video()).toBeNull();
  });
  it("keeps the saved static image when a new image fails to save", async () => {
    enableNativeAssets();
    const old = "C:/backgrounds/old.webp";
    bridge.command.mockImplementation(async (name: string) => {
      if (name === "settings_get") return resolveSettings({ customBackgroundImage: old, disableBackgroundVideo: true });
      if (name === "pick_background_file") return "C:/backgrounds/new.webp";
      if (name === "settings_set") throw new Error("Cannot save image");
      return defaultCommand(name);
    });
    await mount();
    await openSettings();
    fireEvent.click(chooseFile("image"));
    expect(await screen.findByRole("alert")).toHaveProperty("textContent", "Error: Cannot save image");
    expect(poster().src).toContain(encodeURIComponent(old));
  });
  it("imports a video, refreshes the same path, falls back on failure, and clears back to the built-in video", async () => {
    enableNativeAssets();
    const path = "C:/backgrounds/custom video.mp4";
    const image = "C:/backgrounds/poster.webp";
    let settings = resolveSettings({ disableBackgroundVideo: true, audioEnabled: true, customBackgroundImage: image });
    bridge.command.mockImplementation(async (name: string, args?: { settings: LauncherSettings }) => {
      if (name === "pick_background_file") return path;
      if (name === "settings_set") settings = args!.settings;
      if (name === "settings_get" || name === "settings_set") return settings;
      return defaultCommand(name);
    });
    await mount();
    await openSettings();
    fireEvent.click(chooseFile("video"));
    await waitFor(() => expect(video()?.src).toContain(encodeURIComponent(path)));
    expect(bridge.command).toHaveBeenCalledWith("pick_background_file", { kind: "video" });
    expect(settings).toEqual(resolveSettings({ audioEnabled: true, customBackgroundVideo: path, customBackgroundImage: image }));
    expect(video()).toHaveProperty("muted", false);
    expect(video().poster).toContain(encodeURIComponent(image));
    const first = video().src;
    fireEvent.click(chooseFile("video"));
    await waitFor(() => expect(video().src).not.toBe(first));
    expect(video().src).toContain("?v=");
    const retried = video().src;
    fireEvent.error(video());
    await waitFor(() => expect(video().src).toContain("bg.mp4"));
    expect(await screen.findByText(translator("en")("settings_background_video_failed"))).toBeTruthy();
    expect(settings.customBackgroundVideo).toBe(path);
    // 失败不清除已保存的视频；重新选择同一路径允许重新尝试解码。
    fireEvent.click(chooseFile("video"));
    await waitFor(() => expect(video().src).toContain(encodeURIComponent(path)));
    expect(video().src).not.toBe(retried);
    expect(screen.queryByText(translator("en")("settings_background_video_failed"))).toBeNull();
    const source = video().src;
    const element = video();
    fireEvent.click(screen.getByRole("switch", { name: "Play background music" }));
    await waitFor(() => expect(video()).toHaveProperty("muted", true));
    expect(video()).toBe(element);
    expect(video().src).toBe(source);
    await clearFile("video");
    await waitFor(() => expect(settings.customBackgroundVideo).toBeNull());
    await waitFor(() => expect(video().src).toContain("bg.mp4"));
    expect(poster().src).toContain(encodeURIComponent(image));
    expect(settings.audioEnabled).toBe(false);
  });
  it("rolls back a rejected video selection and leaves cancelled selections untouched", async () => {
    enableNativeAssets();
    const old = "C:/backgrounds/old.mp4";
    let selection: string | null = "C:/backgrounds/new.mp4";
    bridge.command.mockImplementation(async (name: string) => {
      if (name === "settings_get") return resolveSettings({ customBackgroundVideo: old });
      if (name === "pick_background_file") return selection;
      if (name === "settings_set") throw new Error("Cannot save video");
      return defaultCommand(name);
    });
    await mount();
    const source = video().src;
    await openSettings();
    fireEvent.click(chooseFile("video"));
    expect(await screen.findByRole("alert")).toHaveProperty("textContent", "Error: Cannot save video");
    expect(video().src).toBe(source);
    expect(video().src).toContain(encodeURIComponent(old));
    selection = null;
    const saves = bridge.command.mock.calls.filter(([name]) => name === "settings_set").length;
    fireEvent.click(chooseFile("video"));
    await waitFor(() => expect(chooseFile("video")).toHaveProperty("disabled", false));
    expect(bridge.command.mock.calls.filter(([name]) => name === "settings_set")).toHaveLength(saves);
    expect(video().src).toBe(source);
  });
  it("restores a saved custom video in Tauri and uses built-in assets in browser preview", async () => {
    const path = "C:/backgrounds/saved.mp4";
    const image = "C:/backgrounds/saved.webp";
    mockSettings(resolveSettings({ customBackgroundVideo: path, customBackgroundImage: image, audioEnabled: true }));
    await mount();
    expect(video().src).toContain("bg.mp4");
    expect(poster().src).not.toContain(encodeURIComponent(image));
    cleanup();
    enableNativeAssets();
    await mount();
    expect(video().src).toContain(encodeURIComponent(path));
    expect(video().src).toContain("?v=");
    expect(video()).toHaveProperty("muted", false);
    expect(poster().src).toContain(encodeURIComponent(image));
  });
  it.each([false, true])("uses the launcher switch for custom video when system reduced motion is %s, while pausing on hide and unmount", async (systemReduced) => {
    let hidden = false;
    let reduced = systemReduced;
    const motionQuery = "(prefers-reduced-motion: reduce)";
    const motionListeners = new Set<(event: MediaQueryListEvent) => void>();
    const motionChanged = () => {
      const event = { matches: reduced, media: motionQuery } as MediaQueryListEvent;
      for (const listener of [...motionListeners]) listener(event);
    };
    const defaultMatchMedia = window.matchMedia;
    vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
    window.matchMedia = vi.fn().mockImplementation((query: string) => query === motionQuery ? {
      media: query,
      get matches() { return reduced; },
      addEventListener: (_event: string, callback: (event: MediaQueryListEvent) => void) => {
        motionListeners.add(callback);
      },
      removeEventListener: (_event: string, callback: (event: MediaQueryListEvent) => void) => {
        motionListeners.delete(callback);
      },
    } : defaultMatchMedia(query));
    enableNativeAssets();
    mockSettings(resolveSettings({ customBackgroundVideo: "C:/backgrounds/motion.mp4" }));
    await mount();
    await openSettings();
    const play = vi.mocked(HTMLMediaElement.prototype.play);
    const pause = vi.mocked(HTMLMediaElement.prototype.pause);
    const motionSwitch = screen.getByRole("switch", { name: "Reduce motion" });
    const pausedHint = translator("en")("settings_background_video_paused");
    expect(motionSwitch).toHaveProperty("checked", false);
    expect(screen.queryByText(pausedHint)).toBeNull();
    expect(video().src).toContain(encodeURIComponent("C:/backgrounds/motion.mp4"));
    await waitFor(() => expect(play).toHaveBeenCalled());
    play.mockClear();
    pause.mockClear();
    act(() => { hidden = true; document.dispatchEvent(new Event("visibilitychange")); });
    expect(pause).toHaveBeenCalledOnce();
    expect(play).not.toHaveBeenCalled();
    act(() => { hidden = false; document.dispatchEvent(new Event("visibilitychange")); });
    expect(play).toHaveBeenCalledOnce();
    pause.mockClear();
    act(() => { reduced = !systemReduced; motionChanged(); });
    act(() => { reduced = true; motionChanged(); });
    expect(pause).not.toHaveBeenCalled();
    expect(screen.queryByText(pausedHint)).toBeNull();
    fireEvent.click(motionSwitch);
    await waitFor(() => expect(document.documentElement.classList.contains("reduced-motion")).toBe(true));
    expect(await screen.findByText(pausedHint)).toBeTruthy();
    play.mockClear();
    act(() => { hidden = true; document.dispatchEvent(new Event("visibilitychange")); });
    act(() => { hidden = false; document.dispatchEvent(new Event("visibilitychange")); });
    expect(play).not.toHaveBeenCalled();
    fireEvent.click(motionSwitch);
    await waitFor(() => expect(document.documentElement.classList.contains("reduced-motion")).toBe(false));
    await waitFor(() => expect(screen.queryByText(pausedHint)).toBeNull());
    await waitFor(() => expect(play).toHaveBeenCalled());
    pause.mockClear();
    cleanup();
    expect(pause).toHaveBeenCalled();
    expect(motionListeners.size).toBe(0);
  });
  it("handles a rejected play promise without interrupting launcher controls", async () => {
    vi.mocked(HTMLMediaElement.prototype.play).mockRejectedValue(new Error("Playback is blocked"));
    await mount();
    fireEvent.click(screen.getByRole("button", { name: /Run$/ }));
    expect(bridge.command).toHaveBeenCalledWith("launcher_start");
    expect(screen.queryByRole("alert")).toBeNull();
  });
});

describe("launcher actions", () => {
  it("keeps initialization errors visible after state pushes", async () => {
    bridge.getContext.mockRejectedValueOnce("Context permission denied");
    render(<App />);
    expect(await screen.findByText("Context permission denied")).toBeTruthy();
    await send({ sequence: 3 });
    expect(screen.getByText("Context permission denied")).toBeTruthy();
  });
  it("shows Deploy for missing components and Run after deployment", async () => {
    await mount();
    await send({ deployment_required: true, can_start: false, can_deploy: true });
    fireEvent.click(screen.getByRole("button", { name: /Deploy$/ }));
    expect(bridge.command).toHaveBeenCalledWith("launcher_deploy");
    expect(bridge.command).not.toHaveBeenCalledWith("launcher_start");
    expect(screen.getByRole("button", { name: /Deploy$/ }).getAttribute("title")).toBe("Download missing components. Click Run after deployment finishes.");
    await send({ sequence: 3, deployment_required: false });
    expect(screen.getByRole("button", { name: /Run$/ })).toBeTruthy();
    expect(bridge.command).not.toHaveBeenCalledWith("launcher_start");
    fireEvent.click(screen.getByRole("button", { name: /Run$/ }));
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("launcher_start"));
  });
  it("launches only when the Rust snapshot permits it", async () => {
    await mount();
    await send({ can_start: false });
    expect(screen.getByRole("button", { name: /Run$/ })).toHaveProperty("disabled", true);
    await send({ sequence: 3, can_start: true });
    fireEvent.click(screen.getByRole("button", { name: /Run$/ }));
    expect(bridge.command).toHaveBeenCalledWith("launcher_start");
  });
  it("ignores legacy launcher update metadata and never exposes updater actions", async () => {
    await mount();
    await send({ phase: "update_available", update_version: "9.9.9", update_notes: "Old notice", update_checked: false, can_check: true, can_update: true, can_start: true });
    expect(screen.queryByRole("button", { name: /Update launcher/ })).toBeNull();
    expect(screen.queryByText(/Old notice|9\.9\.9/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /Run$/ }));
    expect(bridge.command).toHaveBeenCalledWith("launcher_start");
    expect(bridge.command.mock.calls.some(([name]) => /launcher_(check|install)_update/.test(name))).toBe(false);
  });
  it("keeps a rejected launch visible across snapshots and permits retry", async () => {
    await mount();
    bridge.command.mockRejectedValueOnce("This operation is only allowed from a local launcher page.");
    fireEvent.click(screen.getByRole("button", { name: /Run$/ }));
    expect(await screen.findByText("This operation is only allowed from a local launcher page.")).toBeTruthy();
    await send({ sequence: 3 });
    expect(screen.getByText("This operation is only allowed from a local launcher page.")).toBeTruthy();
    fireEvent.click(within(screen.getByRole("alertdialog")).getByRole("button", { name: "Close" }));
    fireEvent.click(screen.getByRole("button", { name: /Run$/ }));
    await waitFor(() => expect(bridge.command.mock.calls.filter(([name]) => name === "launcher_start")).toHaveLength(2));
  });
  it("confirms repair and never starts the service as a side effect", async () => {
    await mount();
    await send({ phase: "error", operation: "repair", error: "venv broken", can_start: false, can_repair: true });
    fireEvent.click(screen.getByRole("button", { name: /Retry repair/ }));
    expect(bridge.command).not.toHaveBeenCalledWith("launcher_repair");
    fireEvent.click(screen.getByRole("button", { name: "Start repair" }));
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("launcher_repair"));
    expect(bridge.command).not.toHaveBeenCalledWith("launcher_start");
  });
  it("keeps repair disabled until the running service is stopped", async () => {
    await mount();
    await send({ phase: "running", backend_running: true, can_start: false, can_repair: false, can_stop: true });
    expect(screen.getByRole("button", { name: /Repair environment/ })).toHaveProperty("disabled", true);
    fireEvent.click(screen.getByRole("button", { name: /Stop service/ }));
    expect(bridge.command).toHaveBeenCalledWith("launcher_stop");
  });
  it("does not open a termination confirmation for a startup conflict snapshot", async () => {
    await mount();
    await send({
      phase: "error",
      operation: "start",
      conflict: [{ pid: 4321, name: "python.exe", reason: "listening", allowed: true }],
    });
    expect(screen.queryByText(/PID 4321/)).toBeNull();
    expect(bridge.command).not.toHaveBeenCalledWith("launcher_kill_conflicts");
  });
  it("cancels a running task by clicking the launch button twice", async () => {
    await mount();
    await send({ phase: "starting", can_start: false, can_cancel: true, can_repair: false });
    fireEvent.click(screen.getByRole("button", { name: /Starting/ }));
    expect(bridge.command).not.toHaveBeenCalledWith("launcher_cancel");
    fireEvent.click(screen.getByRole("button", { name: /Click again to cancel/ }));
    expect(bridge.command).toHaveBeenCalledWith("launcher_cancel");
  });
  it("does not cancel a task until the exit confirmation is accepted", async () => {
    await mount();
    act(() => bridge.close());
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(bridge.command).not.toHaveBeenCalledWith("launcher_cancel_and_exit");
    act(() => bridge.close());
    fireEvent.click(screen.getByRole("button", { name: "Cancel task and exit" }));
    expect(bridge.command).toHaveBeenCalledWith("launcher_cancel_and_exit");
  });
});

describe("snapshot ordering and progress", () => {
  it("accepts the newest snapshot and rejects stale, duplicate and invalid sequences", () => {
    const current = { ...ready(), sequence: 4 };
    for (const sequence of [0, 2, 4, NaN, Infinity, -1, 0.5]) expect(acceptSnapshot(current, { ...ready(), sequence })).toBe(current);
    const next = { ...ready(), sequence: 5 };
    expect(acceptSnapshot(current, next)).toBe(next);
  });
  it("shows the current step on the launch button without raw output", async () => {
    await mount();
    await send({ phase: "starting", can_start: false, can_cancel: true, progress: {
      title: "Preparing", detail: "FETCH REPOSITORY BRANCH", subtitle: "", progress: 80.5,
      uv_progress: { progress: 65, detail: "Dependencies", task_id: 1 }, is_error: false, terminal: false, sequence: 1,
    } });
    const button = screen.getByRole("button", { name: "Preparing" });
    expect(button.querySelector<HTMLElement>("span[style*='scaleX']")?.style.transform).toBe("scaleX(0.805)");
    expect(button).toHaveProperty("disabled", false);
    fireEvent.click(button);
    expect(screen.getByText(/Click again to cancel/)).toBeTruthy();
    expect(screen.queryByText(/FETCH|Dependencies/)).toBeNull();
  });
  it("shows cancelling instead of the stale step after cancellation", async () => {
    await mount();
    await send({ phase: "cancelling", can_start: false, can_cancel: true, progress: {
      title: "Preparing", detail: "FETCH REPOSITORY BRANCH", subtitle: "", progress: 42, is_error: false, terminal: false, sequence: 2,
    } });
    expect(screen.getByRole("button", { name: "Cancelling" })).toBeTruthy();
    expect(screen.queryByText("Preparing")).toBeNull();
  });
});

it("uses complete, matching translations in all five languages", () => {
  for (const locale of ["zh-CN", "zh-TW", "ja", "en", "zh-neko"]) {
    expect(Object.keys(dictionaries[locale]).sort()).toEqual([...localeKeys].sort());
    for (const key of localeKeys) expect(translator(locale)(key)).not.toBe(key);
  }
});
