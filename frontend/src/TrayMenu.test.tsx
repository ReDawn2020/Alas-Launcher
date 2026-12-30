import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { TrayMenu } from "./TrayMenu";

const bridge = vi.hoisted(() => ({ command: vi.fn(), listen: vi.fn(), unlisten: vi.fn() }));
vi.mock("./bridge", () => ({ native: true, command: bridge.command, getContext: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: bridge.listen }));

interface TestTrayView {
  locale: string;
  reducedMotion: boolean;
  instances: { name: string; status: string; stagger?: string }[];
  opening?: boolean;
}
const initial = (): TestTrayView => ({ locale: "en", reducedMotion: false, instances: [] });
let receive: (event: { payload: TestTrayView }) => void;

beforeEach(() => {
  bridge.command.mockReset().mockImplementation(async (name: string) => name === "tray_menu_ready" ? initial() : undefined);
  bridge.unlisten.mockReset();
  bridge.listen.mockReset().mockImplementation(async (_event, callback) => {
    receive = callback;
    return bridge.unlisten;
  });
});
afterEach(cleanup);

const mount = async () => {
  render(<TrayMenu />);
  await screen.findByRole("menuitem", { name: "Home" });
};

describe("Fluent tray popup", () => {
  it("subscribes before acknowledging readiness and exposes base actions without a backend query", async () => {
    await mount();
    expect(bridge.listen.mock.invocationCallOrder[0]).toBeLessThan(bridge.command.mock.invocationCallOrder[0]);
    expect(screen.getAllByRole("menuitem").map(item => item.textContent)).toEqual(["Home", "Show / Hide", "Exit"]);
    expect(bridge.command).toHaveBeenCalledWith("tray_menu_ready");
    expect(bridge.command.mock.calls.some(([name]) => name === "tray_instances")).toBe(false);
    fireEvent.click(screen.getByRole("menuitem", { name: "Show / Hide" }));
    expect(bridge.command).toHaveBeenCalledWith("tray_menu_action", { id: "toggle" });
  });

  it("refreshes language, motion preference and scheduler actions from the display snapshot", async () => {
    await mount();
    act(() => receive({ payload: { locale: "zh-CN", reducedMotion: true, instances: [
      { name: "主号", status: "running" }, { name: "二号", status: "stopped" },
    ] } }));
    expect(screen.getByRole("menu").getAttribute("data-motion")).toBe("off");
    expect(screen.getByRole("menuitem", { name: "首页" })).toBeTruthy();
    fireEvent.click(screen.getByRole("menuitem", { name: /主号/ }));
    expect(bridge.command).toHaveBeenCalledWith("tray_menu_action", { id: "scheduler:stop:主号" });
    fireEvent.click(screen.getByRole("menuitem", { name: /二号/ }));
    expect(bridge.command).toHaveBeenCalledWith("tray_menu_action", { id: "scheduler:start:二号" });
    act(() => receive({ payload: initial() }));
    expect(screen.getAllByRole("menuitem")).toHaveLength(3);
    expect(screen.queryByText("主号")).toBeNull();
  });

  it("shows stagger states without changing live scheduler actions", async () => {
    await mount();
    const labels = ["排队中", "轮换中", "临时豁免", "等待任务", "独立运行"];
    const instances = ["waiting", "running", "exempt", "idle", "independent"].map((stagger, i) =>
      ({ name: "设备" + i, status: "running", stagger }));
    act(() => receive({ payload: { ...initial(), locale: "zh-CN", instances } }));
    labels.forEach((label, i) => {
      const row = screen.getByRole("menuitem", { name: new RegExp("设备" + i) });
      expect(row.textContent).toContain(label);
      fireEvent.click(row);
      expect(bridge.command).toHaveBeenCalledWith("tray_menu_action", { id: "scheduler:stop:设备" + i });
    });
  });

  it("supports initial focus, arrows, wrapping, Home, End, Tab and Escape", async () => {
    await mount();
    const [home, toggle, quit] = screen.getAllByRole("menuitem");
    await waitFor(() => expect(document.activeElement).toBe(home));
    fireEvent.keyDown(window, { key: "ArrowUp" });
    expect(document.activeElement).toBe(quit);
    fireEvent.keyDown(window, { key: "ArrowDown" });
    expect(document.activeElement).toBe(home);
    fireEvent.keyDown(window, { key: "Tab" });
    expect(document.activeElement).toBe(toggle);
    fireEvent.keyDown(window, { key: "End" });
    expect(document.activeElement).toBe(quit);
    fireEvent.keyDown(window, { key: "Home" });
    expect(document.activeElement).toBe(home);
    fireEvent.keyDown(window, { key: "Tab", shiftKey: true });
    expect(document.activeElement).toBe(quit);
    fireEvent.keyDown(window, { key: "Escape" });
    expect(bridge.command).toHaveBeenCalledWith("tray_menu_hide");
  });

  it("shows focus only for keyboard navigation, preserves it on refresh and resets it on pointer input or reopening", async () => {
    await mount();
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("pointer");
    fireEvent.focus(window);
    expect(document.activeElement).toBe(screen.getByRole("menuitem", { name: "Home" }));
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("pointer");
    fireEvent.keyDown(window, { key: "ArrowDown" });
    const toggle = screen.getByRole("menuitem", { name: "Show / Hide" });
    expect(document.activeElement).toBe(toggle);
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("keyboard");
    fireEvent.focus(window);
    expect(document.activeElement).toBe(toggle);
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("keyboard");
    act(() => receive({ payload: { ...initial(), instances: [{ name: "alas", status: "running" }], opening: false } }));
    expect(document.activeElement).toBe(toggle);
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("keyboard");
    fireEvent.pointerMove(toggle);
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("pointer");
    expect(document.activeElement).toBe(toggle);
    fireEvent.keyDown(window, { key: "Tab" });
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("keyboard");
    fireEvent.pointerDown(screen.getByRole("menuitem", { name: "Home" }));
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("pointer");
    fireEvent.keyDown(window, { key: "Home" });
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("keyboard");
    act(() => receive({ payload: { ...initial(), opening: true } }));
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("pointer");
    expect(document.activeElement).toBe(screen.getByRole("menuitem", { name: "Home" }));
  });

  it("keeps the selected item focused when cached instances refresh", async () => {
    await mount();
    const toggle = screen.getByRole("menuitem", { name: "Show / Hide" });
    toggle.focus();
    act(() => receive({ payload: { ...initial(), instances: [{ name: "alas", status: "running" }] } }));
    expect(document.activeElement).toBe(toggle);
  });

  it("restores focus when refresh removes the selected instance without resetting keyboard input", async () => {
    await mount();
    act(() => receive({ payload: { ...initial(), instances: [{ name: "alas", status: "running" }] } }));
    fireEvent.keyDown(window, { key: "ArrowDown" });
    fireEvent.keyDown(window, { key: "ArrowDown" });
    expect(document.activeElement).toBe(screen.getByRole("menuitem", { name: /alas/ }));
    act(() => receive({ payload: { ...initial(), opening: false } }));
    const home = screen.getByRole("menuitem", { name: "Home" });
    expect(document.activeElement).toBe(home);
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("keyboard");
    fireEvent.pointerMove(home);
    expect(fireEvent.keyDown(home, { key: "Enter" })).toBe(true);
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("keyboard");
    fireEvent.pointerMove(home);
    expect(fireEvent.keyDown(home, { key: " " })).toBe(true);
    expect(screen.getByRole("menu").getAttribute("data-input")).toBe("keyboard");
  });

  it("removes the display listener on unmount", async () => {
    await mount();
    cleanup();
    expect(bridge.unlisten).toHaveBeenCalledTimes(1);
  });
});
