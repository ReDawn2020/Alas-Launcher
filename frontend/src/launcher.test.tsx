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
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  });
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
  it("saves only the supported settings contract and removes retired controls", async () => {
    const legacy = { ...resolveSettings(), audioEnabled: true, customBackgroundVideo: "old.mp4", skipUpdate: true, updateChannel: "canary", useMirrorChyan: true, mirrorChyanCdk: "old" };
    bridge.command.mockImplementation(async (name: string, args?: { settings: LauncherSettings }) => {
      if (name === "settings_get") return legacy;
      if (name === "settings_set") return args!.settings;
      return defaultCommand(name);
    });
    await mount();
    await openSettings();
    for (const label of ["Play background music", "Disable background video", "Skip updates", "Use MirrorChyan for source updates"]) {
      expect(screen.queryByRole("switch", { name: label })).toBeNull();
    }
    for (const label of ["Update channel", "Update download source"]) {
      expect(screen.queryByRole("combobox", { name: label })).toBeNull();
    }
    expect(screen.queryByLabelText("Custom background video")).toBeNull();
    expect(screen.queryByLabelText("MirrorChyan CDK")).toBeNull();
    fireEvent.click(screen.getByRole("switch", { name: "Start the service on launch" }));
    await waitFor(() => expect(bridge.command).toHaveBeenCalledWith("settings_set", { settings: { ...resolveSettings(), autoStartService: true } }));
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

describe("static background", () => {
  const enableNativeAssets = () => {
    bridge.native = true;
    vi.stubGlobal("__TAURI_INTERNALS__", {
      convertFileSrc: (filePath: string) => `http://asset.localhost/${encodeURIComponent(filePath)}`,
    });
  };
  it("only renders a static built-in background without media elements", async () => {
    await mount();
    expect(document.querySelector("img[aria-hidden='true']")).toBeTruthy();
    expect(document.querySelector("video, audio")).toBeNull();
  });
  it("persists an image selection, refreshes reused paths, and restores the built-in image on clear", async () => {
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
    const background = document.querySelector<HTMLImageElement>("img[aria-hidden='true']")!;
    const original = background.src;
    await openSettings();
    const choose = screen.getByText("Choose file", { selector: 'button[aria-label="Custom background image"]' });
    fireEvent.click(choose);
    await waitFor(() => expect(background.src).toContain(encodeURIComponent(path)));
    expect(bridge.command).toHaveBeenCalledWith("pick_background_file", { kind: "image" });
    const first = background.src;
    fireEvent.click(choose);
    await waitFor(() => expect(background.src).not.toBe(first));
    const settingsDialog = screen.getByRole("alertdialog");
    const menuButton = within(settingsDialog).getAllByRole("button", { name: "Custom background image" })
      .find(button => button.hasAttribute("aria-haspopup"))!;
    fireEvent.click(menuButton);
    fireEvent.click(await screen.findByRole("menuitem", { name: "Clear" }));
    await waitFor(() => expect(settings.customBackgroundImage).toBeNull());
    await waitFor(() => expect(background.src).toBe(original));
    expect(document.querySelector("video, audio")).toBeNull();
  });
  it("keeps the saved static image when a new image fails to save", async () => {
    enableNativeAssets();
    const old = "C:/backgrounds/old.webp";
    bridge.command.mockImplementation(async (name: string) => {
      if (name === "settings_get") return resolveSettings({ customBackgroundImage: old });
      if (name === "pick_background_file") return "C:/backgrounds/new.webp";
      if (name === "settings_set") throw new Error("Cannot save image");
      return defaultCommand(name);
    });
    await mount();
    await openSettings();
    fireEvent.click(screen.getByText("Choose file", { selector: 'button[aria-label="Custom background image"]' }));
    expect(await screen.findByRole("alert")).toHaveProperty("textContent", "Error: Cannot save image");
    expect(document.querySelector<HTMLImageElement>("img[aria-hidden='true']")!.src).toContain(encodeURIComponent(old));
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
